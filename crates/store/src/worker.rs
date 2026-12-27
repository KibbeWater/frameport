use crate::{
    Db,
    db::{WORKER_SEQ, counter, int, json, set_counter, to_json},
    fault::Outcome,
    jobs::require_objects,
    peers::{caller_from_key, caller_key},
};
use frameport_core::{
    Error, ErrorCode, JobId, Result, Stage, Timestamp,
    job::{JobOffer, JobState, Progress},
    peer::{Caller, WorkerJobStatus, WorkerResult},
};
use rusqlite::{Row, Transaction, params};

/// One accepted attempt in the worker's journal.
#[derive(Clone, Debug, PartialEq)]
pub struct WorkerJob {
    pub caller: Caller,
    pub offer: JobOffer,
    /// The newest status. Older ones are replaced, so a reconnecting
    /// controller may see several stages at once.
    pub status: WorkerJobStatus,
    /// The controller has the outcome. Local files may be deleted.
    pub acknowledged: bool,
    pub accepted_at: Timestamp,
    pub updated_at: Timestamp,
}

/// The next status of an attempt. Replaces every field of the previous one.
#[derive(Clone, Debug, PartialEq)]
pub struct WorkerUpdate {
    pub state: JobState,
    pub progress: Progress,
    /// Required for `Failed` and `Cancelled`.
    pub error: Option<Error>,
    /// Required for `Returning`.
    pub result: Option<WorkerResult>,
}

impl Db {
    /// Journals an offer in state `Preparing`. The flag is true if it is new,
    /// and only then may the worker start it. Every input must be stored.
    pub fn accept_offer(&self, caller: &Caller, offer: &JobOffer) -> Result<(WorkerJobStatus, bool)> {
        self.write(|tx| {
            if let Some(known) = find(tx, &offer.job_id, offer.attempt)? {
                if known.caller != *caller {
                    return Err(Error::new(
                        ErrorCode::PermissionDenied,
                        Stage::Request,
                        "This job belongs to another device.",
                    )
                    .into());
                }
                if known.offer != *offer {
                    return Err(invalid("This attempt was already accepted with different content."));
                }
                return Ok((known.status, false));
            }
            let newer: bool = tx.query_row(
                "SELECT EXISTS (SELECT 1 FROM worker_jobs WHERE job_id = ?1 AND attempt > ?2)",
                params![offer.job_id.as_str(), offer.attempt],
                |r| r.get(0),
            )?;
            if newer {
                return Err(invalid("A newer attempt of this job was already accepted."));
            }
            let inputs: Vec<_> = offer.inputs.iter().map(|(n, i)| (n.as_str(), &i.digest, i.size)).collect();
            require_objects(tx, &inputs)?;

            let status = WorkerJobStatus {
                seq: next_seq(tx)?,
                job_id: offer.job_id.clone(),
                attempt: offer.attempt,
                state: JobState::Preparing,
                progress: Progress::default(),
                error: None,
                result: None,
            };
            let now = Timestamp::now().0;
            tx.execute(
                "INSERT INTO worker_jobs
                     (job_id, attempt, caller, offer, profile_revision, state, seq, status, accepted_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, 'preparing', ?6, ?7, ?8, ?8)",
                params![
                    offer.job_id.as_str(),
                    offer.attempt,
                    caller_key(caller),
                    to_json(offer)?,
                    offer.profile_revision.as_str(),
                    int(status.seq)?,
                    to_json(&status)?,
                    now
                ],
            )?;
            for input in offer.inputs.values() {
                tx.execute(
                    "INSERT OR IGNORE INTO worker_inputs (job_id, attempt, digest) VALUES (?1, ?2, ?3)",
                    params![offer.job_id.as_str(), offer.attempt, input.digest.as_str()],
                )?;
            }
            Ok((status, true))
        })
    }

    /// Journals the next status under a new sequence number. Repeating the
    /// state is fine for progress. `Completed` comes only from `acknowledge`.
    pub fn update_worker_job(
        &self,
        job: &JobId,
        attempt: u32,
        update: WorkerUpdate,
    ) -> Result<WorkerJobStatus> {
        self.write(|tx| {
            let known = require(tx, job, attempt)?;
            let from = known.status.state;
            let legal = !from.is_terminal() && (from == update.state || from.can_become(update.state));
            if !legal || update.state == JobState::Completed {
                return Err(invalid("The attempt cannot change to this state."));
            }
            let complete = match update.state {
                JobState::Returning => update.result.is_some(),
                JobState::Failed | JobState::Cancelled => update.error.is_some(),
                _ => true,
            };
            if !complete {
                return Err(invalid("A finished attempt needs its result or error."));
            }
            let status = WorkerJobStatus {
                seq: next_seq(tx)?,
                job_id: job.clone(),
                attempt,
                state: update.state,
                progress: update.progress,
                error: update.error,
                result: update.result,
            };
            put_status(tx, &status, false)?;
            Ok(status)
        })
    }

    /// Records that the controller has the outcome. Safe to repeat.
    /// A returned result becomes `Completed`.
    pub fn acknowledge(&self, caller: &Caller, job: &JobId, attempt: u32) -> Result<WorkerJobStatus> {
        self.write(|tx| {
            let known = require(tx, job, attempt)?;
            if known.caller != *caller {
                return Err(not_found(job, attempt).into());
            }
            let mut status = known.status;
            if known.acknowledged {
                return Ok(status);
            }
            match status.state {
                JobState::Returning => {
                    status.state = JobState::Completed;
                    status.seq = next_seq(tx)?;
                }
                JobState::Failed | JobState::Cancelled => {}
                _ => return Err(invalid("The attempt has not finished yet.")),
            }
            put_status(tx, &status, true)?;
            Ok(status)
        })
    }

    pub fn worker_job(&self, job: &JobId, attempt: u32) -> Result<Option<WorkerJob>> {
        self.read(|tx| find(tx, job, attempt))
    }

    /// `None` if this worker never accepted the attempt from `caller`.
    pub fn worker_status(
        &self,
        caller: &Caller,
        job: &JobId,
        attempt: u32,
    ) -> Result<Option<WorkerJobStatus>> {
        Ok(self.worker_job(job, attempt)?.filter(|w| w.caller == *caller).map(|w| w.status))
    }

    /// The caller's statuses above `after`, in sequence order.
    pub fn worker_statuses_after(&self, caller: &Caller, after: u64) -> Result<Vec<WorkerJobStatus>> {
        self.read(|tx| {
            // A remote cursor may be any number. Nothing is ever above i64::MAX.
            let after = i64::try_from(after).unwrap_or(i64::MAX);
            tx.prepare_cached("SELECT status FROM worker_jobs WHERE caller = ?1 AND seq > ?2 ORDER BY seq")?
                .query_and_then(params![caller_key(caller), after], |r| json(r, "status"))?
                .collect()
        })
    }

    /// Attempts that are running or whose result is not acknowledged, in
    /// acceptance order. A restarted worker reconciles these.
    pub fn unacknowledged_worker_jobs(&self) -> Result<Vec<WorkerJob>> {
        self.read(|tx| {
            tx.prepare_cached("SELECT * FROM worker_jobs WHERE acknowledged = 0 ORDER BY rowid")?
                .query_and_then([], from_row)?
                .collect()
        })
    }

    /// Forgets acknowledged attempts last updated before `before`, with their
    /// worker logs. Returns them so the caller can delete their directories.
    pub fn prune_worker_jobs(&self, before: &Timestamp) -> Result<Vec<(JobId, u32)>> {
        self.write(|tx| {
            let pruned = tx
                .prepare(
                    "DELETE FROM worker_jobs WHERE acknowledged = 1 AND updated_at < ?1 RETURNING job_id, attempt",
                )?
                .query_map([&before.0], |r| Ok((JobId(r.get(0)?), r.get(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            for (job, attempt) in &pruned {
                tx.execute(
                    "DELETE FROM attempt_logs WHERE role = 'worker' AND job_id = ?1 AND attempt = ?2",
                    params![job.as_str(), attempt],
                )?;
            }
            Ok(pruned)
        })
    }
}

fn invalid(message: &str) -> crate::fault::Fault {
    Error::new(ErrorCode::InvalidState, Stage::Request, message).into()
}

fn not_found(job: &JobId, attempt: u32) -> Error {
    Error::not_found(format!("Attempt {attempt} of job {job}"))
}

fn next_seq(tx: &Transaction<'_>) -> Outcome<u64> {
    let seq = counter(tx, WORKER_SEQ)? + 1;
    set_counter(tx, WORKER_SEQ, seq)?;
    Ok(seq)
}

fn put_status(tx: &Transaction<'_>, s: &WorkerJobStatus, acknowledged: bool) -> Outcome<()> {
    let state = serde_json::to_value(s.state)?;
    tx.prepare_cached(
        "UPDATE worker_jobs SET state = ?3, seq = ?4, status = ?5, result_digest = ?6, acknowledged = ?7,
             updated_at = ?8 WHERE job_id = ?1 AND attempt = ?2",
    )?
    .execute(params![
        s.job_id.as_str(),
        s.attempt,
        state.as_str(),
        int(s.seq)?,
        to_json(s)?,
        s.result.as_ref().map(|r| r.media.info.digest.as_str()),
        acknowledged,
        Timestamp::now().0
    ])?;
    Ok(())
}

fn find(tx: &Transaction<'_>, job: &JobId, attempt: u32) -> Outcome<Option<WorkerJob>> {
    tx.prepare_cached("SELECT * FROM worker_jobs WHERE job_id = ?1 AND attempt = ?2")?
        .query_and_then(params![job.as_str(), attempt], from_row)?
        .next()
        .transpose()
}

fn require(tx: &Transaction<'_>, job: &JobId, attempt: u32) -> Outcome<WorkerJob> {
    find(tx, job, attempt)?.ok_or_else(|| not_found(job, attempt).into())
}

fn from_row(r: &Row<'_>) -> Outcome<WorkerJob> {
    Ok(WorkerJob {
        caller: caller_from_key(r.get("caller")?),
        offer: json(r, "offer")?,
        status: json(r, "status")?,
        acknowledged: r.get("acknowledged")?,
        accepted_at: Timestamp(r.get("accepted_at")?),
        updated_at: Timestamp(r.get("updated_at")?),
    })
}
