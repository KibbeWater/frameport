use crate::{Connect, WatchStream};
use frameport_core::{
    Cursor, Error, ErrorCode, JobId, Result, Stage,
    api::{WatchRequest, WatchSnapshot},
    event::{Event, EventBody},
};
use futures::Stream;
use std::{collections::HashSet, sync::Arc, time::Duration};
use tokio::time::{Instant, sleep_until};

/// Waits between reconnection attempts, doubling from `first` to `longest`.
#[derive(Clone, Copy, Debug)]
pub struct Retry {
    pub first: Duration,
    pub longest: Duration,
    /// Fail after the service has been out of reach for this long. `None`
    /// keeps trying.
    pub give_up_after: Option<Duration>,
}

impl Default for Retry {
    fn default() -> Self {
        Self { first: Duration::from_millis(250), longest: Duration::from_secs(10), give_up_after: None }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Update {
    /// Replaces everything known so far. Always the first update after a
    /// successful connection, and sent again if the connection is lost before
    /// there is an event to resume from.
    Snapshot(WatchSnapshot),
    Event(Event),
    /// Sent once per outage. Reconnection is already under way.
    Disconnected(Error),
    /// Resumed after the last event. Nothing was missed.
    Reconnected,
}

/// A watch that reconnects from its last event and drops repeated ones.
///
/// It ends when every target is finished. Errors other than a lost connection
/// are final, including `CURSOR_EXPIRED`: start again without `after` to
/// rebuild from a fresh snapshot.
pub struct Follow {
    connect: Arc<dyn Connect>,
    request: WatchRequest,
    retry: Retry,
    stream: Option<WatchStream>,
    /// The first snapshot has been delivered.
    started: bool,
    /// Until an event newer than the snapshot arrives, the service may still be
    /// listing targets that had already finished, whose cursors are older.
    snapshot_cursor: Cursor,
    listed: HashSet<Cursor>,
    /// Targets of the snapshot that had finished and are not listed yet.
    unlisted: HashSet<JobId>,
    /// Some target was still running at the snapshot.
    unfinished: bool,
    opened_at: Instant,
    outage: Option<Outage>,
    finished: bool,
}

struct Outage {
    since: Instant,
    next_attempt: Instant,
    delay: Duration,
    announced: bool,
}

impl Follow {
    /// Resumes after `request.after` when it is set.
    pub fn new(connect: Arc<dyn Connect>, request: WatchRequest) -> Self {
        Self {
            connect,
            request,
            retry: Retry::default(),
            stream: None,
            started: false,
            snapshot_cursor: Cursor(0),
            listed: HashSet::new(),
            unlisted: HashSet::new(),
            unfinished: false,
            opened_at: Instant::now(),
            outage: None,
            finished: false,
        }
    }

    pub fn retry(mut self, retry: Retry) -> Self {
        self.retry = retry;
        self
    }

    /// Where a later watch can resume without missing or repeating anything.
    /// `None` until everything that had already finished has been listed.
    pub fn cursor(&self) -> Option<Cursor> {
        let all_listed = self.unfinished && self.unlisted.is_empty();
        self.request.after.or(all_listed.then_some(self.snapshot_cursor))
    }

    /// `None` when the watch is complete. Cancel safe.
    pub async fn next(&mut self) -> Option<Result<Update>> {
        while !self.finished {
            let failed = if let Some(stream) = &mut self.stream {
                match stream.next().await {
                    Some(Ok(event)) => {
                        if self.is_new(&event) {
                            self.outage = None;
                            return Some(Ok(Update::Event(event)));
                        }
                        continue;
                    }
                    Some(Err(error)) => error,
                    None => {
                        self.finished = true;
                        self.stream = None;
                        return None;
                    }
                }
            } else {
                if let Some(outage) = &self.outage {
                    sleep_until(outage.next_attempt).await;
                }
                match self.open().await {
                    Ok(update) => return Some(Ok(update)),
                    Err(error) => error,
                }
            };
            if let Some(update) = self.interrupted(failed) {
                return Some(update);
            }
        }
        None
    }

    pub fn into_stream(self) -> impl Stream<Item = Result<Update>> + Send {
        futures::stream::unfold(self, |mut follow| async move {
            let update = follow.next().await?;
            Some((update, follow))
        })
    }

    async fn open(&mut self) -> Result<Update> {
        let client = self.connect.connect().await?;
        let (snapshot, stream) = client.watch(self.request.clone()).await?;
        self.stream = Some(stream);
        self.opened_at = Instant::now();
        if let Some(outage) = &mut self.outage {
            outage.announced = false;
        }
        if self.started && self.request.after.is_some() {
            return Ok(Update::Reconnected);
        }
        self.started = true;
        self.snapshot_cursor = snapshot.cursor;
        let (finished, open): (Vec<_>, Vec<_>) = snapshot.jobs.iter().partition(|j| j.state.is_terminal());
        self.unlisted = finished.into_iter().map(|j| j.id.clone()).collect();
        self.unfinished = !open.is_empty();
        Ok(Update::Snapshot(snapshot))
    }

    /// Records the position. False for an event that was already delivered.
    fn is_new(&mut self, event: &Event) -> bool {
        // Progress carries the cursor of an event that may not be here yet.
        if matches!(event.body, EventBody::JobProgress { .. }) {
            return true;
        }
        if let Some(job) = event.body.job_id() {
            self.unlisted.remove(job);
        }
        match self.request.after {
            Some(last) if event.cursor <= last => false,
            None if event.cursor <= self.snapshot_cursor => self.listed.insert(event.cursor),
            _ => {
                self.request.after = Some(event.cursor);
                self.listed.clear();
                true
            }
        }
    }

    /// Schedules another attempt, or ends the watch.
    fn interrupted(&mut self, error: Error) -> Option<Result<Update>> {
        let now = Instant::now();
        let was_open = self.stream.take().is_some();
        let lost = matches!(error.code, ErrorCode::StreamError | ErrorCode::ServiceUnavailable);
        if !lost || !error.retryable {
            self.finished = true;
            return Some(Err(error));
        }
        // A connection that opens and fails at once is still the same outage.
        if was_open && now - self.opened_at >= self.retry.longest {
            self.outage = None;
        }
        let first = self.retry.first;
        let outage = self.outage.get_or_insert(Outage {
            since: now,
            next_attempt: now,
            delay: first,
            announced: false,
        });
        outage.next_attempt = now + outage.delay;
        outage.delay = (outage.delay * 2).min(self.retry.longest);
        if self.retry.give_up_after.is_some_and(|limit| outage.next_attempt - outage.since > limit) {
            self.finished = true;
            return Some(Err(self.gave_up(error)));
        }
        if std::mem::replace(&mut outage.announced, true) {
            return None;
        }
        Some(Ok(Update::Disconnected(error)))
    }

    fn gave_up(&self, error: Error) -> Error {
        if !self.started {
            return error;
        }
        let lost = Error::new(
            ErrorCode::StreamError,
            Stage::Stream,
            "The Frameport service did not come back. The renders are not affected. Resume the watch later.",
        );
        match self.cursor() {
            Some(cursor) => lost.with_details(serde_json::json!({ "cursor": cursor })),
            None => lost,
        }
    }
}
