use crate::{
    Db,
    db::{int, tag},
    disk::{ensure_space, sync_dir},
    fault::Outcome,
};
use frameport_core::{Digest, Error, ErrorCode, Result, Stage, Timestamp, api::CacheInfo, peer::BlobNeed};
use rusqlite::{OptionalExtension, params};
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, SystemTime},
};
use tempfile::TempPath;

/// A crash during a transfer loses at most this much of it.
const CHECKPOINT_BYTES: u64 = 32 * 1024 * 1024;
/// Left free for the database and logs.
const RESERVE_BYTES: u64 = 64 * 1024 * 1024;
/// Uses within this time of the recorded one are not written to disk.
const LAST_USE_GRANULARITY_MS: i64 = 60_000;
const BUFFER: usize = 256 * 1024;

/// Immutable files named by their BLAKE3 digest, with partial transfers.
///
/// An object becomes visible only after its size and digest matched.
/// Clones share one store.
#[derive(Clone)]
pub struct Objects(Arc<Inner>);

struct Inner {
    dir: PathBuf,
    staging: PathBuf,
    quarantine: PathBuf,
    db: Db,
    /// Held while a file and its row change together. Taken before the database lock.
    files: Mutex<()>,
    /// Partial files with a live writer.
    claims: Mutex<HashSet<Digest>>,
    /// Digests protected by `Hold`s, with counts.
    holds: Mutex<HashMap<Digest, usize>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn now_ms() -> i64 {
    Timestamp::now().unix_millis().unwrap_or(0)
}

fn transfer(code: ErrorCode, message: impl Into<String>) -> Error {
    Error::new(code, Stage::Transfer, message)
}

fn io_error(e: io::Error) -> Error {
    Error::from(e).at(Stage::Transfer)
}

/// Protects objects from eviction until dropped. Use it between staging an
/// object and recording the job that pins it. It does not survive a restart.
pub struct Hold {
    store: Objects,
    digests: Vec<Digest>,
}

impl Drop for Hold {
    fn drop(&mut self) {
        let mut holds = lock(&self.store.0.holds);
        for digest in &self.digests {
            if let Some(count) = holds.get_mut(digest) {
                *count -= 1;
                if *count == 0 {
                    holds.remove(digest);
                }
            }
        }
    }
}

struct Entry {
    digest: Digest,
    size: u64,
    pinned: bool,
}

impl Objects {
    /// Opens the store and repairs what a crash left behind: files without a
    /// row are adopted, rows without a file are dropped, and files with the
    /// wrong size are quarantined. Both directories must share a filesystem.
    pub fn open(dir: &Path, staging: &Path, db: Db) -> Result<Self> {
        let quarantine = staging.join("quarantine");
        fs::create_dir_all(dir)?;
        fs::create_dir_all(&quarantine)?;
        let store = Self(Arc::new(Inner {
            dir: dir.to_owned(),
            staging: staging.to_owned(),
            quarantine,
            db,
            files: Mutex::default(),
            claims: Mutex::default(),
            holds: Mutex::default(),
        }));
        store.reconcile_objects()?;
        store.reconcile_staging()?;
        Ok(store)
    }

    /// Where an object lives. Read or copy it, but never modify it.
    /// `NOT_FOUND` if it is absent. Counts as a use.
    pub fn path(&self, digest: &Digest) -> Result<PathBuf> {
        let path = self.file(digest);
        if !path.is_file() {
            return Err(Error::not_found(format!("Object {digest}")).at(Stage::Transfer));
        }
        self.touch_at(digest, now_ms())?;
        Ok(path)
    }

    /// Opens an object for reading. Counts as a use.
    pub fn read(&self, digest: &Digest) -> Result<File> {
        File::open(self.path(digest)?).map_err(io_error)
    }

    pub fn contains(&self, digest: &Digest, size: u64) -> Result<bool> {
        Ok(self.missing(&[(digest.clone(), size)])?.is_empty())
    }

    /// The wanted objects that are absent, with the offset each can resume from.
    pub fn missing(&self, wanted: &[(Digest, u64)]) -> Result<Vec<BlobNeed>> {
        let mut out = Vec::new();
        for (digest, size) in wanted {
            if self.stored_size(digest)? == Some(*size) {
                continue;
            }
            let claimed = lock(&self.0.claims).contains(digest);
            let have = if claimed { 0 } else { self.partial(digest, *size)?.map_or(0, |(len, _)| len) };
            out.push(BlobNeed { digest: digest.clone(), have });
        }
        Ok(out)
    }

    /// Copies everything from `reader` into the store.
    pub fn import(&self, reader: impl Read) -> Result<(Digest, u64)> {
        self.import_held(reader).map(|(digest, size, _)| (digest, size))
    }

    fn import_held(&self, mut reader: impl Read) -> Result<(Digest, u64, Hold)> {
        let mut temp = self.temp()?;
        let mut hasher = blake3::Hasher::new();
        let mut size = 0;
        let mut buffer = vec![0; BUFFER];
        loop {
            let n = read_some(&mut reader, &mut buffer).map_err(io_error)?;
            if n == 0 {
                break;
            }
            hasher.update(&buffer[..n]);
            temp.write_all(&buffer[..n]).map_err(io_error)?;
            size += n as u64;
        }
        temp.as_file().sync_all().map_err(io_error)?;
        let digest = Digest::from_hash(hasher.finalize());
        // Held first, so that an eviction never sees it unprotected.
        let hold = self.protect(std::slice::from_ref(&digest));
        self.install(Source::Temp(temp.into_temp_path()), &digest, size)?;
        Ok((digest, size, hold))
    }

    /// Copies a file into the store. The digest covers the bytes that were
    /// copied, even if the file changes afterwards.
    pub fn import_file(&self, path: &Path) -> Result<(Digest, u64)> {
        self.import_file_held(path).map(|(digest, size, _)| (digest, size))
    }

    /// Like `import_file`, but nothing evicts the object while the hold lives.
    pub fn import_file_held(&self, path: &Path) -> Result<(Digest, u64, Hold)> {
        let file = File::open(path).map_err(|e| match e.kind() {
            io::ErrorKind::NotFound => {
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                transfer(ErrorCode::InputMissing, format!("File '{name}' does not exist."))
            }
            _ => io_error(e),
        })?;
        let meta = file.metadata().map_err(io_error)?;
        if !meta.is_file() {
            return Err(transfer(ErrorCode::InvalidInput, "Only regular files can be imported."));
        }
        ensure_space(&self.0.staging, meta.len().saturating_add(RESERVE_BYTES))?;
        self.import_held(file)
    }

    /// Starts or resumes a transfer at `offset`, which must be zero or the
    /// `have` reported by `missing`. The kept prefix is hashed again first.
    ///
    /// A second writer of the same object may only start at zero. It gets a
    /// private file, so both succeed and one copy is kept.
    pub fn stage(&self, digest: &Digest, size: u64, offset: u64) -> Result<Staged> {
        int(size)?;
        ensure_space(&self.0.staging, size.saturating_sub(offset).saturating_add(RESERVE_BYTES))?;
        let claimed = lock(&self.0.claims).insert(digest.clone());
        if !claimed {
            if offset > 0 {
                return Err(transfer(
                    ErrorCode::TransferInterrupted,
                    "Another transfer of this object is running. Start again from offset 0.",
                ));
            }
            let (file, path) = self.temp()?.into_parts();
            return Ok(Staged::new(self, digest, size, file, Target::Private(Some(path))));
        }
        let claim = Claim { store: self.clone(), digest: digest.clone() };
        let path = self.part(digest);
        if offset == 0 {
            self.forget_partial(digest)?;
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(true)
                .open(&path)
                .map_err(io_error)?;
            return Ok(Staged::new(self, digest, size, file, Target::Resumable { path, _claim: claim }));
        }

        let Some((len, prefix)) = self.partial(digest, size)?.filter(|(len, _)| *len == offset) else {
            return Err(transfer(
                ErrorCode::TransferInterrupted,
                "The staged data does not end at this offset. Ask for the current offset and resume there.",
            ));
        };
        let mut file = OpenOptions::new().read(true).write(true).open(&path).map_err(io_error)?;
        let mut hasher = blake3::Hasher::new();
        hasher.update_reader((&mut file).take(len)).map_err(io_error)?;
        if hasher.count() != len || Digest::from_hash(hasher.finalize()) != prefix {
            drop(file);
            self.quarantine(&path);
            self.forget_partial(digest)?;
            return Err(transfer(
                ErrorCode::TransferInterrupted,
                "The staged data was damaged and has been set aside. Start again from offset 0.",
            ));
        }
        // Bytes after the checkpoint were never confirmed to be on disk.
        file.set_len(len).map_err(io_error)?;
        file.seek(SeekFrom::Start(len)).map_err(io_error)?;
        let mut staged = Staged::new(self, digest, size, file, Target::Resumable { path, _claim: claim });
        (staged.hasher, staged.len, staged.checkpointed) = (hasher, len, len);
        Ok(staged)
    }

    /// Stages everything from `reader` and commits it. An interrupted read
    /// keeps the received prefix. Does nothing if the object is stored already.
    pub fn receive(&self, digest: &Digest, size: u64, offset: u64, mut reader: impl Read) -> Result<()> {
        if self.contains(digest, size)? {
            return Ok(());
        }
        let mut staged = self.stage(digest, size, offset)?;
        let mut buffer = vec![0; BUFFER];
        loop {
            match read_some(&mut reader, &mut buffer) {
                Ok(0) => return staged.commit(),
                Ok(n) => staged.write(&buffer[..n])?,
                Err(_) => return Err(interrupted(staged.offset(), size)),
            }
        }
    }

    /// Reads the whole object again. A damaged file is quarantined and
    /// reported as `DIGEST_MISMATCH`, so it can be imported or sent again.
    pub fn verify(&self, digest: &Digest) -> Result<()> {
        let mut hasher = blake3::Hasher::new();
        hasher.update_reader(self.read(digest)?).map_err(io_error)?;
        if Digest::from_hash(hasher.finalize()) == *digest {
            return Ok(());
        }
        let _files = lock(&self.0.files);
        self.quarantine(&self.file(digest));
        self.delete_rows(&[digest])?;
        Err(transfer(
            ErrorCode::DigestMismatch,
            format!("Object {digest} was damaged and has been set aside. Import or transfer it again."),
        ))
    }

    /// Protects objects from eviction. `INPUT_MISSING` if one is absent.
    pub fn hold(&self, digests: &[Digest]) -> Result<Hold> {
        let _files = lock(&self.0.files);
        for digest in digests {
            if self.stored_size(digest)?.is_none() {
                return Err(transfer(ErrorCode::InputMissing, format!("Object {digest} is not stored.")));
            }
        }
        Ok(self.protect(digests))
    }

    fn protect(&self, digests: &[Digest]) -> Hold {
        let mut holds = lock(&self.0.holds);
        for digest in digests {
            *holds.entry(digest.clone()).or_default() += 1;
        }
        Hold { store: self.clone(), digests: digests.to_vec() }
    }

    /// Object count and sizes. The limit comes from the stored settings.
    pub fn info(&self) -> Result<CacheInfo> {
        let entries = self.inventory()?;
        Ok(CacheInfo {
            objects: entries.len() as u64,
            bytes: entries.iter().map(|e| e.size).sum(),
            pinned_bytes: entries.iter().filter(|e| e.pinned).map(|e| e.size).sum(),
            limit_bytes: self.0.db.settings()?.cache_limit_bytes,
        })
    }

    /// Deletes the least recently used objects until at most `target_bytes`
    /// remain. Pinned objects always stay, so the result can be larger.
    ///
    /// Pinned means: an input or profile asset of an unfinished job on either
    /// side, an undelivered result, an asset of a saved profile's newest
    /// revision, or anything under a [`Hold`].
    pub fn evict(&self, target_bytes: u64) -> Result<CacheInfo> {
        {
            let _files = lock(&self.0.files);
            let entries = self.inventory()?;
            let mut total: u64 = entries.iter().map(|e| e.size).sum();
            let mut victims = Vec::new();
            for entry in entries.iter().filter(|e| !e.pinned) {
                if total <= target_bytes {
                    break;
                }
                total -= entry.size;
                victims.push(&entry.digest);
            }
            // Rows go first. A crash in between leaves whole files, which are adopted again.
            for digest in self.delete_rows(&victims)? {
                if let Err(e) = fs::remove_file(self.file(&digest)) {
                    tracing::warn!(%digest, kind = %e.kind(), "could not delete an evicted object");
                }
            }
        }
        self.info()
    }

    /// Deletes partial transfers and quarantined files untouched for `age`.
    pub fn prune_staging(&self, age: Duration) -> Result<()> {
        let cutoff = SystemTime::now().checked_sub(age).unwrap_or(SystemTime::UNIX_EPOCH);
        for dir in [&self.0.staging, &self.0.quarantine] {
            for entry in fs::read_dir(dir)? {
                let entry = entry?;
                let meta = entry.metadata()?;
                if !meta.is_file() || meta.modified()? > cutoff {
                    continue;
                }
                match entry.file_name().to_str().and_then(part_digest) {
                    Some(digest) => {
                        // Holding the claims lock keeps a new writer out until the file is gone.
                        let claims = lock(&self.0.claims);
                        if !claims.contains(&digest) {
                            self.forget_partial(&digest)?;
                            fs::remove_file(entry.path())?;
                        }
                    }
                    None => fs::remove_file(entry.path())?,
                }
            }
        }
        Ok(())
    }

    pub(crate) fn touch_at(&self, digest: &Digest, ms: i64) -> Result<()> {
        // Checked first because a write transaction would sync the disk.
        let stale = self.0.db.read(|tx| {
            Ok(tx
                .prepare_cached("SELECT 1 FROM objects WHERE digest = ?1 AND last_used_ms < ?2")?
                .exists(params![digest.as_str(), ms - LAST_USE_GRANULARITY_MS])?)
        })?;
        if stale {
            self.0.db.write(|tx| {
                tx.execute(
                    "UPDATE objects SET last_used_ms = ?2 WHERE digest = ?1",
                    params![digest.as_str(), ms],
                )?;
                Ok(())
            })?;
        }
        Ok(())
    }

    /// Two levels keep directories small.
    fn file(&self, digest: &Digest) -> PathBuf {
        self.0.dir.join(&digest.hex()[..2]).join(digest.hex())
    }

    fn part(&self, digest: &Digest) -> PathBuf {
        self.0.staging.join(format!("{}.part", digest.hex()))
    }

    fn temp(&self) -> Result<tempfile::NamedTempFile> {
        tempfile::Builder::new().prefix(".import-").tempfile_in(&self.0.staging).map_err(io_error)
    }

    /// Size if both the row and the whole file are present.
    fn stored_size(&self, digest: &Digest) -> Result<Option<u64>> {
        let row: Option<i64> = self.0.db.read(|tx| {
            Ok(tx
                .prepare_cached("SELECT size FROM objects WHERE digest = ?1")?
                .query_row([digest.as_str()], |r| r.get(0))
                .optional()?)
        })?;
        let on_disk = fs::metadata(self.file(digest)).ok().map(|m| m.len());
        Ok(row.map(|s| s as u64).filter(|s| Some(*s) == on_disk))
    }

    /// Length and digest of the prefix known to be on disk.
    fn partial(&self, digest: &Digest, size: u64) -> Result<Option<(u64, Digest)>> {
        let size = int(size)?;
        let row = self.0.db.read(|tx| {
            tx.prepare_cached("SELECT len, prefix FROM partials WHERE digest = ?1 AND size = ?2")?
                .query_and_then(params![digest.as_str(), size], |r| {
                    Ok((r.get::<_, i64>("len")? as u64, tag(r, "prefix")?))
                })?
                .next()
                .transpose()
        })?;
        let on_disk = fs::metadata(self.part(digest)).map_or(0, |m| m.len());
        Ok(row.filter(|(len, _)| *len <= on_disk))
    }

    fn forget_partial(&self, digest: &Digest) -> Result<()> {
        self.0.db.write(|tx| {
            tx.execute("DELETE FROM partials WHERE digest = ?1", [digest.as_str()])?;
            Ok(())
        })
    }

    /// Moves a complete, verified and synced file into place.
    fn install(&self, source: Source, digest: &Digest, size: u64) -> Result<()> {
        let target = self.file(digest);
        let dir = target.parent().expect("objects live in a shard directory");
        let _files = lock(&self.0.files);
        let existing = fs::metadata(&target).ok().map(|m| m.len());
        if existing == Some(size) {
            // Another writer won. A leftover source is harmless.
            if let Source::Part(path) = source {
                let _ = fs::remove_file(path);
            }
        } else {
            if existing.is_some() {
                self.quarantine(&target);
            }
            if !dir.is_dir() {
                fs::create_dir_all(dir).map_err(io_error)?;
                sync_dir(&self.0.dir).map_err(io_error)?;
            }
            match source {
                Source::Temp(path) => path.persist(&target).map_err(|e| io_error(e.error))?,
                Source::Part(path) => fs::rename(path, &target).map_err(io_error)?,
            }
            sync_dir(dir).map_err(io_error)?;
        }
        self.0.db.write(|tx| put_row(tx, digest, size, now_ms()))
    }

    fn delete_rows(&self, digests: &[&Digest]) -> Result<Vec<Digest>> {
        if digests.is_empty() {
            return Ok(Vec::new());
        }
        self.0.db.write(|tx| {
            let mut delete = tx.prepare("DELETE FROM objects WHERE digest = ?1")?;
            for digest in digests {
                delete.execute([digest.as_str()])?;
            }
            Ok(digests.iter().map(|d| (*d).clone()).collect())
        })
    }

    /// Keeps a bad file for diagnosis, out of reach of the store.
    fn quarantine(&self, path: &Path) {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let kept = self.0.quarantine.join(format!("{name}.{}", now_ms()));
        if fs::rename(path, kept).is_err()
            && let Err(e) = fs::remove_file(path)
            && e.kind() != io::ErrorKind::NotFound
        {
            tracing::warn!(kind = %e.kind(), "could not quarantine a damaged file");
        }
    }

    /// Least recently used first.
    fn inventory(&self) -> Result<Vec<Entry>> {
        let holds: HashSet<Digest> = lock(&self.0.holds).keys().cloned().collect();
        self.0.db.read(|tx| {
            tx.prepare_cached(
                "SELECT digest, size, digest IN (SELECT digest FROM pinned) AS pinned
                 FROM objects ORDER BY last_used_ms, rowid",
            )?
            .query_and_then([], |r| {
                let digest: Digest = tag(r, "digest")?;
                let pinned = r.get::<_, bool>("pinned")? || holds.contains(&digest);
                Ok(Entry { digest, size: r.get::<_, i64>("size")? as u64, pinned })
            })?
            .collect()
        })
    }

    fn reconcile_objects(&self) -> Result<()> {
        let mut rows: HashMap<Digest, u64> =
            self.inventory()?.into_iter().map(|e| (e.digest, e.size)).collect();
        let mut adopted = Vec::new();
        for shard in fs::read_dir(&self.0.dir)? {
            let shard = shard?;
            if !shard.file_type()?.is_dir() {
                continue;
            }
            for entry in fs::read_dir(shard.path())? {
                let entry = entry?;
                let Some(digest) = entry.file_name().to_str().and_then(hex_digest) else { continue };
                let len = entry.metadata()?.len();
                match rows.remove(&digest) {
                    Some(size) if size == len => {}
                    Some(_) => {
                        self.quarantine(&entry.path());
                        rows.insert(digest, len);
                    }
                    None => adopted.push((digest, len)),
                }
            }
        }
        if adopted.is_empty() && rows.is_empty() {
            return Ok(());
        }
        tracing::info!(adopted = adopted.len(), dropped = rows.len(), "repaired the object index");
        self.0.db.write(|tx| {
            for (digest, size) in &adopted {
                put_row(tx, digest, *size, now_ms())?;
            }
            for digest in rows.keys() {
                tx.execute("DELETE FROM objects WHERE digest = ?1", [digest.as_str()])?;
            }
            Ok(())
        })
    }

    /// Imports cannot resume, and a partial file without a checkpoint is useless.
    fn reconcile_staging(&self) -> Result<()> {
        let known: HashSet<Digest> = self.0.db.read(|tx| {
            tx.prepare("SELECT digest FROM partials")?.query_and_then([], |r| tag(r, "digest"))?.collect()
        })?;
        let mut found = HashSet::new();
        for entry in fs::read_dir(&self.0.staging)? {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            match part_digest(&name) {
                Some(digest) if known.contains(&digest) => {
                    found.insert(digest);
                }
                Some(_) => fs::remove_file(entry.path())?,
                None if name.starts_with(".import-") => fs::remove_file(entry.path())?,
                None => {}
            }
        }
        for digest in known.difference(&found) {
            self.forget_partial(digest)?;
        }
        Ok(())
    }
}

fn put_row(tx: &rusqlite::Transaction<'_>, digest: &Digest, size: u64, ms: i64) -> Outcome<()> {
    tx.prepare_cached(
        "INSERT INTO objects (digest, size, last_used_ms) VALUES (?1, ?2, ?3)
         ON CONFLICT (digest) DO UPDATE SET size = excluded.size, last_used_ms = excluded.last_used_ms",
    )?
    .execute(params![digest.as_str(), int(size)?, ms])?;
    Ok(())
}

fn hex_digest(name: &str) -> Option<Digest> {
    format!("b3:{name}").parse().ok()
}

fn part_digest(name: &str) -> Option<Digest> {
    hex_digest(name.strip_suffix(".part")?)
}

fn read_some(reader: &mut impl Read, buffer: &mut [u8]) -> io::Result<usize> {
    loop {
        match reader.read(buffer) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            other => return other,
        }
    }
}

fn interrupted(len: u64, size: u64) -> Error {
    transfer(
        ErrorCode::TransferInterrupted,
        format!("The transfer stopped after {len} of {size} bytes. Resume it to continue."),
    )
}

enum Source {
    Temp(TempPath),
    Part(PathBuf),
}

enum Target {
    /// `None` once committed. Dropping the path deletes the file.
    Private(Option<TempPath>),
    Resumable {
        path: PathBuf,
        _claim: Claim,
    },
}

struct Claim {
    store: Objects,
    digest: Digest,
}

impl Drop for Claim {
    fn drop(&mut self) {
        lock(&self.store.0.claims).remove(&self.digest);
    }
}

/// An object being received. Dropping it without `commit` keeps the prefix
/// for a later resume, which blocks on a disk sync.
pub struct Staged {
    store: Objects,
    digest: Digest,
    size: u64,
    file: File,
    hasher: blake3::Hasher,
    len: u64,
    checkpointed: u64,
    /// The file position is unknown after a failed write.
    broken: bool,
    finished: bool,
    target: Target,
}

impl Staged {
    fn new(store: &Objects, digest: &Digest, size: u64, file: File, target: Target) -> Self {
        Self {
            store: store.clone(),
            digest: digest.clone(),
            size,
            file,
            hasher: blake3::Hasher::new(),
            len: 0,
            checkpointed: 0,
            broken: false,
            finished: false,
            target,
        }
    }

    /// Bytes received so far.
    pub fn offset(&self) -> u64 {
        self.len
    }

    pub fn write(&mut self, bytes: &[u8]) -> Result<()> {
        if self.broken {
            return Err(interrupted(self.len, self.size));
        }
        if bytes.len() as u64 > self.size - self.len {
            return Err(transfer(ErrorCode::LimitExceeded, "The sender sent more bytes than it announced."));
        }
        if let Err(e) = self.file.write_all(bytes) {
            self.broken = true;
            return Err(io_error(e));
        }
        self.hasher.update(bytes);
        self.len += bytes.len() as u64;
        if self.len - self.checkpointed >= CHECKPOINT_BYTES {
            self.checkpoint()?;
        }
        Ok(())
    }

    /// Publishes the object if all bytes arrived and match. A mismatching
    /// file is quarantined and the next transfer starts at zero.
    pub fn commit(mut self) -> Result<()> {
        if self.broken || self.len < self.size {
            return Err(interrupted(self.len, self.size));
        }
        if Digest::from_hash(self.hasher.finalize()) != self.digest {
            self.finished = true;
            if let Target::Resumable { path, .. } = &self.target {
                self.store.quarantine(path);
                self.store.forget_partial(&self.digest)?;
            }
            return Err(transfer(
                ErrorCode::DigestMismatch,
                "The received data does not match its digest and has been set aside. Transfer it again.",
            ));
        }
        self.file.sync_all().map_err(io_error)?;
        let source = match &mut self.target {
            Target::Private(path) => Source::Temp(path.take().expect("commit runs once")),
            Target::Resumable { path, .. } => Source::Part(path.clone()),
        };
        self.store.install(source, &self.digest, self.size)?;
        self.finished = true;
        if matches!(self.target, Target::Resumable { .. }) {
            self.store.forget_partial(&self.digest)?;
        }
        Ok(())
    }

    /// Data first, then the record that vouches for it.
    fn checkpoint(&mut self) -> Result<()> {
        if !matches!(self.target, Target::Resumable { .. }) || self.len == self.checkpointed {
            return Ok(());
        }
        self.file.sync_data().map_err(io_error)?;
        let prefix = Digest::from_hash(self.hasher.finalize());
        self.store.0.db.write(|tx| {
            tx.prepare_cached(
                "INSERT OR REPLACE INTO partials (digest, size, len, prefix)
                 VALUES (?1, ?2, ?3, ?4)",
            )?
            .execute(params![
                self.digest.as_str(),
                int(self.size)?,
                int(self.len)?,
                prefix.as_str()
            ])?;
            Ok(())
        })?;
        self.checkpointed = self.len;
        Ok(())
    }
}

impl Drop for Staged {
    fn drop(&mut self) {
        if !self.finished
            && let Err(e) = self.checkpoint()
        {
            tracing::warn!(error = %e, "could not keep a partial transfer");
        }
    }
}

#[cfg(test)]
mod tests;
