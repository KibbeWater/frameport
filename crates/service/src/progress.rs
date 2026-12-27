//! Live counters. They are kept in memory and reach the store with the next
//! state change, so a fast render does not write to the disk all the time.

use frameport_core::{
    JobId,
    job::{Job, Progress},
};
use std::{
    collections::HashMap,
    pin::Pin,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    task::{Context, Poll, ready},
};
use tokio::{
    io::{AsyncRead, ReadBuf},
    sync::watch,
};

#[derive(Default)]
pub(crate) struct ProgressBoard {
    live: Mutex<HashMap<JobId, (u32, Progress)>>,
    changed: watch::Sender<u64>,
}

impl ProgressBoard {
    fn live(&self) -> MutexGuard<'_, HashMap<JobId, (u32, Progress)>> {
        self.live.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn update(&self, job: &JobId, attempt: u32, change: impl FnOnce(&mut Progress)) {
        let mut live = self.live();
        let entry = live.entry(job.clone()).or_insert_with(|| (attempt, Progress::default()));
        if entry.0 != attempt {
            *entry = (attempt, Progress::default());
        }
        let before = entry.1.clone();
        change(&mut entry.1);
        let moved = entry.1 != before;
        drop(live);
        if moved {
            self.changed.send_modify(|n| *n += 1);
        }
    }

    pub fn get(&self, job: &JobId, attempt: u32) -> Option<Progress> {
        self.live().get(job).filter(|(n, _)| *n == attempt).map(|(_, p)| p.clone())
    }

    pub fn all(&self) -> Vec<(JobId, u32, Progress)> {
        self.live().iter().map(|(job, (attempt, p))| (job.clone(), *attempt, p.clone())).collect()
    }

    /// Adds the live counters to a stored job.
    pub fn overlay(&self, mut job: Job) -> Job {
        if let Some(progress) = self.get(&job.id, job.attempt) {
            job.progress = progress;
        }
        job
    }

    pub fn forget(&self, job: &JobId) {
        self.live().remove(job);
    }

    pub fn updates(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }
}

/// Reports how many bytes were read.
pub(crate) struct Metered<R> {
    inner: R,
    report: Arc<dyn Fn(u64) + Send + Sync>,
}

impl<R> Metered<R> {
    pub fn new(inner: R, report: Arc<dyn Fn(u64) + Send + Sync>) -> Self {
        Self { inner, report }
    }
}

impl<R: AsyncRead + Unpin> AsyncRead for Metered<R> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let before = buffer.filled().len();
        ready!(Pin::new(&mut self.inner).poll_read(cx, buffer))?;
        let read = buffer.filled().len() - before;
        if read > 0 {
            (self.report)(read as u64);
        }
        Poll::Ready(Ok(()))
    }
}
