//! A scripted service for testing clients. It keeps a journal in memory and
//! follows the same watch rules as the real one.
//!
//! Use [`FakeService`] to connect inside one process. To test a real binary,
//! pass a [`FakeHandler`] to [`crate::Server::run`].

use crate::{Client, Connect, Handler, WatchEvents, server::serve_connection, unavailable};
use async_trait::async_trait;
use frameport_core::{
    API_VERSION, Cursor, Digest, EVENT_VERSION, Error, ErrorCode, JobId, Result, Stage, Timestamp,
    api::{JobFilter, OverallState, Request, Status, WatchRequest, WatchSnapshot},
    event::{Event, EventBody},
    job::{Job, JobState, Progress, WorkerTarget},
    peer::Roles,
};
use serde::Serialize;
use serde_json::Value;
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

/// Answers `status`, `jobs.get`, `jobs.list` and `watch` from its own state.
/// Everything else needs [`FakeHandler::respond`].
pub struct FakeHandler {
    shared: Arc<Shared>,
}

struct Shared {
    state: Mutex<State>,
    /// Counts changes, to wake watches.
    changed: watch::Sender<u64>,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[derive(Default)]
struct State {
    jobs: Vec<Job>,
    /// Includes progress, which shares the cursor of the event before it.
    events: Vec<Event>,
    last: u64,
    expired: Option<Cursor>,
    /// Watches opened before the newest break fail.
    breaks: u64,
    replies: HashMap<String, Replies>,
    requests: Vec<Request>,
}

#[derive(Default)]
struct Replies {
    once: VecDeque<Result<Value>>,
    always: Option<Result<Value>>,
}

impl Default for FakeHandler {
    fn default() -> Self {
        Self { shared: Arc::new(Shared { state: Mutex::default(), changed: watch::Sender::new(0) }) }
    }
}

impl FakeHandler {
    pub fn new() -> Arc<Self> {
        Arc::default()
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.shared.state()
    }

    /// Adds a job, or replaces the one with the same ID, without an event.
    pub fn put_job(&self, job: Job) {
        let mut state = self.state();
        match state.jobs.iter_mut().find(|j| j.id == job.id) {
            Some(existing) => *existing = job,
            None => state.jobs.push(job),
        }
    }

    /// Journals an event, applies it to its job and sends it to watches.
    pub fn push(&self, body: EventBody) -> Event {
        let event = {
            let mut state = self.state();
            if !matches!(body, EventBody::JobProgress { .. }) {
                state.last += 1;
            }
            let event = Event {
                schema_version: EVENT_VERSION,
                cursor: Cursor(state.last),
                at: Timestamp::now(),
                body,
            };
            if let Some(job) = state.jobs.iter_mut().find(|j| Some(&j.id) == event.body.job_id()) {
                apply(job, &event);
            }
            state.events.push(event.clone());
            event
        };
        self.shared.changed.send_modify(|n| *n += 1);
        event
    }

    /// Answers every call to `method`, for example `submit`.
    pub fn respond(&self, method: &str, reply: Result<impl Serialize>) {
        self.state().replies.entry(method.to_owned()).or_default().always = Some(to_value(reply));
    }

    /// Answers one call. These run in order, before [`Self::respond`].
    pub fn respond_once(&self, method: &str, reply: Result<impl Serialize>) {
        self.state().replies.entry(method.to_owned()).or_default().once.push_back(to_value(reply));
    }

    /// Ends every open watch with `STREAM_ERROR`.
    pub fn break_watches(&self) {
        self.state().breaks += 1;
        self.shared.changed.send_modify(|n| *n += 1);
    }

    /// Makes watches that resume from an event before `cursor` fail with
    /// `CURSOR_EXPIRED`.
    pub fn expire_before(&self, cursor: Cursor) {
        self.state().expired = Some(cursor);
    }

    /// Everything received so far, including watches. Use it to assert that a
    /// client does not poll or submit twice.
    pub fn requests(&self) -> Vec<Request> {
        self.state().requests.clone()
    }
}

fn to_value(reply: Result<impl Serialize>) -> Result<Value> {
    reply.map(|v| serde_json::to_value(v).expect("scripted reply serializes"))
}

fn apply(job: &mut Job, event: &Event) {
    match &event.body {
        EventBody::JobState { state, attempt, .. } => {
            job.state = *state;
            job.attempt = *attempt;
        }
        EventBody::JobProgress { progress, .. } => job.progress = progress.clone(),
        EventBody::JobCompleted { artifacts, .. } => {
            job.state = JobState::Completed;
            job.artifacts = Some(artifacts.clone());
        }
        EventBody::JobFailed { error, .. } => {
            job.state = JobState::Failed;
            job.error = Some(error.clone());
        }
        EventBody::JobCancelled { error, .. } => {
            job.state = JobState::Cancelled;
            job.error = Some(error.clone());
        }
        _ => {}
    }
    if job.state.is_terminal() {
        job.finished_at = Some(event.at.clone());
    }
    job.updated_at = event.at.clone();
    job.cursor = event.cursor;
}

/// A job with synthetic digests. Change its public fields as needed.
pub fn job(id: &str, state: JobState) -> Job {
    let at = Timestamp::from_unix_millis(1_767_225_600_000);
    Job {
        id: id.into(),
        external_id: format!("shot-{id}"),
        project: "test".into(),
        batch_id: None,
        batch_index: 0,
        state,
        attempt: 1,
        input_digest: Digest::of(id.as_bytes()),
        profile_revision: Digest::of(b"profile"),
        worker: WorkerTarget::Local,
        pool: false,
        worker_connected: true,
        created_at: at.clone(),
        updated_at: at,
        started_at: None,
        finished_at: None,
        progress: Progress::default(),
        error: None,
        artifacts: None,
        cursor: Cursor(0),
    }
}

impl State {
    fn job(&self, id: &JobId) -> Result<&Job> {
        self.jobs.iter().find(|j| j.id == *id).ok_or_else(|| Error::not_found(format!("Job {id}")))
    }

    fn list(&self, filter: &JobFilter) -> Vec<Job> {
        let mut jobs: Vec<Job> = self
            .jobs
            .iter()
            .filter(|j| filter.batch_id.is_none() || j.batch_id == filter.batch_id)
            .filter(|j| filter.external_id.as_ref().is_none_or(|id| j.external_id == *id))
            .filter(|j| filter.project.as_ref().is_none_or(|p| j.project == *p))
            .filter(|j| filter.states.is_empty() || filter.states.contains(&j.state))
            .cloned()
            .collect();
        if let Some(limit) = filter.limit {
            jobs.drain(..jobs.len().saturating_sub(limit as usize));
        }
        jobs
    }

    fn status(&self) -> Status {
        let active: Vec<JobId> =
            self.jobs.iter().filter(|j| j.state.is_active()).map(|j| j.id.clone()).collect();
        Status {
            app_version: env!("CARGO_PKG_VERSION").into(),
            api_version: API_VERSION,
            state: if active.is_empty() { OverallState::Ready } else { OverallState::Active },
            roles: Roles { controller: true, worker: true },
            queue_paused: false,
            queued: self.jobs.iter().filter(|j| !j.state.is_active() && !j.state.is_terminal()).count()
                as u32,
            active,
            hosted: 0,
            pending_approvals: 0,
            cursor: Cursor(self.last),
            problems: Vec::new(),
            hardware: None,
        }
    }

    fn targets(&self, request: &WatchRequest) -> Result<Vec<Job>> {
        if let Some(id) = &request.job_id {
            return Ok(vec![self.job(id)?.clone()]);
        }
        let jobs = self.list(&JobFilter { batch_id: request.batch_id.clone(), ..JobFilter::default() });
        match &request.batch_id {
            Some(id) if jobs.is_empty() => Err(Error::not_found(format!("Batch {id}"))),
            _ => Ok(jobs),
        }
    }

    /// Whether nothing more can follow. A batch ends with its summary.
    fn is_finished(&self, request: &WatchRequest) -> bool {
        let done = || self.targets(request).is_ok_and(|jobs| jobs.iter().all(|j| j.state.is_terminal()));
        if request.job_id.is_some() {
            return done();
        }
        let Some(batch) = &request.batch_id else { return false };
        let newest = self.events.iter().rev().find(|e| e.body.batch_id() == Some(batch));
        done() && newest.is_none_or(|e| matches!(e.body, EventBody::BatchFinished { .. }))
    }
}

fn wanted(request: &WatchRequest, body: &EventBody) -> bool {
    let target = match (&request.job_id, &request.batch_id) {
        (Some(id), _) => body.job_id() == Some(id),
        (None, Some(id)) => body.batch_id() == Some(id),
        (None, None) => true,
    };
    let progress = matches!(body, EventBody::JobProgress { .. });
    target && (!request.terminal_only || body.is_terminal()) && (request.progress || !progress)
}

#[async_trait]
impl Handler for FakeHandler {
    async fn call(&self, request: Request) -> Result<Value> {
        let mut state = self.state();
        state.requests.push(request.clone());
        let method = serde_json::to_value(&request)
            .ok()
            .and_then(|v| v["method"].as_str().map(str::to_owned))
            .unwrap_or_default();
        if let Some(replies) = state.replies.get_mut(&method)
            && let Some(reply) = replies.once.pop_front().or_else(|| replies.always.clone())
        {
            return reply;
        }
        match request {
            Request::Status => to_value(Ok(state.status())),
            Request::JobsGet { job_id } => to_value(state.job(&job_id).cloned()),
            Request::JobsList(filter) => to_value(Ok(state.list(&filter))),
            _ => Err(Error::internal(format!("The test did not script `{method}`."))),
        }
    }

    async fn watch(&self, request: WatchRequest) -> Result<(WatchSnapshot, WatchEvents)> {
        let mut state = self.state();
        state.requests.push(Request::Watch(request.clone()));
        let jobs = state.targets(&request)?;
        if let (Some(after), Some(expired)) = (request.after, state.expired)
            && after < expired
        {
            return Err(Error::new(
                ErrorCode::CursorExpired,
                Stage::Stream,
                "This cursor is too old. Start again from a fresh snapshot.",
            ));
        }
        let targeted = request.job_id.is_some() || request.batch_id.is_some();
        let mut queue: VecDeque<Event> = match request.after {
            Some(after) => state.events.iter().filter(|e| e.cursor > after).cloned().collect(),
            None if targeted => state
                .events
                .iter()
                .filter(|e| match &e.body {
                    // An older summary is out of date once a member was retried.
                    EventBody::BatchFinished { .. } => jobs.iter().all(|j| j.cursor < e.cursor),
                    body => {
                        body.is_terminal()
                            && jobs.iter().any(|j| Some(&j.id) == body.job_id() && j.cursor == e.cursor)
                    }
                })
                .cloned()
                .collect(),
            None => VecDeque::new(),
        };
        queue.retain(|e| wanted(&request, &e.body));
        let snapshot = WatchSnapshot { cursor: Cursor(state.last), jobs };
        let live = Live {
            shared: self.shared.clone(),
            request,
            queue,
            position: state.events.len(),
            breaks: state.breaks,
            changed: self.shared.changed.subscribe(),
            ended: false,
        };
        let events = futures::stream::unfold(live, |mut live| async move {
            let event = live.next().await?;
            Some((event, live))
        });
        Ok((snapshot, Box::pin(events)))
    }
}

/// One open watch.
struct Live {
    shared: Arc<Shared>,
    request: WatchRequest,
    /// Selected before the watch opened and not sent yet.
    queue: VecDeque<Event>,
    /// Index of the next live event.
    position: usize,
    breaks: u64,
    changed: watch::Receiver<u64>,
    ended: bool,
}

impl Live {
    async fn next(&mut self) -> Option<Result<Event>> {
        while !self.ended {
            {
                let state = self.shared.state();
                if state.breaks != self.breaks {
                    self.ended = true;
                    return Some(Err(Error::new(
                        ErrorCode::StreamError,
                        Stage::Stream,
                        "The test broke this watch.",
                    )));
                }
                while let Some(event) = state.events.get(self.position) {
                    self.position += 1;
                    if wanted(&self.request, &event.body) {
                        self.queue.push_back(event.clone());
                    }
                }
                let event = self.queue.pop_front();
                self.ended = self.queue.is_empty() && state.is_finished(&self.request);
                if event.is_some() {
                    return event.map(Ok);
                }
            }
            if !self.ended && self.changed.changed().await.is_err() {
                return None;
            }
        }
        None
    }
}

/// Connects clients to a handler through memory instead of a socket.
pub struct FakeService {
    handler: Arc<dyn Handler>,
    running: Mutex<Option<CancellationToken>>,
}

impl FakeService {
    pub fn new(handler: Arc<dyn Handler>) -> Arc<Self> {
        Arc::new(Self { handler, running: Mutex::new(Some(CancellationToken::new())) })
    }

    /// Closes every connection and refuses new ones until [`Self::start`].
    pub fn stop(&self) {
        if let Some(running) = self.running().take() {
            running.cancel();
        }
    }

    pub fn start(&self) {
        self.running().get_or_insert_default();
    }

    fn running(&self) -> MutexGuard<'_, Option<CancellationToken>> {
        self.running.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[async_trait]
impl Connect for FakeService {
    async fn connect(&self) -> Result<Client> {
        let Some(running) = self.running().clone() else {
            return Err(unavailable("The test stopped the service."));
        };
        let (client, server) = tokio::io::duplex(64 * 1024);
        tokio::spawn(serve_connection(server, self.handler.clone(), running));
        Ok(Client::from_stream(client))
    }
}
