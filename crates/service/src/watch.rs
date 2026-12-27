//! Watch streams: a snapshot, then the journal from there on.
//!
//! A stream only remembers its position in the journal and reads the next
//! events when the client is ready for them. A slow client therefore falls
//! back to the journal by itself, and nothing is dropped or repeated.

use crate::{attempts::Automatic, blocking, service::Inner};
use frameport_core::{
    BatchId, Cursor, EVENT_VERSION, JobId, Result, Timestamp,
    api::{WatchRequest, WatchSnapshot},
    event::{Event, EventBody},
    job::{Job, JobState, Progress},
};
use frameport_ipc::WatchEvents;
use frameport_store::{Db, EventFilter};
use futures::StreamExt;
use std::{
    collections::{HashMap, VecDeque},
    sync::Arc,
    time::Duration,
};
use tokio::{
    sync::watch,
    time::{Instant, sleep_until},
};

const PAGE: u32 = 256;
/// Shortest time between two progress reports on one stream.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(500);

struct Follower {
    inner: Arc<Inner>,
    request: WatchRequest,
    filter: EventFilter,
    journal: Journal,
    queue: VecDeque<Event>,
    commits: watch::Receiver<Cursor>,
    counters: watch::Receiver<u64>,
    /// Last progress sent, by job.
    told: HashMap<JobId, (u32, Progress)>,
    next_progress: Instant,
    ended: bool,
}

/// Position in the journal.
#[derive(Clone)]
struct Journal {
    cursor: Cursor,
    /// Position of a dropped failure. The batch summary right after it is
    /// just as preliminary.
    replaced: Option<Cursor>,
}

impl Journal {
    /// Events after the current position, and whether more are waiting.
    /// A failure that was repeated automatically is not an outcome yet, so it
    /// is left out together with the batch summary that came with it.
    fn read(&mut self, db: &Db, filter: &EventFilter) -> Result<(Vec<Event>, bool)> {
        let page = db.events_after(self.cursor, filter, PAGE)?;
        let mut events = Vec::with_capacity(page.events.len());
        for event in page.events {
            if self.is_outcome(db, &event)? {
                events.push(event);
            } else {
                self.replaced = Some(event.cursor);
            }
        }
        self.cursor = page.cursor;
        Ok((events, page.more))
    }

    fn is_outcome(&self, db: &Db, event: &Event) -> Result<bool> {
        match &event.body {
            EventBody::JobFailed { job_id, attempt, .. } => {
                Ok(!Automatic::of(db, job_id)?.replaces(*attempt))
            }
            EventBody::BatchFinished { .. } => Ok(self.replaced != Some(Cursor(event.cursor.0 - 1))),
            _ => Ok(true),
        }
    }
}

fn is_over(db: &Db, job: &Job) -> Result<bool> {
    if job.state == JobState::Failed {
        return Ok(!Automatic::of(db, &job.id)?.replaces(job.attempt));
    }
    Ok(job.state.is_terminal())
}

/// Whether nothing more can follow. The answer may be outdated only in favour
/// of events that are already in the journal.
fn is_finished(db: &Db, filter: &EventFilter) -> Result<bool> {
    if let Some(id) = &filter.job_id {
        return is_over(db, &db.job(id)?);
    }
    let Some(batch) = &filter.batch_id else { return Ok(false) };
    is_batch_finished(db, batch)
}

fn is_batch_finished(db: &Db, batch: &BatchId) -> Result<bool> {
    let summary = db.batch_summary(batch)?;
    if summary.completed.len() + summary.failed.len() + summary.cancelled.len() < summary.total as usize {
        return Ok(false);
    }
    for id in &summary.failed {
        if !is_over(db, &db.job(id)?)? {
            return Ok(false);
        }
    }
    Ok(true)
}

impl Inner {
    pub async fn watch(self: &Arc<Self>, request: WatchRequest) -> Result<(WatchSnapshot, WatchEvents)> {
        let filter = EventFilter {
            job_id: request.job_id.clone(),
            batch_id: request.batch_id.clone(),
            terminal_only: request.terminal_only,
        };
        // Subscribed before the snapshot, so no commit after it goes unnoticed.
        let mut commits = self.store.db.cursor_updates();
        commits.borrow_and_update();
        let (after, target) = (request.after, filter.clone());
        let (snapshot, journal, queue) = self
            .with_store(move |store| {
                let db = &store.db;
                let snapshot = db.snapshot(&target)?;
                let mut journal = Journal { cursor: after.unwrap_or(snapshot.cursor), replaced: None };
                let queue = if after.is_some() {
                    // Read now, so that an expired cursor refuses the watch.
                    journal.read(db, &target)?.0
                } else {
                    let unfinished = snapshot.finished.iter().any(|e| {
                        matches!(&e.body, EventBody::JobFailed { job_id, attempt, .. }
                            if Automatic::of(db, job_id).is_ok_and(|a| a.replaces(*attempt)))
                    });
                    let finished = snapshot.finished.iter().filter(|e| match &e.body {
                        EventBody::BatchFinished { .. } => !unfinished,
                        EventBody::JobFailed { .. } => journal.is_outcome(db, e).unwrap_or(true),
                        _ => true,
                    });
                    finished.cloned().collect()
                };
                Ok((snapshot, journal, queue))
            })
            .await?;
        let jobs = snapshot.jobs.into_iter().map(|j| self.progress.overlay(j)).collect();
        let follower = Follower {
            inner: self.clone(),
            request,
            filter,
            journal,
            queue: queue.into(),
            commits,
            counters: self.progress.updates(),
            told: HashMap::new(),
            next_progress: Instant::now(),
            ended: false,
        };
        let events = futures::stream::unfold(follower, Follower::next).boxed();
        Ok((WatchSnapshot { cursor: snapshot.cursor, jobs }, events))
    }
}

impl Follower {
    async fn next(mut self) -> Option<(Result<Event>, Self)> {
        loop {
            if let Some(event) = self.queue.pop_front() {
                return Some((Ok(event), self));
            }
            if self.ended {
                return None;
            }
            self.commits.borrow_and_update();
            let (db, filter, mut journal) =
                (self.inner.store.db.clone(), self.filter.clone(), self.journal.clone());
            let read = blocking(move || {
                // Asked before reading: whatever led to this answer is in the page then.
                let finished = is_finished(&db, &filter)?;
                let (events, more) = journal.read(&db, &filter)?;
                Ok((finished, events, more, journal))
            });
            match read.await {
                Ok((finished, events, more, journal)) => {
                    self.journal = journal;
                    self.ended = finished && !more;
                    if self.ended || more || !events.is_empty() {
                        self.queue.extend(events);
                        continue;
                    }
                }
                Err(e) => {
                    self.ended = true;
                    return Some((Err(e), self));
                }
            }
            self.wait().await;
        }
    }

    /// Returns when the journal moved or progress is due.
    async fn wait(&mut self) {
        let progress = async {
            if !self.request.progress || self.request.terminal_only {
                std::future::pending::<()>().await;
            }
            // Slower clients simply skip values.
            sleep_until(self.next_progress).await;
            let _ = self.counters.changed().await;
        };
        tokio::select! {
            biased;
            // The sender lives in the store, so this cannot fail.
            _ = self.commits.changed() => {}
            () = progress => {
                self.next_progress = Instant::now() + PROGRESS_INTERVAL;
                self.collect_progress().await;
            }
        }
    }

    async fn collect_progress(&mut self) {
        self.counters.borrow_and_update();
        for (id, attempt, progress) in self.inner.progress.all() {
            if self.told.get(&id).is_some_and(|(n, told)| *n == attempt && *told == progress)
                || self.filter.job_id.as_ref().is_some_and(|wanted| *wanted != id)
            {
                continue;
            }
            let job = id.clone();
            let Ok(job) = self.inner.with_store(move |s| s.db.job(&job)).await else { continue };
            let elsewhere = self.filter.batch_id.is_some() && self.filter.batch_id != job.batch_id;
            // The stage may be ahead of this stream. Its event comes first then.
            if elsewhere || job.attempt != attempt || job.cursor > self.journal.cursor {
                continue;
            }
            self.told.insert(id.clone(), (attempt, progress.clone()));
            self.queue.push_back(Event {
                schema_version: EVENT_VERSION,
                cursor: self.journal.cursor,
                at: Timestamp::now(),
                body: EventBody::JobProgress {
                    batch_id: job.batch_id,
                    job_id: id,
                    attempt,
                    state: job.state,
                    progress,
                },
            });
        }
    }
}
