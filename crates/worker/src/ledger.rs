//! Accepted attempts: the FIFO queue, the running one and their journal.
//!
//! Every state change goes through here under one lock. A cancellation and a
//! result that arrive together therefore have exactly one outcome.

use crate::{cancelled_error, lock};
use frameport_core::{
    Error, ErrorCode, JobId, Result, Stage,
    job::{JobOffer, JobState, Progress},
    peer::{Caller, WorkerJobStatus, WorkerResult},
};
use frameport_store::{Db, WorkerUpdate};
use std::{
    collections::VecDeque,
    sync::Mutex,
    time::{Duration, Instant},
};
use tokio::sync::watch;

pub type Key = (JobId, u32);

pub struct Accepted {
    pub caller: Caller,
    pub offer: JobOffer,
    pub at: Instant,
}

impl Accepted {
    pub fn key(&self) -> Key {
        (self.offer.job_id.clone(), self.offer.attempt)
    }
}

#[derive(Default)]
struct State {
    queue: VecDeque<Accepted>,
    running: Option<(Key, watch::Sender<bool>)>,
    /// From `begin` to `done`, which is after the files were cleaned up.
    busy: bool,
    /// Why new work is refused.
    refusing: Option<String>,
}

/// The running attempt with progress that is not in the journal.
struct Live {
    caller: Caller,
    status: WorkerJobStatus,
    told: Option<Instant>,
}

pub struct Ledger {
    db: Db,
    /// Held across database writes, so only blocking code takes it.
    state: Mutex<State>,
    /// Held briefly. Taken after `state`.
    live: Mutex<Option<Live>>,
    outstanding: watch::Sender<usize>,
    progress: watch::Sender<u64>,
    progress_interval: Duration,
}

impl Ledger {
    pub fn new(db: Db, progress_interval: Duration) -> Self {
        Self {
            db,
            state: Mutex::default(),
            live: Mutex::default(),
            outstanding: watch::Sender::new(0),
            progress: watch::Sender::new(0),
            progress_interval,
        }
    }

    /// Attempts that are queued or running.
    pub fn outstanding(&self) -> watch::Receiver<usize> {
        self.outstanding.subscribe()
    }

    /// Changes when live progress should be read again.
    pub fn progress_ticks(&self) -> watch::Receiver<u64> {
        self.progress.subscribe()
    }

    pub fn refuse(&self, reason: Option<String>) {
        lock(&self.state).refusing = reason;
    }

    pub fn refusing(&self) -> Option<String> {
        lock(&self.state).refusing.clone()
    }

    /// Journals the offer and queues it. A known attempt is returned as it is.
    pub fn accept(&self, caller: &Caller, offer: &JobOffer, max_open: usize) -> Result<WorkerJobStatus> {
        let mut state = lock(&self.state);
        if self.db.worker_job(&offer.job_id, offer.attempt)?.is_none() {
            if let Some(reason) = &state.refusing {
                return Err(Error::new(ErrorCode::WorkerUnavailable, Stage::Preflight, reason.clone()));
            }
            let open = self.db.unacknowledged_worker_jobs()?.iter().filter(|w| w.caller == *caller).count();
            if open >= max_open {
                return Err(Error::new(
                    ErrorCode::LimitExceeded,
                    Stage::Preflight,
                    "This device has too many unfinished jobs on the worker. Fetch or cancel some first.",
                )
                .versions(max_open.to_string(), open.to_string()));
            }
        }
        let (status, new) = self.db.accept_offer(caller, offer)?;
        if new {
            let job = Accepted { caller: caller.clone(), offer: offer.clone(), at: Instant::now() };
            state.queue.push_back(job);
            self.count(&state);
        }
        Ok(self.with_progress(status))
    }

    /// Takes the oldest queued attempt. The receiver turns true on cancellation.
    pub fn begin(&self) -> Result<Option<(Accepted, watch::Receiver<bool>)>> {
        let mut state = lock(&self.state);
        // Only one attempt runs at a time, so the previous one is over even if it panicked.
        (state.running, state.busy) = (None, false);
        let Some(job) = state.queue.front() else {
            self.count(&state);
            return Ok(None);
        };
        let (id, attempt) = job.key();
        let status = self.db.worker_status(&job.caller, &id, attempt)?;
        let job = state.queue.pop_front().expect("the front was just read");
        let Some(status) = status else {
            self.count(&state);
            return Ok(None);
        };
        *lock(&self.live) = Some(Live { caller: job.caller.clone(), status, told: None });
        let (stop, stopped) = watch::channel(false);
        state.running = Some((job.key(), stop));
        state.busy = true;
        Ok(Some((job, stopped)))
    }

    /// Journals the next stage of the running attempt. Fails with `CANCELLED`
    /// once a cancellation was journaled.
    pub fn advance(&self, next: JobState) -> Result<()> {
        let state = lock(&self.state);
        let Some(((id, attempt), stop)) = &state.running else { return Ok(()) };
        if *stop.borrow() {
            return Err(cancelled_error());
        }
        let status = self.write(id, *attempt, next, None, None)?;
        self.set_live(status);
        Ok(())
    }

    /// Keeps the numbers in memory and wakes watchers at a limited rate.
    pub fn report(&self, progress: Progress) {
        let mut live = lock(&self.live);
        let Some(live) = live.as_mut() else { return };
        live.status.progress = progress;
        if live.told.is_none_or(|at| at.elapsed() >= self.progress_interval) {
            live.told = Some(Instant::now());
            self.progress.send_modify(|n| *n += 1);
        }
    }

    /// Ends the running attempt. A cancellation wins over any outcome, so a
    /// result that comes too late is never offered.
    pub fn finish(&self, outcome: Result<WorkerResult>) -> Result<WorkerJobStatus> {
        let mut state = lock(&self.state);
        let Some(((id, attempt), stop)) = &state.running else {
            return Err(Error::internal("No attempt is running."));
        };
        let (next, error, result) = match outcome {
            _ if *stop.borrow() => (JobState::Cancelled, Some(cancelled_error()), None),
            Ok(result) => (JobState::Returning, None, Some(result)),
            Err(e) => (JobState::Failed, Some(e), None),
        };
        let mut tries = 0;
        let written = loop {
            match self.write(id, *attempt, next, error.clone(), result.clone()) {
                // The controller would otherwise wait for this attempt until a restart.
                Err(_) if tries < 3 => {
                    tries += 1;
                    std::thread::sleep(Duration::from_millis(300));
                }
                other => break other,
            }
        };
        state.running = None;
        *lock(&self.live) = None;
        written
    }

    /// The attempt taken by `begin` needs nothing any more.
    pub fn done(&self) {
        let mut state = lock(&self.state);
        state.busy = false;
        self.count(&state);
    }

    /// Requests cancellation, or cancels at once if nothing is running for it.
    /// Finished attempts stay as they are.
    pub fn cancel(&self, id: &JobId, attempt: u32) -> Result<WorkerJobStatus> {
        let mut state = lock(&self.state);
        let known = self
            .db
            .worker_job(id, attempt)?
            .ok_or_else(|| Error::not_found(format!("Attempt {attempt} of job {id}")))?
            .status;
        if known.state.is_terminal() || known.state == JobState::Cancelling {
            return Ok(known);
        }
        let is_this = |key: &Key| key.0 == *id && key.1 == attempt;
        if let Some((_, stop)) = state.running.as_ref().filter(|(key, _)| is_this(key)) {
            let status = self.write(id, attempt, JobState::Cancelling, None, None)?;
            self.set_live(status.clone());
            stop.send_replace(true);
            return Ok(status);
        }
        let status = self.write(id, attempt, JobState::Cancelled, Some(cancelled_error()), None)?;
        state.queue.retain(|job| !is_this(&job.key()));
        self.count(&state);
        Ok(status)
    }

    /// Fails everything that has not started.
    pub fn abandon_queue(&self, error: &Error) -> Result<()> {
        let mut state = lock(&self.state);
        while let Some(job) = state.queue.front() {
            let (id, attempt) = job.key();
            self.write(&id, attempt, JobState::Failed, Some(error.clone()), None)?;
            state.queue.pop_front();
            self.count(&state);
        }
        Ok(())
    }

    /// Adds live progress to a journaled status.
    pub fn with_progress(&self, status: WorkerJobStatus) -> WorkerJobStatus {
        let live = lock(&self.live);
        // Sequence numbers are unique, so this is the same attempt and stage.
        live.as_ref().filter(|l| l.status.seq == status.seq).map_or(status, |l| l.status.clone())
    }

    pub fn running(&self, caller: &Caller) -> Option<WorkerJobStatus> {
        lock(&self.live).as_ref().filter(|l| l.caller == *caller).map(|l| l.status.clone())
    }

    fn write(
        &self,
        id: &JobId,
        attempt: u32,
        state: JobState,
        error: Option<Error>,
        result: Option<WorkerResult>,
    ) -> Result<WorkerJobStatus> {
        let live = lock(&self.live);
        let same = live.as_ref().filter(|l| l.status.job_id == *id && l.status.attempt == attempt);
        let progress = same.map(|l| l.status.progress.clone()).unwrap_or_default();
        drop(live);
        self.db.update_worker_job(id, attempt, WorkerUpdate { state, progress, error, result })
    }

    fn set_live(&self, status: WorkerJobStatus) {
        if let Some(live) = lock(&self.live).as_mut() {
            live.status = status;
        }
    }

    fn count(&self, state: &State) {
        self.outstanding.send_replace(state.queue.len() + usize::from(state.busy));
    }
}
