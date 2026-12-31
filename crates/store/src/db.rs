use crate::fault::{Fault, Outcome};
use frameport_core::{Cursor, Error, ErrorCode, Result, Stage, api::Settings};
use rusqlite::{Connection, MAIN_DB, OptionalExtension, Row, Transaction, TransactionBehavior, params};
use serde::{Serialize, de::DeserializeOwned};
use std::{
    path::Path,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};
use tokio::sync::watch;

/// One entry per schema version, applied in order. Never edit a released entry.
const MIGRATIONS: &[&str] = &[
    include_str!("schema.sql"),
    include_str!("migrations/2-pool.sql"),
    include_str!("migrations/3-network.sql"),
];

pub(crate) const PRUNED_THROUGH: &str = "events_pruned_through";
pub(crate) const WORKER_SEQ: &str = "worker_seq";
const SETTINGS: &str = "settings";

/// The state database. Clones share one connection.
///
/// Calls block on disk I/O. Use `spawn_blocking` from async code.
#[derive(Clone)]
pub struct Db(Arc<Inner>);

struct Inner {
    conn: Mutex<Connection>,
    cursor: watch::Sender<Cursor>,
    worker_seq: watch::Sender<u64>,
}

impl Db {
    /// Opens or creates the database and migrates it. An existing database is
    /// first copied to `<file name>.v<old version>.bak` in the same directory.
    pub fn open(path: &Path) -> Result<Self> {
        Self::open_with(path, MIGRATIONS)
    }

    fn open_with(path: &Path, migrations: &[&str]) -> Result<Self> {
        let mut conn = Connection::open(path).map_err(Fault::from)?;
        configure(&conn).map_err(Fault::from)?;
        migrate(&mut conn, path, migrations)?;
        let db = Self(Arc::new(Inner {
            conn: Mutex::new(conn),
            cursor: watch::Sender::new(Cursor(0)),
            worker_seq: watch::Sender::new(0),
        }));
        db.disconnect_all()?;
        Ok(db)
    }

    /// Writes a consistent copy of the database to `path`.
    pub fn backup_to(&self, path: &Path) -> Result<()> {
        let conn = self.0.conn.lock().unwrap_or_else(PoisonError::into_inner);
        backup(&conn, path)
    }

    /// Changes whenever a commit adds journal events. Read them with
    /// `events_after`: the journal gives the order, this only wakes readers.
    pub fn cursor_updates(&self) -> watch::Receiver<Cursor> {
        self.0.cursor.subscribe()
    }

    /// Changes whenever a commit adds a worker status.
    pub fn worker_seq_updates(&self) -> watch::Receiver<u64> {
        self.0.worker_seq.subscribe()
    }

    /// Runs `f` against one consistent view of the database.
    pub(crate) fn read<T>(&self, f: impl FnOnce(&Transaction<'_>) -> Outcome<T>) -> Result<T> {
        let mut conn = self.0.conn.lock().unwrap_or_else(PoisonError::into_inner);
        let tx = conn.transaction().map_err(Fault::from)?;
        Ok(f(&tx)?)
    }

    /// Commits everything `f` did, or nothing if it fails.
    pub(crate) fn write<T>(&self, f: impl FnOnce(&Transaction<'_>) -> Outcome<T>) -> Result<T> {
        // A panic inside `f` rolls its transaction back, so a poisoned lock is safe to reuse.
        let mut conn = self.0.conn.lock().unwrap_or_else(PoisonError::into_inner);
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(Fault::from)?;
        let out = f(&tx)?;
        let cursor = latest_cursor(&tx)?;
        let seq = counter(&tx, WORKER_SEQ)?;
        tx.commit().map_err(Fault::from)?;
        // Still under the lock, so readers never see these go backwards.
        self.0.cursor.send_if_modified(|c| std::mem::replace(c, cursor) != cursor);
        self.0.worker_seq.send_if_modified(|s| std::mem::replace(s, seq) != seq);
        Ok(out)
    }

    /// Stored settings, or the defaults.
    pub fn settings(&self) -> Result<Settings> {
        Ok(self.value(SETTINGS)?.unwrap_or_default())
    }

    pub fn set_settings(&self, settings: &Settings) -> Result<()> {
        self.set_value(SETTINGS, settings)
    }

    /// Small durable values owned by other components, such as the last worker
    /// sequence number handled for a peer. Prefix keys with the component name.
    pub fn value<T: DeserializeOwned>(&self, key: &str) -> Result<Option<T>> {
        self.read(|tx| value(tx, key))
    }

    pub fn set_value<T: Serialize>(&self, key: &str, value: &T) -> Result<()> {
        self.write(|tx| put_value(tx, key, value))
    }
}

fn configure(conn: &Connection) -> rusqlite::Result<()> {
    conn.busy_timeout(Duration::from_secs(10))?;
    // Plain fsync on macOS does not flush the drive's cache; `fullfsync` does.
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = FULL;
         PRAGMA fullfsync = ON;
         PRAGMA checkpoint_fullfsync = ON;
         PRAGMA foreign_keys = ON;",
    )
}

fn migrate(conn: &mut Connection, path: &Path, migrations: &[&str]) -> Result<()> {
    let newest = migrations.len();
    let found: u32 = conn.pragma_query_value(None, "user_version", |r| r.get(0)).map_err(Fault::from)?;
    let found = found as usize;
    if found > newest {
        return Err(Error::new(
            ErrorCode::UnsupportedVersion,
            Stage::Request,
            "The saved state was written by a newer Frameport version. Install that version, or restore the \
             backup made before the upgrade.",
        )
        .versions(found.to_string(), newest.to_string()));
    }
    if found == newest {
        return Ok(());
    }
    if found > 0 {
        let mut target = path.as_os_str().to_owned();
        target.push(format!(".v{found}.bak"));
        backup(conn, Path::new(&target))?;
    }
    Ok(apply(conn, &migrations[found..], newest).map_err(Fault::from)?)
}

fn apply(conn: &mut Connection, pending: &[&str], version: usize) -> rusqlite::Result<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Exclusive)?;
    for sql in pending {
        tx.execute_batch(sql)?;
    }
    tx.pragma_update(None, "user_version", version as i64)?;
    tx.commit()
}

/// Replaces `path` only once the copy is complete.
fn backup(conn: &Connection, path: &Path) -> Result<()> {
    let dir = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let temp = tempfile::Builder::new().prefix(".backup-").tempfile_in(dir)?.into_temp_path();
    conn.backup(MAIN_DB, &temp, rusqlite::backup::NO_PROGRESS).map_err(Fault::from)?;
    // Windows only flushes handles that are open for writing.
    std::fs::OpenOptions::new().write(true).open(&temp)?.sync_all()?;
    temp.persist(path).map_err(|e| e.error)?;
    crate::disk::sync_dir(dir)?;
    Ok(())
}

pub(crate) fn latest_cursor(tx: &Transaction<'_>) -> Outcome<Cursor> {
    let seq: Option<i64> = tx
        .prepare_cached("SELECT seq FROM sqlite_sequence WHERE name = 'events'")?
        .query_row([], |r| r.get(0))
        .optional()?;
    Ok(Cursor(seq.unwrap_or(0) as u64))
}

pub(crate) fn counter(tx: &Transaction<'_>, name: &str) -> Outcome<u64> {
    let value: Option<i64> = tx
        .prepare_cached("SELECT value FROM counters WHERE name = ?1")?
        .query_row([name], |r| r.get(0))
        .optional()?;
    Ok(value.unwrap_or(0) as u64)
}

pub(crate) fn set_counter(tx: &Transaction<'_>, name: &str, value: u64) -> Outcome<()> {
    tx.prepare_cached("INSERT OR REPLACE INTO counters (name, value) VALUES (?1, ?2)")?
        .execute(params![name, int(value)?])?;
    Ok(())
}

pub(crate) fn value<T: DeserializeOwned>(tx: &Transaction<'_>, key: &str) -> Outcome<Option<T>> {
    let text: Option<String> = tx
        .prepare_cached("SELECT value FROM settings WHERE key = ?1")?
        .query_row([key], |r| r.get(0))
        .optional()?;
    Ok(text.map(|t| serde_json::from_str(&t)).transpose()?)
}

pub(crate) fn put_value<T: Serialize>(tx: &Transaction<'_>, key: &str, value: &T) -> Outcome<()> {
    tx.prepare_cached("INSERT OR REPLACE INTO settings (key, value) VALUES (?1, ?2)")?
        .execute(params![key, to_json(value)?])?;
    Ok(())
}

pub(crate) fn to_json<T: Serialize>(value: &T) -> Outcome<String> {
    Ok(serde_json::to_string(value)?)
}

pub(crate) fn json<T: DeserializeOwned>(row: &Row<'_>, column: &str) -> Outcome<T> {
    Ok(serde_json::from_str(&row.get::<_, String>(column)?)?)
}

pub(crate) fn json_opt<T: DeserializeOwned>(row: &Row<'_>, column: &str) -> Outcome<Option<T>> {
    let text: Option<String> = row.get(column)?;
    Ok(text.map(|t| serde_json::from_str(&t)).transpose()?)
}

/// Reads an enum or digest stored as its bare wire string.
pub(crate) fn tag<T: DeserializeOwned>(row: &Row<'_>, column: &str) -> Outcome<T> {
    Ok(serde_json::from_value(serde_json::Value::String(row.get(column)?))?)
}

/// SQLite integers are signed, so sizes above `i64::MAX` cannot be stored.
pub(crate) fn int(value: u64) -> Outcome<i64> {
    i64::try_from(value)
        .map_err(|_| Error::new(ErrorCode::LimitExceeded, Stage::Request, "A size is too large.").into())
}

#[cfg(test)]
mod tests {
    use super::*;

    const V1: &str = "CREATE TABLE counters (name TEXT PRIMARY KEY, value INTEGER NOT NULL);
        CREATE TABLE events (id INTEGER PRIMARY KEY AUTOINCREMENT, at TEXT, job_id TEXT, batch_id TEXT, terminal INTEGER, body TEXT);
        CREATE TABLE peers (id TEXT, connected INTEGER);";

    fn dir() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    #[test]
    fn durability_pragmas_are_active() {
        let dir = dir();
        let db = Db::open(&dir.path().join("state.sqlite")).unwrap();
        let conn = db.0.conn.lock().unwrap();
        let pragma = |name: &str| -> String {
            conn.pragma_query_value(None, name, |r| {
                Ok(match r.get_ref(0)? {
                    rusqlite::types::ValueRef::Integer(i) => i.to_string(),
                    other => other.as_str()?.to_owned(),
                })
            })
            .unwrap()
        };
        assert_eq!(pragma("journal_mode"), "wal");
        assert_eq!(pragma("synchronous"), "2");
        assert_eq!(pragma("foreign_keys"), "1");
        assert_eq!(pragma("user_version"), MIGRATIONS.len().to_string());
    }

    #[test]
    fn migration_backs_up_first_and_keeps_data() {
        let dir = dir();
        let path = dir.path().join("state.sqlite");
        let db = Db::open_with(&path, &[V1]).unwrap();
        db.write(|tx| set_counter(tx, "kept", 7)).unwrap();
        drop(db);

        let db = Db::open_with(&path, &[V1, "CREATE TABLE extra (x);"]).unwrap();
        assert_eq!(db.read(|tx| counter(tx, "kept")).unwrap(), 7);
        db.read(|tx| Ok(tx.query_row("SELECT COUNT(*) FROM extra", [], |r| r.get::<_, i64>(0))?)).unwrap();

        // The backup is the old schema with the old data, and opens with the old version.
        let old = Db::open_with(&dir.path().join("state.sqlite.v1.bak"), &[V1]).unwrap();
        assert_eq!(old.read(|tx| counter(tx, "kept")).unwrap(), 7);
    }

    #[test]
    fn failed_migration_changes_nothing() {
        let dir = dir();
        let path = dir.path().join("state.sqlite");
        drop(Db::open_with(&path, &[V1]).unwrap());
        assert!(Db::open_with(&path, &[V1, "CREATE TABLE extra (x); SYNTAX ERROR;"]).is_err());
        let db = Db::open_with(&path, &[V1]).unwrap();
        let extra = |tx: &Transaction<'_>| Ok(tx.table_exists(None, "extra")?);
        assert!(!db.read(extra).unwrap());
    }

    #[test]
    fn newer_schema_is_refused_untouched() {
        let dir = dir();
        let path = dir.path().join("state.sqlite");
        drop(Db::open_with(&path, &[V1, "CREATE TABLE extra (x);"]).unwrap());
        let e = Db::open_with(&path, &[V1]).err().unwrap();
        assert_eq!(e.code, ErrorCode::UnsupportedVersion);
        assert_eq!((e.required.as_deref(), e.available.as_deref()), (Some("2"), Some("1")));
    }

    #[test]
    fn damaged_database_error_has_no_path() {
        let dir = dir();
        let path = dir.path().join("state.sqlite");
        std::fs::write(&path, vec![b'x'; 8192]).unwrap();
        let e = Db::open(&path).err().unwrap();
        assert!(e.message.contains("damaged"), "{}", e.message);
        let e = Db::open(&dir.path().join("absent/state.sqlite")).err().unwrap();
        assert!(!e.message.contains("absent"), "{}", e.message);
    }

    #[test]
    fn panic_or_error_in_a_write_rolls_back() {
        let dir = dir();
        let db = Db::open(&dir.path().join("state.sqlite")).unwrap();
        db.write(|tx| set_counter(tx, "n", 1)).unwrap();
        let failed: Result<()> = db.write(|tx| {
            set_counter(tx, "n", 2)?;
            Err(Error::internal("stop").into())
        });
        assert!(failed.is_err());
        let clone = db.clone();
        let panicked = std::thread::spawn(move || {
            clone.write::<()>(|tx| {
                set_counter(tx, "n", 3)?;
                panic!("expected by this test");
            })
        });
        assert!(panicked.join().is_err());
        assert_eq!(db.read(|tx| counter(tx, "n")).unwrap(), 1);
    }

    /// Copies the files while a transaction is open, which is what a killed process leaves behind.
    #[test]
    fn killed_transaction_is_absent_after_reopen() {
        let dir = dir();
        let copy = dir.path().join("copy");
        std::fs::create_dir(&copy).unwrap();
        let db = Db::open(&dir.path().join("state.sqlite")).unwrap();
        db.write(|tx| set_counter(tx, "n", 1)).unwrap();
        let committed = std::fs::metadata(dir.path().join("state.sqlite-wal")).unwrap().len();
        db.write(|tx| {
            set_counter(tx, "n", 2)?;
            tx.execute_batch("PRAGMA cache_spill = 1; PRAGMA cache_size = 1;")?;
            for i in 0..500 {
                set_counter(tx, &format!("filler-{i}-{}", "x".repeat(200)), i)?;
            }
            // Uncommitted pages really are in the log.
            assert!(std::fs::metadata(dir.path().join("state.sqlite-wal")).unwrap().len() > committed);
            for name in ["state.sqlite", "state.sqlite-wal"] {
                std::fs::copy(dir.path().join(name), copy.join(name)).unwrap();
            }
            Ok(())
        })
        .unwrap();
        let recovered = Db::open(&copy.join("state.sqlite")).unwrap();
        assert_eq!(recovered.read(|tx| counter(tx, "n")).unwrap(), 1);
        assert_eq!(
            recovered
                .read(|tx| Ok(tx.query_row("SELECT COUNT(*) FROM counters", [], |r| r.get::<_, i64>(0))?)),
            Ok(1)
        );
    }
}
