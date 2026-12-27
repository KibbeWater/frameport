use crate::{Db, fault::Outcome};
use frameport_core::{JobId, Result, api::AttemptLog};
use rusqlite::{Transaction, params};

/// Most text kept per attempt. The end of a log matters most, so the start goes first.
pub const MAX_LOG_BYTES: usize = 4 * 1024 * 1024;

/// Which side wrote a log. A machine that renders its own jobs has both.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogRole {
    Controller,
    Worker,
}

impl LogRole {
    fn key(self) -> &'static str {
        match self {
            Self::Controller => "controller",
            Self::Worker => "worker",
        }
    }
}

impl Db {
    /// Adds sanitized text to an attempt's log. Every call reaches the disk,
    /// so batch lines before calling.
    pub fn append_log(&self, role: LogRole, job: &JobId, attempt: u32, text: &str) -> Result<()> {
        self.write(|tx| append(tx, role, job, attempt, text, MAX_LOG_BYTES))
    }

    /// Replaces an attempt's log, for example with the copy a worker returned.
    pub fn replace_log(&self, role: LogRole, job: &JobId, attempt: u32, text: &str) -> Result<()> {
        self.write(|tx| {
            tx.execute(
                "DELETE FROM attempt_logs WHERE role = ?1 AND job_id = ?2 AND attempt = ?3",
                params![role.key(), job.as_str(), attempt],
            )?;
            append(tx, role, job, attempt, text, MAX_LOG_BYTES)
        })
    }

    /// Logs of one attempt, or of all attempts in order.
    pub fn logs(&self, role: LogRole, job: &JobId, attempt: Option<u32>) -> Result<Vec<AttemptLog>> {
        self.read(|tx| {
            let mut query = tx.prepare_cached(
                "SELECT attempt, seq, text FROM attempt_logs
                 WHERE role = ?1 AND job_id = ?2 AND (?3 IS NULL OR attempt = ?3) ORDER BY attempt, seq",
            )?;
            let mut rows = query.query(params![role.key(), job.as_str(), attempt])?;
            let mut out: Vec<AttemptLog> = Vec::new();
            while let Some(row) = rows.next()? {
                let (attempt, seq, text): (u32, i64, String) = (row.get(0)?, row.get(1)?, row.get(2)?);
                match out.last_mut().filter(|l| l.attempt == attempt) {
                    Some(log) => log.text.push_str(&text),
                    None => out.push(AttemptLog { attempt, text, truncated: seq > 0 }),
                }
            }
            Ok(out)
        })
    }
}

/// Chunks count from zero, so a first chunk above zero means text was dropped.
fn append(
    tx: &Transaction<'_>,
    role: LogRole,
    job: &JobId,
    attempt: u32,
    text: &str,
    max: usize,
) -> Outcome<()> {
    if text.is_empty() {
        return Ok(());
    }
    let last: Option<i64> = tx.query_row(
        "SELECT MAX(seq) FROM attempt_logs WHERE role = ?1 AND job_id = ?2 AND attempt = ?3",
        params![role.key(), job.as_str(), attempt],
        |r| r.get(0),
    )?;
    let start = text.ceil_char_boundary(text.len().saturating_sub(max));
    let seq = last.map_or(0, |s| s + 1) + i64::from(start > 0);
    tx.execute(
        "INSERT INTO attempt_logs (role, job_id, attempt, seq, text) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![role.key(), job.as_str(), attempt, seq, &text[start..]],
    )?;
    tx.execute(
        "DELETE FROM attempt_logs WHERE rowid IN (
             SELECT rowid FROM (
                 SELECT rowid, SUM(octet_length(text)) OVER (ORDER BY seq DESC) AS total
                 FROM attempt_logs WHERE role = ?1 AND job_id = ?2 AND attempt = ?3)
             WHERE total > ?4)",
        params![role.key(), job.as_str(), attempt, max as i64],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_newest_text_within_the_limit() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("state.sqlite")).unwrap();
        let job = JobId::generate();
        let add = |text: &str| db.write(|tx| append(tx, LogRole::Worker, &job, 1, text, 10)).unwrap();
        let read = || db.logs(LogRole::Worker, &job, Some(1)).unwrap().remove(0);
        add("aaaa");
        add("bbbb");
        assert_eq!((read().text.as_str(), read().truncated), ("aaaabbbb", false));
        add("cccc");
        assert_eq!((read().text.as_str(), read().truncated), ("bbbbcccc", true));
        // A chunk above the limit is cut on a character boundary.
        add("0123456789\u{e9}\u{e9}\u{e9}");
        assert_eq!((read().text.as_str(), read().truncated), ("6789\u{e9}\u{e9}\u{e9}", true));
    }

    #[test]
    fn roles_and_attempts_are_separate() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("state.sqlite")).unwrap();
        let job = JobId::generate();
        db.append_log(LogRole::Worker, &job, 1, "worker").unwrap();
        db.append_log(LogRole::Controller, &job, 1, "partial").unwrap();
        db.replace_log(LogRole::Controller, &job, 1, "one").unwrap();
        db.append_log(LogRole::Controller, &job, 2, "two").unwrap();
        let texts = |attempt| {
            db.logs(LogRole::Controller, &job, attempt)
                .unwrap()
                .into_iter()
                .map(|l| l.text)
                .collect::<Vec<_>>()
        };
        assert_eq!(texts(None), ["one", "two"]);
        assert_eq!(texts(Some(2)), ["two"]);
    }
}
