use crate::{
    Db,
    db::{self, PRUNED_THROUGH, counter, int, json, latest_cursor, set_counter, to_json},
    fault::Outcome,
    jobs::{self, batch_summary, job_by_id},
};
use frameport_core::{
    BatchId, Cursor, EVENT_VERSION, Error, ErrorCode, JobId, Result, Stage, Timestamp,
    api::JobFilter,
    event::{Event, EventBody},
    job::{Job, JobState},
};
use rusqlite::{OptionalExtension, Row, Transaction, named_params, params};

/// Finished jobs in a snapshot of everything. Nothing deletes jobs, so all of
/// them would outgrow a frame one day.
const RECENT_JOBS: u32 = 200;

pub(crate) const QUEUE_PAUSED: &str = "queue_paused";

/// Which events a reader wants. Unset fields match everything.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EventFilter {
    pub job_id: Option<JobId>,
    pub batch_id: Option<BatchId>,
    pub terminal_only: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct EventPage {
    pub events: Vec<Event>,
    /// Pass to the next read. It also moves past events the filter dropped,
    /// so a quiet watcher does not fall behind the retained history.
    pub cursor: Cursor,
    /// More matching events were already there.
    pub more: bool,
}

/// Jobs and journal position from one transaction.
#[derive(Clone, Debug, PartialEq)]
pub struct Snapshot {
    pub cursor: Cursor,
    /// Oldest first. Without a target, only the unfinished and the most
    /// recently finished jobs.
    pub jobs: Vec<Job>,
    /// For a job or batch target: the outcome of everything already finished,
    /// in journal order. Rebuilt from the job rows, so pruning cannot lose it.
    pub finished: Vec<Event>,
}

impl Db {
    /// Events after `after`, oldest first. `CURSOR_EXPIRED` if some of them
    /// were pruned, or if `after` is newer than the journal.
    pub fn events_after(&self, after: Cursor, filter: &EventFilter, limit: u32) -> Result<EventPage> {
        self.read(|tx| {
            let latest = latest_cursor(tx)?;
            let pruned = counter(tx, PRUNED_THROUGH)?;
            if after > latest || after.0 < pruned {
                return Err(Error::new(
                    ErrorCode::CursorExpired,
                    Stage::Stream,
                    "This cursor is outside the retained history. Start again from a new snapshot.",
                )
                .into());
            }
            // One row beyond the limit tells whether more are waiting.
            let mut events = tx
                .prepare_cached(
                    "SELECT id, at, body FROM events
                     WHERE id > :after
                       AND (:job IS NULL OR job_id = :job)
                       AND (:batch IS NULL OR batch_id = :batch)
                       AND (:terminal = 0 OR terminal = 1)
                     ORDER BY id LIMIT :limit",
                )?
                .query_and_then(
                    named_params! {
                        ":after": int(after.0)?,
                        ":job": filter.job_id.as_ref().map(JobId::as_str),
                        ":batch": filter.batch_id.as_ref().map(BatchId::as_str),
                        ":terminal": filter.terminal_only,
                        ":limit": i64::from(limit) + 1,
                    },
                    event_from_row,
                )?
                .collect::<Outcome<Vec<_>>>()?;
            let more = events.len() > limit as usize;
            events.truncate(limit as usize);
            let cursor = if more { events.last().map_or(after, |e| e.cursor) } else { latest };
            Ok(EventPage { events, cursor, more })
        })
    }

    pub fn latest_cursor(&self) -> Result<Cursor> {
        self.read(latest_cursor)
    }

    /// The oldest event that can still be read. `None` when the journal is empty.
    pub fn oldest_cursor(&self) -> Result<Option<Cursor>> {
        self.read(|tx| {
            let id: Option<i64> = tx.query_row("SELECT MIN(id) FROM events", [], |r| r.get(0))?;
            Ok(id.map(|id| Cursor(id as u64)))
        })
    }

    /// Drops events recorded before `before`. Returns how many were removed.
    pub fn prune_events(&self, before: &Timestamp) -> Result<u64> {
        self.write(|tx| {
            let through: Option<i64> =
                tx.query_row("SELECT MAX(id) FROM events WHERE at < ?1", [&before.0], |r| r.get(0))?;
            let Some(through) = through else { return Ok(0) };
            let removed = tx.execute("DELETE FROM events WHERE id <= ?1", [through])?;
            set_counter(tx, PRUNED_THROUGH, through as u64)?;
            Ok(removed as u64)
        })
    }

    /// The starting point of a watch. `NOT_FOUND` if the target does not exist.
    pub fn snapshot(&self, filter: &EventFilter) -> Result<Snapshot> {
        self.read(|tx| {
            let cursor = latest_cursor(tx)?;
            let mut finished = Vec::new();
            let mut jobs = match (&filter.job_id, &filter.batch_id) {
                (Some(id), _) => vec![job_by_id(tx, id)?],
                (None, Some(batch)) => {
                    jobs::list(tx, &JobFilter { batch_id: Some(batch.clone()), ..Default::default() })?
                }
                (None, None) => jobs::overview(tx, RECENT_JOBS)?,
            };
            if let Some(batch) = &filter.batch_id {
                jobs.retain(|j| j.batch_id.as_ref() == Some(batch));
                let row = tx
                    .query_row(
                        "SELECT finished_at, finished_cursor FROM batches WHERE id = ?1",
                        [batch.as_str()],
                        |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, Option<i64>>(1)?)),
                    )
                    .optional()?;
                match row {
                    None => return Err(Error::not_found(format!("Batch {batch}")).into()),
                    Some((Some(at), Some(id))) if filter.job_id.is_none() => {
                        let summary = batch_summary(tx, batch)?;
                        let body = EventBody::BatchFinished { batch_id: batch.clone(), summary };
                        finished.push(event(Cursor(id as u64), Timestamp(at), body));
                    }
                    Some(_) => {}
                }
            }
            if filter.job_id.is_some() || filter.batch_id.is_some() {
                finished.extend(jobs.iter().filter_map(outcome));
                finished.sort_by_key(|e| e.cursor);
            }
            Ok(Snapshot { cursor, jobs, finished })
        })
    }

    pub fn queue_paused(&self) -> Result<bool> {
        Ok(self.value(QUEUE_PAUSED)?.unwrap_or(false))
    }

    /// Returns an event only if the setting changed.
    pub fn set_queue_paused(&self, paused: bool) -> Result<Option<Event>> {
        self.write(|tx| {
            if db::value(tx, QUEUE_PAUSED)?.unwrap_or(false) == paused {
                return Ok(None);
            }
            db::put_value(tx, QUEUE_PAUSED, &paused)?;
            append(tx, EventBody::QueueChanged { paused }).map(Some)
        })
    }

    /// Tells watchers how much work this worker has for other computers.
    pub fn hosted_changed(&self, hosted: u32) -> Result<Event> {
        self.write(|tx| append(tx, EventBody::HostedChanged { hosted }))
    }
}

fn outcome(job: &Job) -> Option<Event> {
    let (batch_id, job_id, attempt) = (job.batch_id.clone(), job.id.clone(), job.attempt);
    let body = match job.state {
        JobState::Completed => {
            EventBody::JobCompleted { batch_id, job_id, attempt, artifacts: job.artifacts.clone()? }
        }
        JobState::Failed => EventBody::JobFailed { batch_id, job_id, attempt, error: job.error.clone()? },
        JobState::Cancelled => {
            EventBody::JobCancelled { batch_id, job_id, attempt, error: job.error.clone()? }
        }
        _ => return None,
    };
    Some(event(job.cursor, job.finished_at.clone()?, body))
}

fn event(cursor: Cursor, at: Timestamp, body: EventBody) -> Event {
    Event { schema_version: EVENT_VERSION, cursor, at, body }
}

/// Adds to the journal inside the transaction that makes the event true.
pub(crate) fn append(tx: &Transaction<'_>, body: EventBody) -> Outcome<Event> {
    let at = Timestamp::now();
    tx.prepare_cached(
        "INSERT INTO events (at, job_id, batch_id, terminal, body) VALUES (?1, ?2, ?3, ?4, ?5)",
    )?
    .execute(params![
        at.0,
        body.job_id().map(JobId::as_str),
        body.batch_id().map(BatchId::as_str),
        body.is_terminal(),
        to_json(&body)?
    ])?;
    Ok(event(Cursor(tx.last_insert_rowid() as u64), at, body))
}

fn event_from_row(row: &Row<'_>) -> Outcome<Event> {
    Ok(event(Cursor(row.get::<_, i64>("id")? as u64), Timestamp(row.get("at")?), json(row, "body")?))
}
