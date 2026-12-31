//! What the controller must remember about attempts beyond the job itself.

use frameport_core::{Error, JobId, Result, job::WorkerTarget};
use frameport_store::Db;
use serde::{Deserialize, Serialize};
use std::sync::{Mutex, PoisonError};

const OPEN: &str = "service.open_attempts";

fn automatic_key(job: &JobId) -> String {
    format!("service.automatic_attempts.{job}")
}

fn moved_key(job: &JobId) -> String {
    format!("service.moved_attempts.{job}")
}

/// Attempts that the store started by itself. Written together with the
/// failure of the previous attempt, so a reader never takes that failure for
/// the outcome. Attempts of a pool job that moved to another worker do not
/// count as repeats.
pub(crate) struct Automatic(Vec<u32>, Vec<u32>);

impl Automatic {
    pub fn of(db: &Db, job: &JobId) -> Result<Self> {
        let automatic = db.value(&automatic_key(job))?.unwrap_or_default();
        Ok(Self(automatic, db.value(&moved_key(job))?.unwrap_or_default()))
    }

    /// Whether `attempt` failed and was replaced.
    pub fn replaces(&self, attempt: u32) -> bool {
        self.0.contains(&(attempt + 1))
    }

    /// How many automatic attempts led to `attempt` since the user last asked.
    pub fn used(&self, attempt: u32) -> u32 {
        let repeats = (1..=attempt).rev().take_while(|n| self.0.contains(n));
        repeats.filter(|n| !self.1.contains(n)).count() as u32
    }

    /// Records that `attempt` failed and starts the next one, or does neither.
    pub fn repeat(mut self, db: &Db, job: &JobId, attempt: u32, error: Error) -> Result<()> {
        self.0.push(attempt + 1);
        db.fail_and_retry(job, attempt, error, (&automatic_key(job), &self.0)).map(drop)
    }

    /// Like `repeat`, for a pool job that tries another worker. Does not count
    /// as a repeat. A crash in between leaves a mark for an attempt that never
    /// starts, which is harmless.
    pub fn move_on(mut self, db: &Db, job: &JobId, attempt: u32, error: Error) -> Result<()> {
        self.1.push(attempt + 1);
        db.set_value(&moved_key(job), &self.1)?;
        self.repeat(db, job, attempt, error)
    }
}

/// An attempt that a worker may know about.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct OpenAttempt {
    pub worker: WorkerTarget,
    pub job: JobId,
    pub attempt: u32,
}

/// Attempts offered to a worker and not acknowledged. Written before the
/// offer is sent, so nothing a worker keeps for this device is forgotten.
#[derive(Default)]
pub(crate) struct OpenAttempts(Mutex<()>);

impl OpenAttempts {
    pub fn all(db: &Db) -> Result<Vec<OpenAttempt>> {
        Ok(db.value(OPEN)?.unwrap_or_default())
    }

    pub fn add(&self, db: &Db, open: OpenAttempt) -> Result<()> {
        self.change(db, |all| {
            if !all.contains(&open) {
                all.push(open);
            }
        })
    }

    pub fn remove(&self, db: &Db, job: &JobId, attempt: u32) -> Result<()> {
        self.change(db, |all| all.retain(|o| o.job != *job || o.attempt != attempt))
    }

    fn change(&self, db: &Db, change: impl FnOnce(&mut Vec<OpenAttempt>)) -> Result<()> {
        let _alone = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let before = Self::all(db)?;
        let mut after = before.clone();
        change(&mut after);
        if after == before { Ok(()) } else { db.set_value(OPEN, &after) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use frameport_store::Store;

    #[test]
    fn automatic_attempts_are_counted_since_the_last_request() {
        let dir = tempfile::tempdir().unwrap();
        let db = Store::open(dir.path()).unwrap().db;
        let job = JobId::from("job_a");
        db.set_value(&automatic_key(&job), &[2, 3, 5]).unwrap();
        let known = Automatic::of(&db, &job).unwrap();
        assert_eq!([1, 2, 3, 4, 5].map(|n| known.used(n)), [0, 1, 2, 0, 1]);
        assert!(known.replaces(1) && known.replaces(4) && !known.replaces(3));
    }

    #[test]
    fn open_attempts_survive() {
        let dir = tempfile::tempdir().unwrap();
        let db = Store::open(dir.path()).unwrap().db;
        let open = OpenAttempts::default();
        let attempt =
            |job: &str, attempt| OpenAttempt { worker: WorkerTarget::Local, job: job.into(), attempt };
        for new in [attempt("job_a", 1), attempt("job_a", 2), attempt("job_a", 1)] {
            open.add(&db, new).unwrap();
        }
        open.remove(&db, &"job_a".into(), 1).unwrap();
        assert_eq!(OpenAttempts::all(&db).unwrap(), [attempt("job_a", 2)]);
    }
}
