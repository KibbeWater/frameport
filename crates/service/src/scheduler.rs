//! Moves jobs from the queue to their workers.
//!
//! Every worker has one lane. A lane hands out jobs in queue order. The next
//! one goes to the worker while the current one renders, so that the worker can
//! load it early, and finished videos are fetched meanwhile. Whatever
//! interrupts a job, it continues by asking the worker what became of the
//! attempt.
//!
//! A pool job has no worker until a lane with room claims its attempt. A lane
//! that has nothing to render claims first. Until the worker could have heard
//! of the attempt, a lane that loses its worker gives the job back to the pool
//! as a new attempt. After that, the attempt stays with its worker.

use crate::{
    SELF,
    attempts::{Automatic, OpenAttempt, OpenAttempts},
    delivery::{self, Shipment, Step},
    is_interruption, lock,
    service::Inner,
    transfer::{self, Report},
    workers::capability_errors,
};
use frameport_core::{
    Error, ErrorCode, JobId, PeerId, Result, Stage, Timestamp,
    api::{JobFilter, StopMode},
    job::{Job, JobState, Progress, WorkerTarget},
    peer::WorkerJobStatus,
    traits::{WorkerEndpoint, unavailable},
};
use frameport_store::{Change, JobRecord, LogRole};
use futures::{StreamExt, stream::FuturesUnordered};
use std::{
    collections::{HashMap, HashSet},
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::time::{Instant, sleep_until};

const MAX_DELAY: Duration = Duration::from_secs(300);
/// Failed calls in a row to a connected worker before an attempt that makes
/// no progress is given up. Waiting for an unreachable worker has no limit.
const MAX_STRIKES: u32 = 12;
/// Jobs that a worker has without having rendered them: the one that renders
/// and the one after it.
const MAX_AHEAD: usize = 2;
/// Jobs in progress for one worker, also those whose video is on its way.
const MAX_OPEN: usize = 5;
/// Offers of one attempt while the worker keeps losing its inputs.
const MAX_OFFERS: usize = 3;
/// How long a worker keeps an export that could not be delivered.
const KEEP_EXPORT_MS: i64 = 7 * 24 * 60 * 60 * 1000;

type Worker = Arc<dyn WorkerEndpoint>;

/// Which workers have a lane, and when failed jobs may run again.
#[derive(Default)]
pub(crate) struct Backoff {
    lanes: Mutex<Vec<WorkerTarget>>,
    not_before: Mutex<HashMap<JobId, Instant>>,
    /// Lanes whose worker has nothing to render and would take a job now.
    idle: Mutex<HashSet<WorkerTarget>>,
    /// Workers that cannot render a pool job. Forgotten when the user retries.
    excluded: Mutex<HashMap<JobId, HashSet<WorkerTarget>>>,
}

impl Backoff {
    fn is_excluded(&self, job: &JobId, target: &WorkerTarget) -> bool {
        lock(&self.excluded).get(job).is_some_and(|e| e.contains(target))
    }
}

/// Failures that say something about the worker rather than the shot. A pool
/// job that meets one tries another worker.
fn is_about_worker(error: &Error) -> bool {
    matches!(
        error.code,
        ErrorCode::RendererUnavailable
            | ErrorCode::AuthorizationRequired
            | ErrorCode::PermissionDenied
            | ErrorCode::PeerRevoked
            | ErrorCode::ProtocolMismatch
            | ErrorCode::UnsupportedVersion
            | ErrorCode::UnsupportedSetting
            | ErrorCode::UnsupportedExtension
            | ErrorCode::DependencyMissing
            | ErrorCode::ActivationFailed
            | ErrorCode::InsufficientDisk
            | ErrorCode::LimitExceeded
    )
}

fn delay(first: Duration, tries: u32) -> Duration {
    first.saturating_mul(1 << tries.min(16)).min(MAX_DELAY)
}

fn cancelled() -> Error {
    Error::new(ErrorCode::Cancelled, Stage::Queue, "The render was cancelled.")
}

fn open_states() -> Vec<JobState> {
    JobState::ALL.into_iter().filter(|s| !s.is_terminal()).collect()
}

pub(crate) async fn start_lanes(inner: &Arc<Inner>) -> Result<()> {
    let (peers, jobs) = inner
        .with_store(|s| {
            Ok((s.db.peers()?, s.db.jobs(&JobFilter { states: open_states(), ..Default::default() })?))
        })
        .await?;
    inner.start_lane(WorkerTarget::Local);
    let peers = peers.into_iter().filter(|p| !p.revoked).map(|p| WorkerTarget::Peer(p.id));
    for target in peers.chain(jobs.into_iter().map(|j| j.worker)) {
        inner.start_lane(target);
    }
    Ok(())
}

/// What a lane does next.
#[derive(Default)]
struct Next {
    /// Begin or go on with these.
    work: Vec<JobRecord>,
    /// Look again at this moment, or at the next change.
    until: Option<Instant>,
}

impl Inner {
    pub fn start_lane(self: &Arc<Self>, target: WorkerTarget) {
        if target == WorkerTarget::Pool {
            // Every worker's lane takes pool jobs.
            return;
        }
        let mut lanes = lock(&self.backoff.lanes);
        if !lanes.contains(&target) {
            lanes.push(target.clone());
            self.spawn(lane(self.clone(), target));
        }
    }

    /// Starts a new attempt right away.
    pub async fn retry(self: &Arc<Self>, id: JobId) -> Result<Job> {
        let copy = id.clone();
        let job = self.with_store(move |s| {
            let job = s.db.job(&copy)?;
            s.db.change_job(&copy, job.attempt, Change::Retry).map(|(job, _)| job)
        });
        let job = job.await?;
        lock(&self.backoff.excluded).remove(&job.id);
        self.requeued(&job);
        Ok(job)
    }

    pub fn requeued(self: &Arc<Self>, job: &Job) {
        lock(&self.backoff.not_before).remove(&job.id);
        self.progress.forget(&job.id);
        self.start_lane(job.worker.clone());
        self.poke();
    }

    /// Cancels a waiting job at once. A running one stops when its worker
    /// confirms it.
    pub async fn cancel(&self, id: JobId) -> Result<Job> {
        let (job, _) = self.with_store(move |s| s.db.cancel_job(&id, cancelled())).await?;
        self.poke();
        Ok(job)
    }

    /// Follows the worker's stages. Returns whether the lane still works on
    /// this attempt. If not, the job was paused, ended or started again by
    /// someone else, and nothing more may be done for the attempt. A running
    /// job that refuses the change, such as one that is being cancelled, stays
    /// as it is.
    async fn advance(&self, job: &Job, state: JobState) -> Result<bool> {
        let (id, attempt) = (job.id.clone(), job.attempt);
        let progress = self.progress.get(&id, attempt);
        self.with_store(move |s| {
            if let Some(progress) = progress {
                s.db.set_progress(&id, attempt, &progress)?;
            }
            match s.db.change_job(&id, attempt, Change::State(state)) {
                Err(e) if e.code == ErrorCode::InvalidState => {
                    let now = s.db.job(&id)?;
                    Ok(now.attempt == attempt && now.state.is_active())
                }
                other => other.map(|_| true),
            }
        })
        .await
    }

    async fn state_of(&self, job: &Job) -> Result<JobState> {
        let id = job.id.clone();
        self.with_store(move |s| s.db.job(&id).map(|j| j.state)).await
    }

    /// Resolves when the user cancels `job`, or when this attempt is over.
    async fn cancellation(&self, job: &Job) {
        let mut wakes = self.wakes();
        loop {
            wakes.borrow_and_update();
            let id = job.id.clone();
            let ended = |now: Job| {
                now.attempt != job.attempt || now.state == JobState::Cancelling || now.state.is_terminal()
            };
            if self.with_store(move |s| s.db.job(&id)).await.is_ok_and(ended) {
                return;
            }
            // The sender lives in `self`, so this cannot fail.
            let _ = wakes.changed().await;
        }
    }

    /// Whether `job` should not render now although its worker may have it: the
    /// queue was paused or the service stops, and another shot comes first.
    async fn is_put_off(&self, job: &Job) -> Result<bool> {
        let stops = *self.stop.borrow() == Some(StopMode::Drain);
        let (id, target) = (job.id.clone(), job.worker.clone());
        self.with_store(move |s| {
            if !stops && !s.db.queue_paused()? {
                return Ok(false);
            }
            let jobs = s.db.jobs(&JobFilter { states: open_states(), ..Default::default() })?;
            let waits = |j: &Job| matches!(j.state, JobState::Transferring | JobState::Preparing);
            let mut lane = jobs.iter().filter(|j| j.worker == target && j.state.is_active());
            // In queue order, so among waiting shots the first one is next.
            let first = lane.clone().find(|j| waits(j)).is_some_and(|j| j.id == id);
            let renders = lane.any(|j| matches!(j.state, JobState::Rendering | JobState::Cancelling));
            Ok(!first || renders)
        })
        .await
    }

    /// Resolves when `job` is put off.
    async fn put_off(&self, job: &Job) {
        let mut wakes = self.wakes();
        loop {
            wakes.borrow_and_update();
            if self.is_put_off(job).await.unwrap_or(false) {
                return;
            }
            let _ = wakes.changed().await;
        }
    }

    /// Puts a job that its worker did not begin to render back in the queue.
    async fn take_back(&self, job: &Job, worker: &Worker) -> Result<()> {
        let (id, attempt) = (job.id.clone(), job.attempt);
        self.with_store(move |s| match s.db.change_job(&id, attempt, Change::TakeBack) {
            // Someone cancelled it meanwhile, which the next turn handles.
            Err(e) if e.code == ErrorCode::InvalidState => Ok(()),
            other => other.map(drop),
        })
        .await?;
        self.progress.forget(&job.id);
        // If this fails, the lane settles the old attempt later.
        if let Err(e) = worker.cancel(SELF, &job.id, attempt).await {
            tracing::debug!(job = %job.id, code = ?e.code, "a waiting shot is withdrawn later: {e}");
        }
        self.poke();
        Ok(())
    }

    /// Records the end of an attempt, and starts another one if that can help.
    async fn fail(&self, record: &JobRecord, error: Error) -> Result<()> {
        let job = record.job.clone();
        let elsewhere = self.elsewhere(&job, &error).await?;
        let max = self.settings.borrow().max_retries;
        let progress = self.progress.get(&job.id, job.attempt);
        tracing::info!(job = %job.id, attempt = job.attempt, code = ?error.code, "attempt failed: {error}");
        let retried = self
            .with_store(move |s| {
                if let Some(progress) = progress {
                    s.db.set_progress(&job.id, job.attempt, &progress)?;
                }
                let now = s.db.job(&job.id)?;
                if now.attempt != job.attempt || now.state.is_terminal() {
                    // The user ended it meanwhile, so nothing is left to fail.
                    return Ok(None);
                }
                if now.state == JobState::Cancelling {
                    s.db.change_job(&job.id, job.attempt, Change::Cancelled(cancelled()))?;
                    return Ok(None);
                }
                let automatic = Automatic::of(&s.db, &job.id)?;
                if let Some(elsewhere) = &elsewhere {
                    automatic.move_on(&s.db, &job.id, job.attempt, error.clone())?;
                    let note = format!(
                        "Attempt {} failed on this worker and goes to {elsewhere}: {error}\n",
                        job.attempt
                    );
                    if let Err(e) = s.db.append_log(LogRole::Controller, &job.id, job.attempt, &note) {
                        tracing::warn!(job = %job.id, "could not add to the log: {e}");
                    }
                    return Ok(None);
                }
                let used = automatic.used(job.attempt);
                // After an unknown outcome, only the user can know that no export is running.
                if error.retryable && error.code != ErrorCode::OutcomeUnknown && used < max {
                    match automatic.repeat(&s.db, &job.id, job.attempt, error.clone()) {
                        Ok(()) => {
                            let note = format!("Attempt {} failed and is repeated: {error}\n", job.attempt);
                            if let Err(e) = s.db.append_log(LogRole::Controller, &job.id, job.attempt, &note)
                            {
                                tracing::warn!(job = %job.id, "could not add to the log: {e}");
                            }
                            return Ok(Some(used));
                        }
                        Err(e) => tracing::warn!(job = %job.id, code = ?e.code, "could not repeat it: {e}"),
                    }
                }
                s.db.change_job(&job.id, job.attempt, Change::Failed(error))?;
                Ok(None)
            })
            .await?;
        if let Some(used) = retried {
            let at = Instant::now() + delay(self.options.retry_delay, used);
            lock(&self.backoff.not_before).insert(record.job.id.clone(), at);
        }
        self.progress.forget(&record.job.id);
        self.poke();
        Ok(())
    }

    /// Whether a pool job should try another worker after `error`, and which
    /// workers are left. Excludes this worker from the job if so.
    async fn elsewhere(&self, job: &Job, error: &Error) -> Result<Option<String>> {
        if !job.pool || job.worker == WorkerTarget::Pool || !is_about_worker(error) {
            return Ok(None);
        }
        let members = self.pool_members().await?;
        let left: Vec<_> = members
            .into_iter()
            .filter(|m| *m != job.worker && !self.backoff.is_excluded(&job.id, m))
            .collect();
        if left.is_empty() {
            return Ok(None);
        }
        lock(&self.backoff.excluded).entry(job.id.clone()).or_default().insert(job.worker.clone());
        let mut names = Vec::new();
        for target in &left {
            names.push(self.worker_name(target).await);
        }
        Ok(Some(names.join(", ")))
    }

    /// Gives a pool job that its worker cannot know back to the pool.
    async fn release(&self, job: &Job) -> Result<()> {
        let (id, attempt) = (job.id.clone(), job.attempt);
        let released = self.with_store(move |s| match s.db.change_job(&id, attempt, Change::Release) {
            // Someone cancelled or released it meanwhile, which the next turn handles.
            Err(e) if e.code == ErrorCode::InvalidState => Ok(false),
            other => other.map(|_| true),
        });
        if released.await? {
            tracing::debug!(job = %job.id, attempt = job.attempt, "back in the pool");
            self.progress.forget(&job.id);
            self.poke();
        }
        Ok(())
    }

    /// Ends an attempt whose cancellation is complete. A job that someone else
    /// paused, ended or started again stays as it is.
    async fn finish_cancelled(&self, job: &Job) -> Result<()> {
        let (id, attempt) = (job.id.clone(), job.attempt);
        self.with_store(move |s| {
            let now = s.db.job(&id)?;
            if now.attempt == attempt && now.state == JobState::Cancelling {
                s.db.change_job(&id, attempt, Change::Cancelled(cancelled()))?;
            }
            Ok(())
        })
        .await?;
        self.progress.forget(&job.id);
        Ok(())
    }

    /// Whether the worker may have an unfinished export of this attempt.
    async fn may_be_running(&self, job: &Job) -> Result<bool> {
        let open = OpenAttempts::all(&self.store.db)?;
        let offered = open.iter().any(|o| o.job == job.id && o.attempt == job.attempt);
        Ok(offered && self.state_of(job).await? != JobState::Returning)
    }

    /// Whether `error` leaves a render on the worker as it was. A full disk or
    /// a failed database write, here or there, says nothing about the render.
    async fn is_undecided(&self, error: &Error, job: &Job, worker: &Worker) -> Result<bool> {
        if !matches!(error.code, ErrorCode::Internal | ErrorCode::InsufficientDisk) {
            return Ok(is_interruption(error));
        }
        Ok(self.may_be_running(job).await?
            && !matches!(worker.job_status(SELF, &job.id, job.attempt).await, Ok(None)))
    }

    fn bytes_moved(&self, job: &Job) -> (u64, u64) {
        self.progress.get(&job.id, job.attempt).map_or((0, 0), |p| (p.bytes_sent, p.bytes_received))
    }

    /// Tells the worker that nothing more is needed from an attempt. If that
    /// fails now, the lane does it again later.
    async fn close_attempt(&self, worker: &Worker, job: &JobId, attempt: u32) -> Result<()> {
        match worker.acknowledge(SELF, job, attempt).await {
            Err(e) if e.code != ErrorCode::NotFound => Err(e),
            _ => self.open_attempts.remove(&self.store.db, job, attempt),
        }
    }

    async fn settle_queue(&self, target: &WorkerTarget, connected: bool) -> Result<Vec<Job>> {
        let target = target.clone();
        self.with_store(move |s| s.db.settle_queue(&target, connected)).await
    }

    /// Picks the jobs to work on beside those in `busy`. Ones that were started
    /// before always go on.
    async fn next(&self, target: &WorkerTarget, connected: bool, busy: &[JobId]) -> Result<Next> {
        let jobs = self.settle_queue(target, connected).await?;
        if let WorkerTarget::Peer(id) = target
            && let Some(remote) = self.network.remote(id)
        {
            let own = jobs.iter().any(|j| j.state != JobState::Paused);
            remote.set_pending_jobs(own || self.pool_waits_for(target).await?);
        }
        let mut next = Next::default();
        let open = OpenAttempts::all(&self.store.db)?;
        let offered = |job: &Job| open.iter().any(|o| o.job == job.id && o.attempt == job.attempt);
        for job in jobs.iter().filter(|j| !busy.contains(&j.id)) {
            if !job.state.is_active() {
                if !connected && job.pool && !offered(job) {
                    self.release(job).await?;
                }
                continue;
            }
            if connected {
                next.work.push(self.record_of(job).await?);
                continue;
            }
            if !offered(job) {
                // The worker cannot know this attempt, so nothing has to be asked.
                match job.state {
                    JobState::Cancelling => self.finish_cancelled(job).await?,
                    JobState::Transferring if job.pool => self.release(job).await?,
                    // A refusal means that the user cancelled it, which the next turn handles.
                    JobState::Transferring => {
                        self.advance(job, JobState::WaitingForWorker).await?;
                    }
                    _ => continue,
                }
                self.poke();
            }
        }
        let taken = |j: &&Job| j.state.is_active() || busy.contains(&j.id);
        let unrendered = jobs
            .iter()
            .filter(taken)
            .filter(|j| !matches!(j.state, JobState::Validating | JobState::Returning));
        // Shots often share files. Two uploads of one file would undo each
        // other's progress, so the last shot has to be accepted first.
        let accepted = |j: &Job| {
            !matches!(j.state, JobState::Queued | JobState::WaitingForWorker | JobState::Transferring)
        };
        let is_full = unrendered.clone().count() >= MAX_AHEAD || !unrendered.clone().all(accepted);
        let has_room = connected && !is_full && jobs.iter().filter(taken).count() < MAX_OPEN;
        let idle = has_room && unrendered.clone().count() == 0;
        self.set_idle(target, idle);
        self.settle_pool().await?;
        if !has_room {
            return Ok(next);
        }
        let now = Instant::now();
        let target_copy = target.clone();
        let waiting = self.with_store(move |s| s.db.waiting_for(&target_copy)).await?;
        for job in waiting.iter().filter(|j| !busy.contains(&j.id)) {
            let at = lock(&self.backoff.not_before).get(&job.id).copied().filter(|at| *at > now);
            if let Some(at) = at {
                next.until = Some(next.until.map_or(at, |s| s.min(at)));
                continue;
            }
            if job.worker != WorkerTarget::Pool {
                next.work.push(self.record_of(job).await?);
                next.until = None;
                break;
            }
            let record = self.record_of(job).await?;
            if !self.may_take(target, &record, idle).await? {
                continue;
            }
            let (id, attempt, worker) = (job.id.clone(), job.attempt, target.clone());
            let claimed = self.with_store(move |s| s.db.claim_job(&id, attempt, &worker)).await?;
            if let Some((job, _)) = claimed {
                tracing::debug!(job = %job.id, attempt = job.attempt, worker = ?target, "claimed from the pool");
                next.work.push(JobRecord { job, ..record });
                next.until = None;
                break;
            }
        }
        Ok(next)
    }

    /// Remembers whether `target` would take a job now. When that changes, the
    /// other lanes look again, because they may leave a pool job to this one.
    fn set_idle(&self, target: &WorkerTarget, idle: bool) {
        let changed = {
            let mut lanes = lock(&self.backoff.idle);
            if idle { lanes.insert(target.clone()) } else { lanes.remove(target) }
        };
        if changed {
            self.poke();
        }
    }

    /// Whether `target` could render this pool job, judged by what it said last.
    async fn can_render(&self, target: &WorkerTarget, record: &JobRecord) -> Result<bool> {
        if self.backoff.is_excluded(&record.job.id, target) {
            return Ok(false);
        }
        let Some(info) = self.last_info(target).await? else { return Ok(false) };
        Ok(capability_errors(&info, &record.manifest).iter().all(|e| e.retryable))
    }

    /// Whether this lane should claim a pool job. A lane that renders already
    /// leaves it to a lane with nothing to do.
    async fn may_take(&self, target: &WorkerTarget, record: &JobRecord, idle: bool) -> Result<bool> {
        if !self.pool_members().await?.contains(target) || !self.can_render(target, record).await? {
            return Ok(false);
        }
        if idle {
            return Ok(true);
        }
        let others: Vec<_> = lock(&self.backoff.idle).iter().filter(|t| *t != target).cloned().collect();
        for other in others {
            if self.endpoint(&other).is_some() && self.can_render(&other, record).await? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Whether a pool job waits that `target` might take. A worker reached
    /// over the internet connects only when it has work, and a pool job
    /// becomes its work only once it is connected.
    async fn pool_waits_for(&self, target: &WorkerTarget) -> Result<bool> {
        if !self.pool_members().await?.contains(target) {
            return Ok(false);
        }
        let target_copy = target.clone();
        let waiting = self.with_store(move |s| s.db.waiting_for(&target_copy)).await?;
        Ok(waiting.iter().any(|j| j.worker == WorkerTarget::Pool && !self.backoff.is_excluded(&j.id, target)))
    }

    /// Puts pool jobs that no worker took in the state that says why they wait.
    async fn settle_pool(&self) -> Result<()> {
        let members = self.pool_members().await?;
        let connected = members.iter().any(|m| self.endpoint(m).is_some());
        self.with_store(move |s| s.db.settle_pool(connected).map(drop)).await
    }

    async fn record_of(&self, job: &Job) -> Result<JobRecord> {
        let id = job.id.clone();
        self.with_store(move |s| s.db.job_record(&id)).await
    }

    /// Ends every open job of a worker that will never take them.
    async fn fail_all(&self, target: &WorkerTarget, error: &Error) -> Result<()> {
        let jobs = self
            .with_store(|s| s.db.jobs(&JobFilter { states: open_states(), ..Default::default() }))
            .await?;
        for job in jobs.into_iter().filter(|j| j.worker == *target) {
            let id = job.id.clone();
            let record = self.with_store(move |s| s.db.job_record(&id)).await?;
            delivery::discard(&record, job.attempt).await;
            self.fail(&record, error.clone().retryable(false)).await?;
        }
        Ok(())
    }

    /// Why this worker is gone for good, if it is.
    async fn rejection(&self, target: &WorkerTarget) -> Result<Option<Error>> {
        let WorkerTarget::Peer(id) = target else { return Ok(None) };
        let peer: PeerId = id.clone();
        let trusted = self.with_store(move |s| Ok(s.db.peer(&peer).is_ok_and(|p| !p.revoked))).await?;
        if trusted {
            return Ok(self.network.rejected_by(id));
        }
        let message = "The worker is no longer paired with this device. Pair it again and retry the shot.";
        Ok(Some(Error::new(ErrorCode::PeerRevoked, Stage::Queue, message)))
    }

    /// An earlier attempt whose good export is still on its worker. A pool job
    /// may have had its earlier attempts on other workers.
    pub async fn retained(&self, record: &JobRecord) -> Result<Option<Shipment>> {
        let job = &record.job;
        let mut open = OpenAttempts::all(&self.store.db)?;
        open.retain(|o| o.job == job.id && o.attempt <= job.attempt);
        for OpenAttempt { attempt: source, worker: target, .. } in open.into_iter().rev() {
            let Some(worker) = self.endpoint(&target) else { continue };
            let status = worker.job_status(SELF, &job.id, source).await?;
            if let Some(result) = status.filter(|s| s.state == JobState::Returning).and_then(|s| s.result) {
                let record = record.clone();
                return Ok(Some(Shipment { record, worker, source, result, transfer_ms: None }));
            }
        }
        Ok(None)
    }

    /// Settles attempts that ended here without the worker hearing about it.
    async fn settle_attempts(&self, target: &WorkerTarget, worker: &Worker, busy: &[JobId]) -> Result<()> {
        for open in OpenAttempts::all(&self.store.db)?.into_iter().filter(|o| o.worker == *target) {
            let OpenAttempt { job: id, attempt, .. } = open;
            if busy.contains(&id) {
                continue;
            }
            let copy = id.clone();
            let job = match self.with_store(move |s| s.db.job(&copy)).await {
                Err(e) if e.code == ErrorCode::NotFound => None,
                other => Some(other?),
            };
            if job.as_ref().is_some_and(|j| !j.state.is_terminal() && j.attempt == attempt) {
                continue;
            }
            match worker.job_status(SELF, &id, attempt).await? {
                None => self.open_attempts.remove(&self.store.db, &id, attempt)?,
                Some(status) if status.state == JobState::Returning => {
                    if !job.is_some_and(|j| may_need_export(&j)) {
                        self.close_attempt(worker, &id, attempt).await?;
                    }
                }
                Some(status) if status.state.is_terminal() => {
                    self.close_attempt(worker, &id, attempt).await?;
                }
                Some(_) => drop(worker.cancel(SELF, &id, attempt).await?),
            }
        }
        Ok(())
    }

    /// Works on one job until it ends. An interruption is returned as an
    /// error and leaves the job as it is.
    async fn work(self: &Arc<Self>, record: &JobRecord, worker: &Worker) -> Result<()> {
        let job = &record.job;
        if self.is_published(job).await? {
            // The next turn acknowledges the export.
            return Ok(());
        }
        let status = worker.job_status(SELF, &job.id, job.attempt).await?;
        self.reach(Step::Chosen).await;
        let (status, transfer_ms) = match (status, job.state) {
            (Some(status), _) => (status, None),
            (None, JobState::Cancelling) => return self.finish_cancelled(job).await,
            (None, JobState::Rendering | JobState::Validating | JobState::Returning) => {
                let message = "The worker no longer knows this attempt, so its outcome cannot be confirmed. \
                               Make sure that no export is running there, then retry the shot.";
                return Err(Error::new(ErrorCode::OutcomeUnknown, Stage::Render, message));
            }
            (None, _) => {
                if let Some(shipment) = self.retained(record).await? {
                    return self.ship(shipment).await;
                }
                match self.dispatch(record, worker).await? {
                    Some((status, transfer_ms)) => (status, Some(transfer_ms)),
                    None => return self.finish_cancelled(job).await,
                }
            }
        };
        self.follow(record, worker, status, transfer_ms).await
    }

    /// Sends what the worker lacks and offers the job. `None` if the job was
    /// cancelled or paused before the offer.
    async fn dispatch(&self, record: &JobRecord, worker: &Worker) -> Result<Option<(WorkerJobStatus, u64)>> {
        let job = &record.job;
        let started = Instant::now();
        if !self.advance(job, JobState::Transferring).await? {
            return Ok(None);
        }
        for round in 1.. {
            tokio::select! {
                biased;
                () = self.cancellation(job) => return Ok(None),
                () = self.put_off(job) => {
                    // Nothing was offered, so it is still the same attempt.
                    self.advance(job, JobState::Queued).await?;
                    self.poke();
                    return Ok(None);
                }
                prepared = self.prepare_worker(record, worker) => prepared?,
            }
            let open = OpenAttempt { worker: job.worker.clone(), job: job.id.clone(), attempt: job.attempt };
            self.open_attempts.add(&self.store.db, open)?;
            // Not cancellable: a lost answer would leave a render that nobody follows.
            match worker.offer(SELF, &record.offer()).await {
                Ok(status) => {
                    // `follow` looks at the job again.
                    self.advance(job, JobState::Preparing).await?;
                    // The inputs of the next shot can follow now.
                    self.poke();
                    return Ok(Some((status, started.elapsed().as_millis() as u64)));
                }
                Err(e) if is_interruption(&e) => return Err(e),
                Err(e) => {
                    // A refusal is an answer: the worker did not take the attempt.
                    self.open_attempts.remove(&self.store.db, &job.id, job.attempt)?;
                    // Its cache was cleaned between the transfer and the offer.
                    if e.code != ErrorCode::InputMissing || round >= MAX_OFFERS {
                        return Err(e);
                    }
                }
            }
        }
        unreachable!("the loop only ends by returning")
    }

    async fn prepare_worker(&self, record: &JobRecord, worker: &Worker) -> Result<()> {
        let job = &record.job;
        let video = Path::new(&record.output_dir).join(&record.manifest.output.filename);
        if crate::publish::is_taken(&video) {
            return Err(crate::publish::occupied(&record.manifest.output.filename).at(Stage::Preflight));
        }
        let digest = job.profile_revision.clone();
        let revision = self.with_store(move |s| s.db.revision(&digest)).await?;
        // The profile and the inputs count as one transfer.
        let before = Arc::new(Mutex::new((0, 0)));
        let report = |base: (u64, u64)| -> Report {
            let (board, id, attempt) = (self.progress.clone(), job.id.clone(), job.attempt);
            let last = before.clone();
            Arc::new(move |sent, total| {
                let sum = (base.0 + sent, base.1 + total);
                *lock(&last) = sum;
                board.update(&id, attempt, |p| (p.bytes_sent, p.bytes_to_send) = sum);
            })
        };
        transfer::sync_profile(self, &**worker, &revision, report((0, 0))).await?;
        let base = *lock(&before);
        let inputs: Vec<_> = record.inputs.values().map(|i| (i.digest.clone(), i.size)).collect();
        transfer::upload(self, &**worker, &inputs, report(base)).await
    }

    /// Follows an accepted attempt to its end.
    async fn follow(
        self: &Arc<Self>,
        record: &JobRecord,
        worker: &Worker,
        mut status: WorkerJobStatus,
        transfer_ms: Option<u64>,
    ) -> Result<()> {
        let job = &record.job;
        let mut wakes = self.wakes();
        let mut updates = None;
        let mut asked_to_cancel = false;
        loop {
            self.progress.update(&job.id, job.attempt, |p| merge(p, &status.progress));
            let ours = match status.state {
                JobState::Returning => {
                    let result = status.result.ok_or_else(|| {
                        let message = "The worker finished without describing its result.";
                        Error::new(ErrorCode::RenderFailed, Stage::Render, message)
                    })?;
                    let (record, worker) = (record.clone(), worker.clone());
                    let source = job.attempt;
                    return self.ship(Shipment { record, worker, source, result, transfer_ms }).await;
                }
                JobState::Failed | JobState::Cancelled => return self.ended(record, worker, status).await,
                JobState::Completed => {
                    let message =
                        "The worker already deleted this result. Retry the shot to render it again.";
                    return Err(Error::new(ErrorCode::DeliveryFailed, Stage::Render, message));
                }
                JobState::Rendering | JobState::Validating => self.advance(job, status.state).await?,
                _ => self.advance(job, JobState::Preparing).await?,
            };
            if !ours {
                // The next turn tells the worker to stop.
                return Ok(());
            }
            status = loop {
                wakes.borrow_and_update();
                if !asked_to_cancel && self.state_of(job).await? == JobState::Cancelling {
                    asked_to_cancel = true;
                    break worker.cancel(SELF, &job.id, job.attempt).await?;
                }
                let begun = !matches!(status.state, JobState::Queued | JobState::Preparing);
                if !begun && !asked_to_cancel && self.is_put_off(job).await? {
                    return self.take_back(job, worker).await;
                }
                let updates = match &mut updates {
                    Some(updates) => updates,
                    none => none.insert(worker.updates(SELF, status.seq).await?),
                };
                tokio::select! {
                    update = updates.next() => match update {
                        Some(update) => {
                            let update = update?;
                            if update.job_id == job.id && update.attempt == job.attempt {
                                break update;
                            }
                        }
                        None => return Err(unavailable("The worker stopped sending updates.")),
                    },
                    _ = wakes.changed() => {}
                }
            };
        }
    }

    /// Records a failure or cancellation that the worker confirmed.
    async fn ended(&self, record: &JobRecord, worker: &Worker, status: WorkerJobStatus) -> Result<()> {
        let job = &record.job;
        match transfer::fetch_log(&**worker, &job.id, job.attempt).await {
            Ok(log) => {
                let (id, attempt) = (job.id.clone(), job.attempt);
                self.with_store(move |s| s.db.replace_log(LogRole::Controller, &id, attempt, &log)).await?;
            }
            Err(e) if is_interruption(&e) => return Err(e),
            // The outcome matters more than its log.
            Err(e) => tracing::warn!(job = %job.id, code = ?e.code, "a log could not be fetched: {e}"),
        }
        if status.state == JobState::Cancelled && self.state_of(job).await? == JobState::Cancelling {
            self.finish_cancelled(job).await?;
        } else if status.state == JobState::Cancelled {
            let message = "The render was cancelled on the worker.";
            let error = Error::new(ErrorCode::Cancelled, Stage::Render, message);
            self.with_store({
                let (id, attempt) = (job.id.clone(), job.attempt);
                move |s| s.db.change_job(&id, attempt, Change::Cancelled(error)).map(drop)
            })
            .await?;
            self.progress.forget(&job.id);
        } else {
            let unknown = || Error::new(ErrorCode::RenderFailed, Stage::Render, "The render failed.");
            self.fail(record, status.error.unwrap_or_else(unknown)).await?;
        }
        self.close_quietly(worker, &job.id, job.attempt).await;
        Ok(())
    }

    async fn close_quietly(&self, worker: &Worker, job: &JobId, attempt: u32) {
        if let Err(e) = self.close_attempt(worker, job, attempt).await {
            tracing::debug!(%job, attempt, code = ?e.code, "an attempt is acknowledged later: {e}");
        }
    }

    /// Completes the job if its files are in place already. Returns whether
    /// nothing is left to deliver.
    async fn is_published(&self, job: &Job) -> Result<bool> {
        let (id, attempt) = (job.id.clone(), job.attempt);
        match self.with_store(move |s| delivery::finish_published(s, &id, attempt)).await {
            Ok(false) => Ok(false),
            Ok(true) => {
                self.progress.forget(&job.id);
                Ok(true)
            }
            // Paused or cancelled meanwhile.
            Err(e) if e.code == ErrorCode::InvalidState => Ok(true),
            Err(e) => Err(e),
        }
    }

    /// Delivers a finished export.
    async fn ship(self: &Arc<Self>, shipment: Shipment) -> Result<()> {
        let (job, source) = (&shipment.record.job, shipment.source);
        if !self.advance(job, JobState::Returning).await? {
            return Ok(());
        }
        let dir = Path::new(&shipment.record.output_dir);
        // Kept to the end, because a fetch may use the same temporary file.
        let mut turn = None;
        let receiving = async {
            turn = Some(self.deliveries.turn(&job.id).await);
            // A fetch may have put the files in place.
            if self.is_published(job).await? {
                return Ok(None);
            }
            shipment.receive(self, dir).await.map(Some)
        };
        let received = tokio::select! {
            biased;
            () = self.cancellation(job) => {
                shipment.worker.cancel(SELF, &job.id, source).await?;
                delivery::discard(&shipment.record, source).await;
                self.finish_cancelled(job).await?;
                self.close_quietly(&shipment.worker, &job.id, source).await;
                return Ok(());
            }
            received = receiving => received,
        };
        let completed = match received {
            Ok(None) => return Ok(()),
            Ok(Some(ready)) => shipment.complete(self, ready).await,
            Err(e) => Err(e),
        };
        if let Err(e) = completed {
            if !is_interruption(&e) {
                delivery::discard(&shipment.record, source).await;
                if delivery::condemns_export(&e) {
                    self.close_quietly(&shipment.worker, &job.id, source).await;
                }
            }
            return Err(e);
        }
        self.progress.forget(&job.id);
        tracing::info!(job = %job.id, attempt = job.attempt, "delivered");
        self.close_quietly(&shipment.worker, &job.id, source).await;
        let tidy = self.clone();
        self.spawn(async move { tidy.enforce_cache_limit().await });
        drop(turn);
        Ok(())
    }
}

/// Whether a failed delivery of this job may still be repeated.
fn may_need_export(job: &Job) -> bool {
    if !job.state.is_terminal() {
        return true;
    }
    let age = job.finished_at.as_ref().and_then(Timestamp::unix_millis);
    let age = age.zip(Timestamp::now().unix_millis()).map_or(0, |(then, now)| now - then);
    job.state == JobState::Failed
        && !job.error.as_ref().is_some_and(delivery::condemns_export)
        && age < KEEP_EXPORT_MS
}

/// The worker counts frames, this side counts bytes.
fn merge(ours: &mut Progress, theirs: &Progress) {
    ours.frames_done = theirs.frames_done.or(ours.frames_done);
    ours.frames_total = theirs.frames_total.or(ours.frames_total);
    ours.render_fps = theirs.render_fps;
    ours.eta_seconds = theirs.eta_seconds;
}

async fn lane(inner: Arc<Inner>, target: WorkerTarget) {
    let mut wakes = inner.wakes();
    let mut strikes = 0;
    let mut rest: Option<Instant> = None;
    let mut work = FuturesUnordered::new();
    let mut busy: Vec<JobId> = Vec::new();
    let mut settle = true;
    loop {
        wakes.borrow_and_update();
        let mut over = Vec::new();
        let mut until = rest.filter(|at| *at > Instant::now());
        let mut problem = None;
        if until.is_none() {
            rest = None;
            let looked = {
                let look = inner.look(&target, &busy, settle || busy.is_empty());
                tokio::pin!(look);
                // The jobs go on meanwhile. A download that nobody reads would
                // fill the connection, and the worker's answers with it.
                loop {
                    tokio::select! {
                        looked = &mut look => break looked,
                        Some(done) = work.next(), if !work.is_empty() => over.push(done),
                    }
                }
            };
            match looked {
                Ok(next) => {
                    settle = false;
                    until = next.until;
                    for record in next.work {
                        busy.push(record.job.id.clone());
                        work.push(pursue(&inner, record));
                    }
                }
                Err(e) => problem = Some(e),
            }
        }
        if problem.is_none() && over.is_empty() {
            tokio::select! {
                biased;
                Some(done) = work.next(), if !work.is_empty() => over.push(done),
                () = wait(&mut wakes, until) => {}
            }
        }
        for (id, worked) in over {
            busy.retain(|b| *b != id);
            settle = true;
            match worked {
                Ok(()) => strikes = 0,
                Err(e) => problem = Some(e),
            }
        }
        if let Some(e) = problem {
            tracing::error!(code = ?e.code, "the queue could not be processed: {e}");
            rest = Some(Instant::now() + delay(inner.options.retry_delay, strikes));
            strikes += 1;
        }
    }
}

async fn wait(wakes: &mut tokio::sync::watch::Receiver<u64>, until: Option<Instant>) {
    let elapsed = async {
        match until {
            Some(at) => sleep_until(at).await,
            None => std::future::pending().await,
        }
    };
    tokio::select! {
        _ = wakes.changed() => {}
        () = elapsed => {}
    }
}

impl Inner {
    /// Settles what is over and picks what comes next. With `settle`, attempts
    /// that ended without the worker hearing about it are closed first.
    async fn look(self: &Arc<Self>, target: &WorkerTarget, busy: &[JobId], settle: bool) -> Result<Next> {
        if let Some(error) = self.rejection(target).await? {
            // Jobs in progress lose their connection and end by themselves.
            if busy.is_empty() {
                self.fail_all(target, &error).await?;
            }
            return Ok(Next::default());
        }
        let worker = self.endpoint(target);
        let Some(_open) = self.begin_work() else {
            // The service is stopping.
            return Ok(Next::default());
        };
        if let Some(worker) = worker.as_ref().filter(|_| settle)
            && let Err(e) = self.settle_attempts(target, worker, busy).await
        {
            tracing::debug!(code = ?e.code, "earlier attempts are settled later: {e}");
        }
        self.next(target, worker.is_some(), busy).await
    }
}

/// Works on one job until this attempt ends or the worker goes away.
async fn pursue(inner: &Arc<Inner>, record: JobRecord) -> (JobId, Result<()>) {
    let id = record.job.id.clone();
    (id, try_pursue(inner, record).await)
}

async fn try_pursue(inner: &Arc<Inner>, mut record: JobRecord) -> Result<()> {
    let target = record.job.worker.clone();
    let mut strikes = 0;
    loop {
        let (Some(worker), Some(_busy)) = (inner.endpoint(&target), inner.begin_work()) else {
            return Ok(());
        };
        let before = inner.bytes_moved(&record.job);
        let Err(error) = inner.work(&record, &worker).await else { return Ok(()) };
        if !inner.is_undecided(&error, &record.job, &worker).await? {
            return inner.fail(&record, error).await;
        }
        if inner.endpoint(&target).is_none() {
            return Ok(());
        }
        let moved = inner.bytes_moved(&record.job) != before;
        strikes = if moved { 1 } else { strikes + 1 };
        // A worker that is busy with its settings says so and may take long.
        // An accepted render may still run, so it is never given up here.
        if strikes >= MAX_STRIKES
            && error.code != ErrorCode::WorkerUnavailable
            && !inner.may_be_running(&record.job).await?
        {
            return inner.fail(&record, error).await;
        }
        tracing::debug!(job = %record.job.id, code = ?error.code, "interrupted: {error}");
        pause_after_interruption(inner, &record.job, delay(inner.options.retry_delay / 10, strikes)).await;
        let now = inner.record_of(&record.job).await?;
        let goes_on = now.job.state.is_active() || now.job.state == JobState::Queued;
        if now.job.attempt != record.job.attempt || !goes_on {
            return Ok(());
        }
        record = now;
    }
}

/// Waits before the same attempt continues. A cancellation or a change of the
/// connection ends the wait.
async fn pause_after_interruption(inner: &Arc<Inner>, job: &Job, time: Duration) {
    let target = job.worker.clone();
    let mut wakes = inner.wakes();
    let changed = async {
        while inner.endpoint(&target).is_some() {
            wakes.borrow_and_update();
            let _ = wakes.changed().await;
        }
    };
    tokio::select! {
        () = tokio::time::sleep(time) => {}
        () = inner.cancellation(job) => {}
        () = changed => {}
    }
}
