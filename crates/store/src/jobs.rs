use crate::{
    Db,
    db::{self, int, json, json_opt, latest_cursor, tag, to_json},
    events::{QUEUE_PAUSED, append},
    fault::{Fault, Outcome},
};
use frameport_core::{
    BatchId, Cursor, Digest, Error, ErrorCode, JobId, PeerId, Result, Stage, Timestamp,
    api::JobFilter,
    event::{BatchSummary, Event, EventBody},
    job::{Artifacts, InputRef, Job, JobOffer, JobState, Progress, WorkerTarget},
    manifest::ShotManifest,
};
use rusqlite::{OptionalExtension, Row, Transaction, named_params, params};
use serde::Serialize;
use serde_json::json;
use std::collections::BTreeMap;

const LOCAL: &str = "local";
const POOL: &str = "pool";

fn worker_key(target: &WorkerTarget) -> &str {
    match target {
        WorkerTarget::Local => LOCAL,
        WorkerTarget::Peer(id) => id.as_str(),
        WorkerTarget::Pool => POOL,
    }
}

fn worker_from_key(key: String) -> WorkerTarget {
    match key.as_str() {
        LOCAL => WorkerTarget::Local,
        POOL => WorkerTarget::Pool,
        _ => WorkerTarget::Peer(PeerId(key)),
    }
}

/// A validated shot whose inputs are already in the object store.
#[derive(Clone, Debug, PartialEq)]
pub struct NewJob {
    pub manifest: ShotManifest,
    /// Same keys as `JobOffer::inputs`.
    pub inputs: BTreeMap<String, InputRef>,
    pub input_digest: Digest,
    /// Must name a saved profile revision.
    pub profile_revision: Digest,
    /// `Pool` lets any free worker take it.
    pub worker: WorkerTarget,
    /// Absolute destination directory on this machine.
    pub output_dir: String,
    /// How the caller spelled `output_dir`.
    pub output_label: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Submission {
    pub batch_id: Option<BatchId>,
    /// In manifest order.
    pub jobs: Vec<Job>,
    /// An identical earlier submission was found and nothing was written.
    pub existing: bool,
    /// Journal position right after the submission.
    pub cursor: Cursor,
    pub events: Vec<Event>,
}

/// A job with the frozen data needed to run and deliver it.
#[derive(Clone, Debug, PartialEq)]
pub struct JobRecord {
    pub job: Job,
    pub manifest: ShotManifest,
    pub inputs: BTreeMap<String, InputRef>,
    pub output_dir: String,
    pub output_label: Option<String>,
}

impl JobRecord {
    /// The offer for the current attempt.
    pub fn offer(&self) -> JobOffer {
        JobOffer {
            job_id: self.job.id.clone(),
            attempt: self.job.attempt,
            manifest: self.manifest.clone(),
            profile_revision: self.job.profile_revision.clone(),
            inputs: self.inputs.clone(),
            input_digest: self.job.input_digest.clone(),
        }
    }
}

/// A requested job state change.
#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    /// Any state that is not terminal.
    State(JobState),
    /// The files are published. Stores the receipt in the same transaction.
    Completed {
        artifacts: Artifacts,
        delivery: Delivery,
    },
    Failed(Error),
    Cancelled(Error),
    /// Starts a new attempt of a failed or cancelled job.
    Retry,
    /// Puts a job that did not render yet back in the queue as a new attempt,
    /// because a worker takes every attempt only once.
    TakeBack,
    /// Gives a pool job that its worker never accepted back to the pool, as a
    /// new attempt. The caller makes sure that the worker cannot have it.
    Release,
}

impl Change {
    fn target(&self) -> JobState {
        match self {
            Self::State(s) => *s,
            Self::Completed { .. } => JobState::Completed,
            Self::Failed(_) => JobState::Failed,
            Self::Cancelled(_) => JobState::Cancelled,
            Self::Retry | Self::TakeBack | Self::Release => JobState::Queued,
        }
    }
}

/// What was, or is about to be, published for one attempt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Delivery {
    /// Absolute destination directory. Never leaves this machine.
    pub directory: String,
    /// File names inside `directory`.
    pub video: String,
    pub report: String,
    pub log: Option<String>,
    /// Digest and length of the video.
    pub digest: Digest,
    pub bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeliveryRecord {
    pub job_id: JobId,
    pub attempt: u32,
    pub delivery: Delivery,
    /// `None` until the attempt completed. A file with a matching digest at an
    /// unpublished destination means a crash hit between publishing and recording.
    pub published_at: Option<Timestamp>,
}

/// History of one attempt.
#[derive(Clone, Debug, PartialEq)]
pub struct Attempt {
    pub attempt: u32,
    /// The last confirmed state.
    pub state: JobState,
    pub created_at: Timestamp,
    pub started_at: Option<Timestamp>,
    pub finished_at: Option<Timestamp>,
    pub error: Option<Error>,
}

impl Db {
    /// Queues one shot. Repeating identical content returns the existing job.
    /// Different content under the same `(project, external_id)` is
    /// `EXTERNAL_ID_CONFLICT`.
    pub fn submit(&self, project: &str, new: &NewJob) -> Result<Submission> {
        self.write(|tx| {
            if let Some(job) = job_by_external_id(tx, project, &new.manifest.external_id)? {
                if !same_content(&job, new) {
                    return Err(conflict(&new.manifest.external_id, &job));
                }
                return Ok(Submission {
                    batch_id: job.batch_id.clone(),
                    jobs: vec![job],
                    existing: true,
                    cursor: latest_cursor(tx)?,
                    events: Vec::new(),
                });
            }
            let (job, event) = insert_job(tx, project, None, 0, new)?;
            Ok(Submission {
                batch_id: None,
                cursor: event.cursor,
                jobs: vec![job],
                existing: false,
                events: vec![event],
            })
        })
    }

    /// Queues an ordered batch, all or nothing. Same idempotency rules as `submit`.
    pub fn submit_batch(&self, project: &str, external_id: &str, shots: &[NewJob]) -> Result<Submission> {
        let Some(first) = shots.first() else {
            return Err(Error::invalid("A batch needs at least one shot."));
        };
        if shots.iter().any(|s| s.profile_revision != first.profile_revision) {
            return Err(Error::invalid("Every shot in a batch must use the same profile revision."));
        }
        self.write(|tx| {
            let existing: Option<String> = tx
                .query_row(
                    "SELECT id FROM batches WHERE project = ?1 AND external_id = ?2",
                    [project, external_id],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(id) = existing.map(BatchId) {
                let jobs = list(tx, &JobFilter { batch_id: Some(id.clone()), ..Default::default() })?;
                let same = jobs.len() == shots.len()
                    && jobs
                        .iter()
                        .zip(shots)
                        .all(|(job, new)| job.external_id == new.manifest.external_id && same_content(job, new));
                if !same {
                    return Err(Error::new(
                        ErrorCode::ExternalIdConflict,
                        Stage::Request,
                        format!("Batch '{external_id}' was already submitted with different content. Use a new external_id."),
                    )
                    .with_details(json!({ "batch_id": id }))
                    .into());
                }
                return Ok(Submission {
                    batch_id: Some(id),
                    jobs,
                    existing: true,
                    cursor: latest_cursor(tx)?,
                    events: Vec::new(),
                });
            }

            let batch_id = BatchId::generate();
            tx.execute(
                "INSERT INTO batches (id, project, external_id, created_at) VALUES (?1, ?2, ?3, ?4)",
                params![batch_id.as_str(), project, external_id, Timestamp::now().0],
            )?;
            let mut jobs = Vec::with_capacity(shots.len());
            let mut events = Vec::with_capacity(shots.len());
            for (index, new) in (0..).zip(shots) {
                // A job belongs to one batch for good, so even an identical one cannot join.
                if let Some(job) = job_by_external_id(tx, project, &new.manifest.external_id)? {
                    return Err(conflict(&new.manifest.external_id, &job));
                }
                let (job, event) = insert_job(tx, project, Some(&batch_id), index, new)?;
                jobs.push(job);
                events.push(event);
            }
            Ok(Submission {
                batch_id: Some(batch_id),
                jobs,
                existing: false,
                cursor: latest_cursor(tx)?,
                events,
            })
        })
    }

    pub fn job(&self, id: &JobId) -> Result<Job> {
        self.read(|tx| job_by_id(tx, id))
    }

    /// Oldest first, which is also queue order.
    pub fn jobs(&self, filter: &JobFilter) -> Result<Vec<Job>> {
        self.read(|tx| list(tx, filter))
    }

    pub fn job_record(&self, id: &JobId) -> Result<JobRecord> {
        self.read(|tx| {
            let job = job_by_id(tx, id)?;
            let mut inputs = tx
                .prepare_cached("SELECT name, digest, size, filename FROM job_inputs WHERE job_id = ?1")?
                .query_and_then([id.as_str()], |r| {
                    let input = InputRef {
                        digest: tag(r, "digest")?,
                        size: r.get::<_, i64>("size")? as u64,
                        filename: r.get("filename")?,
                    };
                    Ok((r.get("name")?, input))
                })?
                .collect::<Outcome<BTreeMap<_, _>>>()?;
            tx.prepare_cached("SELECT manifest, output_dir, output_label FROM jobs WHERE id = ?1")?
                .query_and_then([id.as_str()], |r| {
                    Ok(JobRecord {
                        job: job.clone(),
                        manifest: json(r, "manifest")?,
                        inputs: std::mem::take(&mut inputs),
                        output_dir: r.get("output_dir")?,
                        output_label: r.get("output_label")?,
                    })
                })?
                .next()
                .unwrap_or_else(|| Err(Error::not_found(format!("Job {id}")).into()))
        })
    }

    pub fn attempts(&self, id: &JobId) -> Result<Vec<Attempt>> {
        self.read(|tx| {
            job_by_id(tx, id)?;
            tx.prepare_cached("SELECT * FROM attempts WHERE job_id = ?1 ORDER BY attempt")?
                .query_and_then([id.as_str()], |r| {
                    Ok(Attempt {
                        attempt: r.get("attempt")?,
                        state: tag(r, "state")?,
                        created_at: Timestamp(r.get("created_at")?),
                        started_at: r.get::<_, Option<_>>("started_at")?.map(Timestamp),
                        finished_at: r.get::<_, Option<_>>("finished_at")?.map(Timestamp),
                        error: json_opt(r, "error")?,
                    })
                })?
                .collect()
        })
    }

    /// The only way a job changes state. Writes the job, its attempt and its
    /// events in one transaction, including `batch.finished` when this was the
    /// last open member.
    ///
    /// `attempt` must be the current one, so late results of an earlier
    /// attempt are rejected. Repeating the current state of a running job does
    /// nothing and returns no events.
    pub fn change_job(&self, id: &JobId, attempt: u32, change: Change) -> Result<(Job, Vec<Event>)> {
        self.write(|tx| apply(tx, id, attempt, &change))
    }

    /// Fails an attempt and starts the next one, or does nothing at all.
    /// Stores `note` with it, so that no reader takes the failure for the
    /// outcome. A job that is being cancelled is not started again.
    pub fn fail_and_retry<T: Serialize>(
        &self,
        id: &JobId,
        attempt: u32,
        error: Error,
        note: (&str, &T),
    ) -> Result<(Job, Vec<Event>)> {
        self.write(|tx| {
            if job_by_id(tx, id)?.state == JobState::Cancelling {
                let message = format!("Job {id} is being cancelled and is not repeated.");
                return Err(Error::new(ErrorCode::InvalidState, Stage::Queue, message).into());
            }
            db::put_value(tx, note.0, note.1)?;
            let (_, mut events) = apply(tx, id, attempt, &Change::Failed(error))?;
            let (job, retried) = apply(tx, id, attempt, &Change::Retry)?;
            events.extend(retried);
            Ok((job, events))
        })
    }

    /// Cancels a waiting job at once and asks a running one to stop. Decides
    /// and changes in one transaction, because the job may start meanwhile.
    /// Repeating it does nothing and returns no events.
    pub fn cancel_job(&self, id: &JobId, reason: Error) -> Result<(Job, Vec<Event>)> {
        self.write(|tx| {
            let job = job_by_id(tx, id)?;
            let change = match job.state {
                JobState::Cancelled | JobState::Cancelling => return Ok((job, Vec::new())),
                state if state.is_active() => Change::State(JobState::Cancelling),
                _ => Change::Cancelled(reason),
            };
            apply(tx, id, job.attempt, &change)
        })
    }

    /// Puts every waiting job of a worker in the state that says why it waits.
    /// Returns the worker's unfinished jobs in queue order. A job that starts
    /// or ends at the same time is seen either before or after that.
    pub fn settle_queue(&self, worker: &WorkerTarget, connected: bool) -> Result<Vec<Job>> {
        self.write(|tx| {
            let resting = match (db::value(tx, QUEUE_PAUSED)?.unwrap_or(false), connected) {
                (true, _) => JobState::Paused,
                (_, true) => JobState::Queued,
                (_, false) => JobState::WaitingForWorker,
            };
            let states = JobState::ALL.into_iter().filter(|s| !s.is_terminal()).collect();
            let open = list(tx, &JobFilter { states, ..Default::default() })?;
            open.into_iter()
                .filter(|job| job.worker == *worker)
                .map(|job| {
                    if job.state.is_active() || job.state == resting {
                        return Ok(job);
                    }
                    Ok(apply(tx, &job.id, job.attempt, &Change::State(resting))?.0)
                })
                .collect()
        })
    }

    /// Puts every pool job that no worker took in the state that says why it
    /// waits: `connected` tells whether any worker could take one now. Returns
    /// them in queue order.
    pub fn settle_pool(&self, connected: bool) -> Result<Vec<Job>> {
        self.settle_queue(&WorkerTarget::Pool, connected)
    }

    /// Queued jobs that `worker` may begin: its own and those of the pool. In
    /// queue order.
    pub fn waiting_for(&self, worker: &WorkerTarget) -> Result<Vec<Job>> {
        self.read(|tx| {
            tx.prepare_cached(&format!(
                "{SELECT_JOB} WHERE j.state = 'queued' AND (j.worker = ?1 OR j.worker = ?2) ORDER BY j.seq"
            ))?
            .query_and_then([worker_key(worker), POOL], job_from_row)?
            .collect()
        })
    }

    /// Gives a pool job to `worker` for its current attempt. `None` if another
    /// worker took it first, or it is no longer waiting.
    pub fn claim_job(&self, id: &JobId, attempt: u32, worker: &WorkerTarget) -> Result<Option<(Job, Event)>> {
        if *worker == WorkerTarget::Pool {
            return Err(Error::internal("A job cannot be given to the pool."));
        }
        self.write(|tx| {
            let job = job_by_id(tx, id)?;
            let waits = matches!(job.state, JobState::Queued | JobState::WaitingForWorker);
            if job.attempt != attempt || job.worker != WorkerTarget::Pool || !waits {
                return Ok(None);
            }
            let body = EventBody::JobAssigned {
                batch_id: job.batch_id.clone(),
                job_id: id.clone(),
                attempt,
                worker: worker.clone(),
            };
            let event = append(tx, body)?;
            tx.prepare_cached(
                "UPDATE jobs SET worker = ?2, state = 'queued', updated_at = ?3, cursor = ?4 WHERE id = ?1",
            )?
            .execute(params![
                id.as_str(),
                worker_key(worker),
                event.at.0,
                int(event.cursor.0)?
            ])?;
            tx.prepare_cached("UPDATE attempts SET state = 'queued' WHERE job_id = ?1 AND attempt = ?2")?
                .execute(params![id.as_str(), attempt])?;
            Ok(Some((job_by_id(tx, id)?, event)))
        })
    }

    /// Retries every failed and cancelled member of a batch, all or nothing.
    pub fn retry_failed(&self, batch: &BatchId) -> Result<(Vec<Job>, Vec<Event>)> {
        self.write(|tx| {
            let members = list(tx, &JobFilter { batch_id: Some(batch.clone()), ..Default::default() })?;
            if members.is_empty() {
                return Err(Error::not_found(format!("Batch {batch}")).into());
            }
            let mut jobs = Vec::new();
            let mut events = Vec::new();
            for m in members.iter().filter(|m| matches!(m.state, JobState::Failed | JobState::Cancelled)) {
                let (job, new) = apply(tx, &m.id, m.attempt, &Change::Retry)?;
                jobs.push(job);
                events.extend(new);
            }
            Ok((jobs, events))
        })
    }

    /// Stores counters without an event. Ignored for an old attempt or a
    /// finished job. Every call reaches the disk, so callers limit the rate.
    pub fn set_progress(&self, id: &JobId, attempt: u32, progress: &Progress) -> Result<()> {
        self.write(|tx| {
            tx.prepare_cached(
                "UPDATE jobs SET progress = ?3, updated_at = ?4
                 WHERE id = ?1 AND attempt = ?2 AND state NOT IN ('completed', 'failed', 'cancelled')",
            )?
            .execute(params![id.as_str(), attempt, to_json(progress)?, Timestamp::now().0])?;
            Ok(())
        })
    }

    /// Counts and IDs by outcome. Unfinished members only count in `total`.
    pub fn batch_summary(&self, batch: &BatchId) -> Result<BatchSummary> {
        self.read(|tx| batch_summary(tx, batch))
    }

    /// Records where an attempt is about to publish. Call it before touching
    /// the destination, so a crash in between can be recognized.
    pub fn plan_delivery(&self, id: &JobId, attempt: u32, delivery: &Delivery) -> Result<()> {
        self.write(|tx| {
            let job = job_by_id(tx, id)?;
            if job.attempt != attempt || job.state.is_terminal() {
                return Err(stale(&job, attempt));
            }
            put_delivery(tx, id, attempt, delivery, None)
        })
    }

    pub fn delivery(&self, id: &JobId, attempt: u32) -> Result<Option<DeliveryRecord>> {
        self.read(|tx| {
            tx.prepare_cached("SELECT * FROM deliveries WHERE job_id = ?1 AND attempt = ?2")?
                .query_and_then(params![id.as_str(), attempt], delivery_from_row)?
                .next()
                .transpose()
        })
    }

    /// Every recorded delivery to this destination, newest first.
    pub fn deliveries_to(&self, directory: &str, video: &str) -> Result<Vec<DeliveryRecord>> {
        self.read(|tx| {
            tx.prepare_cached(
                "SELECT * FROM deliveries WHERE directory = ?1 AND video = ?2 ORDER BY planned_at DESC",
            )?
            .query_and_then([directory, video], delivery_from_row)?
            .collect()
        })
    }
}

fn same_content(job: &Job, new: &NewJob) -> bool {
    job.input_digest == new.input_digest && job.profile_revision == new.profile_revision
}

fn conflict(external_id: &str, job: &Job) -> Fault {
    Error::new(
        ErrorCode::ExternalIdConflict,
        Stage::Request,
        format!("'{external_id}' was already submitted as another shot. Use a new external_id."),
    )
    .with_details(json!({ "job_id": job.id, "batch_id": job.batch_id }))
    .into()
}

fn stale(job: &Job, attempt: u32) -> Fault {
    Error::new(
        ErrorCode::InvalidState,
        Stage::Queue,
        format!(
            "Job {} is on attempt {} and {}. Attempt {attempt} cannot change it.",
            job.id,
            job.attempt,
            name(job.state)
        ),
    )
    .into()
}

fn name(state: JobState) -> String {
    serde_json::to_value(state).ok().and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_default()
}

fn insert_job(
    tx: &Transaction<'_>,
    project: &str,
    batch: Option<&BatchId>,
    index: u32,
    new: &NewJob,
) -> Outcome<(Job, Event)> {
    let known: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM profile_revisions WHERE digest = ?1)",
        [new.profile_revision.as_str()],
        |r| r.get(0),
    )?;
    if !known {
        return Err(Error::not_found("The profile revision").at(Stage::Preflight).into());
    }
    let inputs: Vec<_> = new.inputs.iter().map(|(name, i)| (name.as_str(), &i.digest, i.size)).collect();
    require_objects(tx, &inputs)?;

    let id = JobId::generate();
    let now = Timestamp::now().0;
    tx.prepare_cached(
        "INSERT INTO jobs (id, project, external_id, batch_id, batch_index, state, attempt, input_digest,
             profile_revision, worker, pool, created_at, updated_at, progress, cursor, manifest, output_dir,
             output_label)
         VALUES (:id, :project, :external_id, :batch, :index, 'queued', 1, :input, :revision, :worker, :pool,
             :now, :now, :progress, 0, :manifest, :output_dir, :output_label)",
    )?
    .execute(named_params! {
        ":id": id.as_str(),
        ":project": project,
        ":external_id": new.manifest.external_id,
        ":batch": batch.map(BatchId::as_str),
        ":index": index,
        ":input": new.input_digest.as_str(),
        ":revision": new.profile_revision.as_str(),
        ":worker": worker_key(&new.worker),
        ":pool": new.worker == WorkerTarget::Pool,
        ":now": now,
        ":progress": to_json(&Progress::default())?,
        ":manifest": to_json(&new.manifest)?,
        ":output_dir": new.output_dir,
        ":output_label": new.output_label,
    })?;
    let mut insert = tx.prepare_cached(
        "INSERT INTO job_inputs (job_id, name, digest, size, filename) VALUES (?1, ?2, ?3, ?4, ?5)",
    )?;
    for (name, input) in &new.inputs {
        insert.execute(params![
            id.as_str(),
            name,
            input.digest.as_str(),
            int(input.size)?,
            input.filename
        ])?;
    }
    insert_attempt(tx, &id, 1)?;
    let event = append(
        tx,
        EventBody::JobState {
            batch_id: batch.cloned(),
            job_id: id.clone(),
            attempt: 1,
            state: JobState::Queued,
        },
    )?;
    set_cursor(tx, &id, event.cursor)?;
    Ok((job_by_id(tx, &id)?, event))
}

/// Eviction and this check run in transactions, so an accepted input stays pinned.
pub(crate) fn require_objects(tx: &Transaction<'_>, inputs: &[(&str, &Digest, u64)]) -> Outcome<()> {
    let mut find = tx.prepare_cached("SELECT size FROM objects WHERE digest = ?1")?;
    let mut missing = Vec::new();
    for (name, digest, size) in inputs {
        let stored: Option<i64> = find.query_row([digest.as_str()], |r| r.get(0)).optional()?;
        if stored != Some(int(*size)?) {
            missing.push(*name);
        }
    }
    if missing.is_empty() {
        return Ok(());
    }
    Err(Error::new(
        ErrorCode::InputMissing,
        Stage::Transfer,
        format!(
            "These inputs are not in the object store: {}. Import or transfer them again.",
            missing.join(", ")
        ),
    )
    .with_details(json!({ "inputs": missing }))
    .into())
}

fn insert_attempt(tx: &Transaction<'_>, id: &JobId, attempt: u32) -> Outcome<()> {
    tx.prepare_cached(
        "INSERT INTO attempts (job_id, attempt, state, created_at) VALUES (?1, ?2, 'queued', ?3)",
    )?
    .execute(params![id.as_str(), attempt, Timestamp::now().0])?;
    Ok(())
}

fn set_cursor(tx: &Transaction<'_>, id: &JobId, cursor: Cursor) -> Outcome<()> {
    tx.prepare_cached("UPDATE jobs SET cursor = ?2 WHERE id = ?1")?
        .execute(params![id.as_str(), int(cursor.0)?])?;
    Ok(())
}

fn apply(tx: &Transaction<'_>, id: &JobId, attempt: u32, change: &Change) -> Outcome<(Job, Vec<Event>)> {
    let job = job_by_id(tx, id)?;
    let next = change.target();
    if job.attempt != attempt {
        return Err(stale(&job, attempt));
    }
    if job.state == next && !next.is_terminal() && matches!(change, Change::State(_)) {
        return Ok((job, Vec::new()));
    }
    // `can_become` allows terminal -> queued for retries only, and needs the
    // payload that comes with the terminal variants.
    let shape_ok = match change {
        Change::State(s) => !s.is_terminal() && !job.state.is_terminal(),
        Change::Retry => job.state.is_terminal(),
        Change::TakeBack => matches!(job.state, JobState::Transferring | JobState::Preparing),
        Change::Release => {
            job.pool
                && job.worker != WorkerTarget::Pool
                && matches!(
                    job.state,
                    JobState::Queued
                        | JobState::WaitingForWorker
                        | JobState::Paused
                        | JobState::Transferring
                        | JobState::Preparing
                )
        }
        _ => true,
    };
    // A released job may already rest in the queue.
    let can_become = job.state.can_become(next) || matches!(change, Change::Release);
    if !shape_ok || !can_become {
        return Err(Error::new(
            ErrorCode::InvalidState,
            Stage::Queue,
            format!("Job {id} is {} and cannot become {}.", name(job.state), name(next)),
        )
        .into());
    }

    let batch_id = job.batch_id.clone();
    let job_id = id.clone();
    let body = match change {
        Change::Retry | Change::TakeBack | Change::Release => {
            if matches!(change, Change::TakeBack | Change::Release) {
                tx.prepare_cached(
                    "UPDATE attempts SET state = 'cancelled', finished_at = ?3 WHERE job_id = ?1 AND attempt = ?2",
                )?
                .execute(params![id.as_str(), attempt, Timestamp::now().0])?;
            }
            let attempt = attempt + 1;
            let mut inputs =
                tx.prepare_cached("SELECT name, digest, size FROM job_inputs WHERE job_id = ?1")?;
            let inputs = inputs
                .query_and_then([id.as_str()], |r| {
                    Ok((r.get("name")?, tag(r, "digest")?, r.get::<_, i64>("size")? as u64))
                })?
                .collect::<Outcome<Vec<(String, Digest, u64)>>>()?;
            // Inputs of a finished job may have been evicted since.
            require_objects(tx, &inputs.iter().map(|(n, d, s)| (n.as_str(), d, *s)).collect::<Vec<_>>())?;
            insert_attempt(tx, id, attempt)?;
            tx.prepare_cached("UPDATE jobs SET attempt = ?2, progress = ?3 WHERE id = ?1")?
                .execute(params![id.as_str(), attempt, to_json(&Progress::default())?])?;
            // Every attempt of a pool job goes to whichever worker is free then.
            tx.prepare_cached("UPDATE jobs SET worker = ?2 WHERE id = ?1 AND pool")?
                .execute(params![id.as_str(), POOL])?;
            if let Some(batch) = &batch_id {
                tx.prepare_cached(
                    "UPDATE batches SET finished_at = NULL, finished_cursor = NULL WHERE id = ?1",
                )?
                .execute([batch.as_str()])?;
            }
            EventBody::JobState { batch_id, job_id, attempt, state: next }
        }
        Change::State(_) => EventBody::JobState { batch_id, job_id, attempt, state: next },
        Change::Completed { artifacts, .. } => {
            EventBody::JobCompleted { batch_id, job_id, attempt, artifacts: artifacts.clone() }
        }
        Change::Failed(error) => EventBody::JobFailed { batch_id, job_id, attempt, error: error.clone() },
        Change::Cancelled(error) => {
            EventBody::JobCancelled { batch_id, job_id, attempt, error: error.clone() }
        }
    };
    let (error, artifacts) = match change {
        Change::Failed(e) | Change::Cancelled(e) => (Some(to_json(e)?), None),
        Change::Completed { artifacts, delivery } => {
            put_delivery(tx, id, attempt, delivery, Some(Timestamp::now()))?;
            (None, Some(to_json(artifacts)?))
        }
        _ => (None, None),
    };

    let event = append(tx, body)?;
    let started_at = match next {
        s if s.is_active() && s != JobState::Cancelling => job.started_at.or_else(|| Some(event.at.clone())),
        // The worker never accepted it, so this attempt has not started.
        JobState::Queued | JobState::WaitingForWorker | JobState::Paused => None,
        _ => job.started_at,
    }
    .map(|t| t.0);
    let finished_at = next.is_terminal().then(|| event.at.0.clone());
    let current = if matches!(change, Change::Retry | Change::TakeBack | Change::Release) {
        attempt + 1
    } else {
        attempt
    };
    tx.prepare_cached(
        "UPDATE jobs SET state = ?2, updated_at = ?3, started_at = ?4, finished_at = ?5, error = ?6,
             artifacts = ?7, cursor = ?8 WHERE id = ?1",
    )?
    .execute(params![
        id.as_str(),
        name(next),
        event.at.0,
        started_at,
        finished_at,
        error,
        artifacts,
        int(event.cursor.0)?
    ])?;
    tx.prepare_cached(
        "UPDATE attempts SET state = ?3, started_at = ?4, finished_at = ?5, error = ?6
         WHERE job_id = ?1 AND attempt = ?2",
    )?
    .execute(params![id.as_str(), current, name(next), started_at, finished_at, error])?;

    let mut events = vec![event];
    if let Some(batch) = job.batch_id.filter(|_| next.is_terminal()) {
        let summary = batch_summary(tx, &batch)?;
        let finished = summary.completed.len() + summary.failed.len() + summary.cancelled.len();
        if finished == summary.total as usize {
            let event = append(tx, EventBody::BatchFinished { batch_id: batch.clone(), summary })?;
            tx.prepare_cached("UPDATE batches SET finished_at = ?2, finished_cursor = ?3 WHERE id = ?1")?
                .execute(params![batch.as_str(), event.at.0, int(event.cursor.0)?])?;
            events.push(event);
        }
    }
    Ok((job_by_id(tx, id)?, events))
}

pub(crate) fn batch_summary(tx: &Transaction<'_>, batch: &BatchId) -> Outcome<BatchSummary> {
    let mut summary = BatchSummary::default();
    let mut query =
        tx.prepare_cached("SELECT id, state FROM jobs WHERE batch_id = ?1 ORDER BY batch_index")?;
    let members =
        query.query_and_then([batch.as_str()], |r| Outcome::Ok((JobId(r.get("id")?), tag(r, "state")?)))?;
    for member in members {
        let (id, state) = member?;
        summary.total += 1;
        match state {
            JobState::Completed => summary.completed.push(id),
            JobState::Failed => summary.failed.push(id),
            JobState::Cancelled => summary.cancelled.push(id),
            _ => {}
        }
    }
    if summary.total == 0 {
        return Err(Error::not_found(format!("Batch {batch}")).into());
    }
    Ok(summary)
}

const SELECT_JOB: &str = "SELECT j.*, j.worker = 'local' OR COALESCE(p.connected, 0) AS worker_connected
    FROM jobs j LEFT JOIN peers p ON p.id = j.worker";

pub(crate) fn job_by_id(tx: &Transaction<'_>, id: &JobId) -> Outcome<Job> {
    tx.prepare_cached(&format!("{SELECT_JOB} WHERE j.id = ?1"))?
        .query_and_then([id.as_str()], job_from_row)?
        .next()
        .unwrap_or_else(|| Err(Error::not_found(format!("Job {id}")).into()))
}

fn job_by_external_id(tx: &Transaction<'_>, project: &str, external_id: &str) -> Outcome<Option<Job>> {
    tx.prepare_cached(&format!("{SELECT_JOB} WHERE j.project = ?1 AND j.external_id = ?2"))?
        .query_and_then([project, external_id], job_from_row)?
        .next()
        .transpose()
}

/// Every unfinished job, and the `finished` ones that ended last. In queue order.
pub(crate) fn overview(tx: &Transaction<'_>, finished: u32) -> Outcome<Vec<Job>> {
    const FINISHED: &str = "state IN ('completed', 'failed', 'cancelled')";
    tx.prepare_cached(&format!(
        "{SELECT_JOB}
         WHERE NOT j.{FINISHED}
            OR j.seq IN (SELECT seq FROM jobs WHERE {FINISHED} ORDER BY cursor DESC LIMIT ?1)
         ORDER BY j.seq"
    ))?
    .query_and_then([finished], job_from_row)?
    .collect()
}

pub(crate) fn list(tx: &Transaction<'_>, filter: &JobFilter) -> Outcome<Vec<Job>> {
    let states = filter.states.iter().map(|s| name(*s)).collect::<Vec<_>>();
    let mut jobs = tx
        .prepare_cached(&format!(
            "{SELECT_JOB}
             WHERE (:batch IS NULL OR j.batch_id = :batch)
               AND (:external_id IS NULL OR j.external_id = :external_id)
               AND (:project IS NULL OR j.project = :project)
               AND (:states = '[]' OR j.state IN (SELECT value FROM json_each(:states)))
             ORDER BY j.seq DESC LIMIT :limit"
        ))?
        .query_and_then(
            named_params! {
                ":batch": filter.batch_id.as_ref().map(BatchId::as_str),
                ":external_id": filter.external_id,
                ":project": filter.project,
                ":states": to_json(&states)?,
                ":limit": filter.limit.map_or(-1, i64::from),
            },
            job_from_row,
        )?
        .collect::<Outcome<Vec<_>>>()?;
    jobs.reverse();
    Ok(jobs)
}

fn job_from_row(r: &Row<'_>) -> Outcome<Job> {
    Ok(Job {
        id: JobId(r.get("id")?),
        external_id: r.get("external_id")?,
        project: r.get("project")?,
        batch_id: r.get::<_, Option<_>>("batch_id")?.map(BatchId),
        batch_index: r.get("batch_index")?,
        state: tag(r, "state")?,
        attempt: r.get("attempt")?,
        input_digest: tag(r, "input_digest")?,
        profile_revision: tag(r, "profile_revision")?,
        worker: worker_from_key(r.get("worker")?),
        pool: r.get("pool")?,
        worker_connected: r.get("worker_connected")?,
        created_at: Timestamp(r.get("created_at")?),
        updated_at: Timestamp(r.get("updated_at")?),
        started_at: r.get::<_, Option<_>>("started_at")?.map(Timestamp),
        finished_at: r.get::<_, Option<_>>("finished_at")?.map(Timestamp),
        progress: json(r, "progress")?,
        error: json_opt(r, "error")?,
        artifacts: json_opt(r, "artifacts")?,
        cursor: Cursor(r.get::<_, i64>("cursor")? as u64),
    })
}

fn put_delivery(
    tx: &Transaction<'_>,
    id: &JobId,
    attempt: u32,
    d: &Delivery,
    published_at: Option<Timestamp>,
) -> Outcome<()> {
    tx.prepare_cached(
        "INSERT OR REPLACE INTO deliveries
             (job_id, attempt, directory, video, report, log, digest, bytes, planned_at, published_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
    )?
    .execute(params![
        id.as_str(),
        attempt,
        d.directory,
        d.video,
        d.report,
        d.log,
        d.digest.as_str(),
        int(d.bytes)?,
        Timestamp::now().0,
        published_at.map(|t| t.0)
    ])?;
    Ok(())
}

fn delivery_from_row(r: &Row<'_>) -> Outcome<DeliveryRecord> {
    Ok(DeliveryRecord {
        job_id: JobId(r.get("job_id")?),
        attempt: r.get("attempt")?,
        delivery: Delivery {
            directory: r.get("directory")?,
            video: r.get("video")?,
            report: r.get("report")?,
            log: r.get("log")?,
            digest: tag(r, "digest")?,
            bytes: r.get::<_, i64>("bytes")? as u64,
        },
        published_at: r.get::<_, Option<_>>("published_at")?.map(Timestamp),
    })
}
