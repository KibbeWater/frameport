//! `watch` and `jobs wait`. Both read one event stream and never poll.

use crate::{
    args,
    output::{Reply, describe, json_line, note, text_line},
    session::Session,
    text,
};
use async_trait::async_trait;
use frameport_core::{
    Cursor, Error, ErrorCode, ExitCode, JobId, Result, Stage,
    api::{WatchRequest, WatchSnapshot},
    event::{BatchSummary, Event, EventBody},
    job::JobState,
};
use frameport_ipc::{Client, Connect, Follow, Layout, Retry, Update};
use schemars::JsonSchema;
use serde::Serialize;
use std::{
    collections::BTreeMap,
    io::ErrorKind,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};
use tokio::time::{Instant, timeout_at};

/// Long enough for the service to restart for an update.
const GIVE_UP_AFTER: Duration = Duration::from_secs(120);

/// How all targets ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Completed,
    Failed,
    Cancelled,
    /// A batch with more than one kind of outcome.
    Mixed,
}

impl Outcome {
    pub fn exit_code(self) -> ExitCode {
        match self {
            Self::Completed => ExitCode::Success,
            Self::Failed => ExitCode::RenderFailed,
            Self::Cancelled => ExitCode::Cancelled,
            Self::Mixed => ExitCode::Mixed,
        }
    }

    /// `None` when there is nothing to judge.
    fn of(completed: usize, failed: usize, cancelled: usize) -> Option<Self> {
        match (completed > 0, failed > 0, cancelled > 0) {
            (false, false, false) => None,
            (true, false, false) => Some(Self::Completed),
            (false, true, false) => Some(Self::Failed),
            (false, false, true) => Some(Self::Cancelled),
            _ => Some(Self::Mixed),
        }
    }
}

/// The latest known state of every target. Kept because a resumed watch can
/// end without repeating the events that were already handled.
#[derive(Default)]
struct Tracker {
    jobs: BTreeMap<JobId, JobState>,
    summary: Option<BatchSummary>,
}

impl Tracker {
    fn reset(&mut self, snapshot: WatchSnapshot) {
        self.jobs = snapshot.jobs.into_iter().map(|j| (j.id, j.state)).collect();
        self.summary = None;
    }

    fn apply(&mut self, body: &EventBody) {
        let state = match body {
            EventBody::JobState { state, .. } | EventBody::JobProgress { state, .. } => *state,
            EventBody::JobCompleted { .. } => JobState::Completed,
            EventBody::JobFailed { .. } => JobState::Failed,
            EventBody::JobCancelled { .. } => JobState::Cancelled,
            EventBody::BatchFinished { summary, .. } => {
                self.summary = Some(summary.clone());
                return;
            }
            _ => return,
        };
        if !state.is_terminal() {
            // A member was retried, so the summary is out of date.
            self.summary = None;
        }
        if let Some(id) = body.job_id() {
            self.jobs.insert(id.clone(), state);
        }
    }

    fn outcome(&self) -> Option<Outcome> {
        if let Some(s) = &self.summary {
            return Outcome::of(s.completed.len(), s.failed.len(), s.cancelled.len());
        }
        if !self.jobs.values().all(|s| s.is_terminal()) {
            return None;
        }
        let count = |state| self.jobs.values().filter(|s| **s == state).count();
        Outcome::of(count(JobState::Completed), count(JobState::Failed), count(JobState::Cancelled))
    }
}

/// Uses an open connection first. Later it only reconnects, because starting
/// the service again would undo an explicit quit.
struct Reconnect {
    first: Mutex<Option<Client>>,
    layout: Layout,
}

#[async_trait]
impl Connect for Reconnect {
    async fn connect(&self) -> Result<Client> {
        let first = self.first.lock().unwrap_or_else(PoisonError::into_inner).take();
        match first {
            Some(client) => Ok(client),
            None => Client::connect(&self.layout).await,
        }
    }
}

pub struct Observer {
    follow: Follow,
    tracker: Tracker,
}

impl Observer {
    pub async fn open(session: &Session, request: WatchRequest) -> Result<Self> {
        let first = Mutex::new(Some(session.client().await?));
        let connect = Arc::new(Reconnect { first, layout: session.layout().clone() });
        let retry = Retry { give_up_after: Some(GIVE_UP_AFTER), ..Retry::default() };
        Ok(Self { follow: Follow::new(connect, request).retry(retry), tracker: Tracker::default() })
    }

    /// The next event. `None` once every target is finished. Cancel safe.
    pub async fn next(&mut self) -> Option<Result<Event>> {
        loop {
            match self.follow.next().await? {
                Ok(Update::Snapshot(snapshot)) => self.tracker.reset(snapshot),
                Ok(Update::Event(event)) => {
                    self.tracker.apply(&event.body);
                    return Some(Ok(event));
                }
                Ok(Update::Disconnected(error)) => {
                    note(&format!("warning: {} Reconnecting.", describe(&error)));
                }
                Ok(Update::Reconnected) => note("Reconnected. No events were missed."),
                Err(error) => return Some(Err(error)),
            }
        }
    }

    pub fn outcome(&self) -> Result<Outcome> {
        self.tracker.outcome().ok_or_else(|| {
            let message = "The service ended the stream before every target was finished. Watch again.";
            self.resumable(Error::new(ErrorCode::StreamError, Stage::Stream, message))
        })
    }

    pub fn cursor(&self) -> Option<Cursor> {
        self.follow.cursor()
    }

    fn timed_out(&self) -> Error {
        let message = "The time limit was reached. The render continues. Watch again to resume.";
        self.resumable(Error::new(ErrorCode::Timeout, Stage::Stream, message))
    }

    fn resumable(&self, error: Error) -> Error {
        match self.cursor() {
            Some(cursor) => error.with_details(serde_json::json!({ "cursor": cursor })),
            None => error,
        }
    }

    /// Like `next`, with `TIMEOUT` once the deadline has passed.
    pub async fn next_before(&mut self, deadline: Option<Instant>) -> Option<Result<Event>> {
        let Some(deadline) = deadline else { return self.next().await };
        match timeout_at(deadline, self.next()).await {
            Ok(next) => next,
            Err(_) => Some(Err(self.timed_out())),
        }
    }
}

/// `None` for a limit too far away to represent.
pub fn deadline(seconds: Option<u64>) -> Option<Instant> {
    seconds.and_then(|s| Instant::now().checked_add(Duration::from_secs(s)))
}

fn request(target: args::Target) -> WatchRequest {
    WatchRequest { job_id: target.job, batch_id: target.batch, ..WatchRequest::default() }
}

pub async fn watch(session: &Session, args: args::Watch) -> Result<ExitCode> {
    let deadline = deadline(args.timeout);
    let request = WatchRequest {
        after: args.after,
        terminal_only: args.terminal_only,
        progress: args.progress,
        ..request(args.target)
    };
    let mut observer = open(session, request, deadline).await?;
    while let Some(event) = observer.next_before(deadline).await {
        let event = event?;
        let printed = if args.jsonl { json_line(&event) } else { text_line(&text::event(&event)) };
        match printed {
            Ok(()) => {}
            // The reader left. This only detaches the observer.
            Err(e) if e.kind() == ErrorKind::BrokenPipe => return Ok(ExitCode::Stream),
            Err(e) => {
                let message = format!("The event could not be printed: {}.", e.kind());
                return Err(Error::new(ErrorCode::StreamError, Stage::Stream, message));
            }
        }
    }
    observer.outcome().map(Outcome::exit_code)
}

pub async fn wait(session: &Session, target: args::Target, timeout: Option<u64>) -> Result<Reply> {
    let deadline = deadline(timeout);
    let request = WatchRequest { terminal_only: true, ..request(target) };
    let mut observer = open(session, request, deadline).await?;
    let mut last = None;
    while let Some(event) = observer.next_before(deadline).await {
        last = Some(event?);
    }
    let outcome = observer.outcome()?;
    let event = last.ok_or_else(|| Error::internal("The service did not report how the target ended."))?;
    Ok(Reply::new(&event, text::event(&event))?.exit(outcome.exit_code()))
}

/// The limit also covers starting the service.
async fn open(session: &Session, request: WatchRequest, deadline: Option<Instant>) -> Result<Observer> {
    let opening = Observer::open(session, request);
    let Some(deadline) = deadline else { return opening.await };
    timeout_at(deadline, opening).await.unwrap_or_else(|_| {
        let message = "The time limit was reached before the service answered.";
        Err(Error::new(ErrorCode::Timeout, Stage::Stream, message))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use frameport_core::job::Artifacts;
    use frameport_ipc::testing::job;

    fn finished(id: &str) -> EventBody {
        let artifacts =
            Artifacts { video: "a.mp4".into(), report: "a.json".into(), log: None, files: Vec::new() };
        EventBody::JobCompleted { batch_id: None, job_id: id.into(), attempt: 1, artifacts }
    }

    #[test]
    fn outcome_follows_the_latest_state_of_every_target() {
        let mut tracker = Tracker::default();
        assert_eq!(tracker.outcome(), None);
        let jobs = vec![job("job_a", JobState::Failed), job("job_b", JobState::Rendering)];
        tracker.reset(WatchSnapshot { cursor: Cursor(1), jobs });
        assert_eq!(tracker.outcome(), None);
        tracker.apply(&finished("job_b"));
        assert_eq!(tracker.outcome(), Some(Outcome::Mixed));

        let summary = BatchSummary { total: 2, failed: vec!["job_a".into()], ..BatchSummary::default() };
        tracker.apply(&EventBody::BatchFinished { batch_id: "batch_a".into(), summary });
        assert_eq!(tracker.outcome(), Some(Outcome::Failed));
        let (batch_id, state) = (None, JobState::Queued);
        tracker.apply(&EventBody::JobState { batch_id, job_id: "job_a".into(), attempt: 2, state });
        assert_eq!(tracker.outcome(), None);
        tracker.apply(&finished("job_a"));
        assert_eq!(tracker.outcome(), Some(Outcome::Completed));
    }
}
