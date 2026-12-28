use crate::{
    access::Access,
    blocking, cancelled_error,
    config::WorkerConfig,
    environment::Environment,
    execute,
    jobdir::{self, JobDir},
    ledger::Ledger,
    lock,
    log::Sanitizer,
    recover,
    upload::Uploads,
};
use async_trait::async_trait;
use frameport_core::{
    ApprovalId, Digest, Error, ErrorCode, JobId, PEER_PROTOCOL_MIN, PEER_PROTOCOL_VERSION, PeerId, Result,
    Stage,
    api::StopMode,
    job::{JobOffer, JobState},
    peer::{Approval, ArtifactKind, BlobNeed, Caller, RendererInfo, WorkerInfo, WorkerJobStatus},
    profile::{DiffReport, ProfileRevision},
    traits::{ByteStream, MediaVerifier, Renderer, WorkerEndpoint, unavailable},
};
use frameport_store::{LogRole, Store};
use futures::{StreamExt, stream::BoxStream};
use std::{
    collections::{BTreeMap, HashSet, VecDeque},
    io::{Cursor, Seek, SeekFrom},
    path::PathBuf,
    sync::{Arc, Mutex},
};
use tokio::{
    sync::{RwLock, broadcast, watch},
    task::JoinHandle,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Running,
    /// Ends after the attempts that have begun.
    Draining,
    Stopped,
}

pub struct Inner {
    pub store: Store,
    pub renderers: Vec<Arc<dyn Renderer>>,
    pub verifier: Arc<dyn MediaVerifier>,
    pub config: WorkerConfig,
    pub access: Access,
    pub environment: Environment,
    pub ledger: Ledger,
    pub sanitizer: Arc<Sanitizer>,
    /// Shared by the renders that use it, held alone to replace it.
    pub warm: RwLock<Option<execute::Warm>>,
    pub phase: watch::Sender<Phase>,
    /// The last failure of each renderer itself, until it works again.
    pub health: Mutex<BTreeMap<String, Error>>,
    /// Game directories that a renderer has open.
    pub instances_in_use: Mutex<Vec<PathBuf>>,
    pub checked_archives: Mutex<HashSet<Digest>>,
    pub uploads: Mutex<Uploads>,
}

impl Inner {
    async fn probe(&self) -> Vec<RendererInfo> {
        let probes = self.renderers.iter().map(|renderer| async move {
            let mut info = renderer.probe().await.unwrap_or_else(|e| RendererInfo {
                id: renderer.id().to_owned(),
                version: "unknown".into(),
                available: false,
                problems: vec![self.sanitizer.clean_error(e)],
                encoders: Vec::new(),
                extensions: BTreeMap::new(),
                max_width: 0,
                max_height: 0,
                reports_frames: false,
            });
            info.problems.extend(lock(&self.health).get(renderer.id()).cloned());
            info
        });
        futures::future::join_all(probes).await
    }

    /// Accepts nothing new. The status of a known attempt, if there is one.
    fn known_offer(&self, caller: &Caller, offer: &JobOffer) -> Result<Option<WorkerJobStatus>> {
        self.access.permissions(caller)?;
        if self.store.db.worker_job(&offer.job_id, offer.attempt)?.is_none() {
            return Ok(None);
        }
        // Compares the caller and the content with the accepted offer.
        let (status, _) = self.store.db.accept_offer(caller, offer)?;
        Ok(Some(self.ledger.with_progress(status)))
    }

    /// Deletes what a finished attempt no longer needs. A device that lost its
    /// trust can never acknowledge, so that is done for it.
    pub fn retire(&self, caller: &Caller, status: &WorkerJobStatus) -> Result<()> {
        let dir = JobDir::to_clean(&self.config.jobs_dir, &(status.job_id.clone(), status.attempt));
        match status.state {
            JobState::Returning => dir.trim(),
            state if state.is_terminal() => dir.discard(),
            _ => return Ok(()),
        }
        match self.access.permissions(caller) {
            Err(e) if matches!(e.code, ErrorCode::PeerRevoked | ErrorCode::PermissionDenied) => {
                if status.state == JobState::Returning {
                    self.ledger.cancel(&status.job_id, status.attempt)?;
                    dir.discard();
                }
                self.store.db.acknowledge(caller, &status.job_id, status.attempt).map(drop)
            }
            other => other.map(drop),
        }
    }
}

/// The worker of this machine. See the crate documentation.
///
/// One process may run one worker per store. To change the renderers or the
/// configuration, stop this one and start another on the same store.
///
/// Dropping it without [`stop`](Self::stop) abandons the active attempt as a
/// crash would. The next start reconciles it.
pub struct WorkerRuntime {
    inner: Arc<Inner>,
    runner: Mutex<Option<JoinHandle<()>>>,
}

impl WorkerRuntime {
    /// Reconciles what the previous run left behind, then accepts jobs.
    ///
    /// An attempt that was accepted but not finished never runs again by
    /// itself. If its video was already complete it is validated and kept,
    /// otherwise the attempt fails with a retryable `RENDERER_CRASHED`.
    pub async fn start(
        store: Store,
        renderers: Vec<Arc<dyn Renderer>>,
        verifier: Arc<dyn MediaVerifier>,
        config: WorkerConfig,
    ) -> Result<Self> {
        jobdir::create_private(&config.jobs_dir)?;
        jobdir::create_private(&config.instances_dir)?;
        jobdir::create_private(&config.spare_instances_dir)?;
        let mut private =
            vec![config.jobs_dir.clone(), config.instances_dir.clone(), config.spare_instances_dir.clone()];
        private.extend(config.source_instance.clone());
        let inner = Arc::new(Inner {
            access: Access::new(store.db.clone()),
            environment: Environment::new(config.source_instance.clone(), config.limits.clone()),
            ledger: Ledger::new(store.db.clone(), config.progress_interval),
            sanitizer: Arc::new(Sanitizer::for_this_user(private, &config.private_words)),
            warm: RwLock::new(None),
            phase: watch::Sender::new(Phase::Running),
            health: Mutex::default(),
            instances_in_use: Mutex::default(),
            checked_archives: Mutex::default(),
            uploads: Mutex::default(),
            store,
            renderers,
            verifier,
            config,
        });
        recover::reconcile(&inner).await?;
        let runner = tokio::spawn(execute::run(inner.clone()));
        Ok(Self { inner, runner: Mutex::new(Some(runner)) })
    }

    /// Refuses new jobs with this reason, or accepts them again with `None`.
    /// Accepted jobs continue.
    pub async fn set_unavailable(&self, reason: Option<String>) -> Result<()> {
        let inner = self.inner.clone();
        blocking(move || {
            inner.ledger.refuse(reason);
            Ok(())
        })
        .await
    }

    /// Refuses new jobs and returns once every accepted one has finished.
    pub async fn drain(&self, reason: &str) -> Result<()> {
        self.set_unavailable(Some(reason.to_owned())).await?;
        let _ = self.inner.ledger.outstanding().wait_for(|n| *n == 0).await;
        Ok(())
    }

    /// Attempts that are waiting or running. Results that wait for their
    /// controller are not counted.
    pub fn outstanding(&self) -> watch::Receiver<usize> {
        self.inner.ledger.outstanding()
    }

    /// Stops the renderer and ends every `updates` stream. `Drain` finishes
    /// the attempts that have begun first. Attempts that did not finish fail with a
    /// retryable error. Results stay available after the next start.
    pub async fn stop(&self, mode: StopMode) -> Result<()> {
        self.set_unavailable(Some("The worker is stopping.".into())).await?;
        self.inner.phase.send_replace(match mode {
            StopMode::Drain => Phase::Draining,
            StopMode::Now => Phase::Stopped,
        });
        let runner = lock(&self.runner).take();
        let result = match runner {
            Some(runner) => runner.await.map_err(|_| Error::internal("The worker stopped unexpectedly.")),
            None => Ok(()),
        };
        self.inner.phase.send_replace(Phase::Stopped);
        result
    }

    /// New approval requests, as they are journaled. The store has them all.
    pub fn approval_requests(&self) -> broadcast::Receiver<Approval> {
        self.inner.access.requests()
    }

    /// Records the local user's decision. It covers exactly this content for
    /// exactly this device.
    pub async fn decide_approval(&self, id: &ApprovalId, granted: bool) -> Result<Approval> {
        let (db, id) = (self.inner.store.db.clone(), id.clone());
        blocking(move || db.decide_approval(&id, granted).map(|(approval, _)| approval)).await
    }

    /// Cancels a revoked device's jobs and deletes their results. Call it
    /// after recording the revocation.
    pub async fn forget_peer(&self, peer: &PeerId) -> Result<()> {
        let (inner, caller) = (self.inner.clone(), Caller::Peer(peer.clone()));
        blocking(move || {
            for job in inner.store.db.unacknowledged_worker_jobs()?.into_iter().filter(|j| j.caller == caller)
            {
                let status = inner.ledger.cancel(&job.offer.job_id, job.offer.attempt)?;
                inner.retire(&caller, &status)?;
            }
            Ok(())
        })
        .await
    }

    /// Runs blocking work for one call.
    async fn call<T: Send + 'static>(
        &self,
        caller: &Caller,
        work: impl FnOnce(&Inner, &Caller) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let (inner, caller) = (self.inner.clone(), caller.clone());
        blocking(move || work(&inner, &caller)).await
    }
}

impl Drop for WorkerRuntime {
    fn drop(&mut self) {
        if let Some(runner) = lock(&self.runner).take() {
            runner.abort();
        }
        self.inner.phase.send_replace(Phase::Stopped);
    }
}

fn platform() -> String {
    let arch = match std::env::consts::ARCH {
        "aarch64" => "arm64",
        "x86_64" => "x64",
        other => other,
    };
    format!("{}-{arch}", std::env::consts::OS)
}

#[async_trait]
impl WorkerEndpoint for WorkerRuntime {
    async fn info(&self, caller: &Caller) -> Result<WorkerInfo> {
        let (permissions, free_bytes, reason) = self
            .call(caller, |inner, caller| {
                let permissions = inner.access.permissions(caller)?;
                Ok((permissions, inner.usable_space()?, inner.ledger.refusing()))
            })
            .await?;
        Ok(WorkerInfo {
            app_version: env!("CARGO_PKG_VERSION").into(),
            protocol_min: PEER_PROTOCOL_MIN,
            protocol_max: PEER_PROTOCOL_VERSION,
            platform: platform(),
            renderers: self.inner.probe().await,
            free_bytes,
            accepting_jobs: reason.is_none(),
            unavailable_reason: reason,
            permissions,
        })
    }

    async fn diff(&self, caller: &Caller, revision: &ProfileRevision) -> Result<DiffReport> {
        self.call(caller, |inner, caller| inner.access.permissions(caller)).await?;
        let (renderers, revision) = (self.inner.probe().await, revision.clone());
        self.call(caller, move |inner, caller| inner.report(caller, &revision, &renderers)).await
    }

    async fn missing(&self, caller: &Caller, wanted: &[(Digest, u64)]) -> Result<Vec<BlobNeed>> {
        let wanted = wanted.to_vec();
        self.call(caller, move |inner, caller| inner.missing(caller, &wanted)).await
    }

    async fn put_blob(
        &self,
        caller: &Caller,
        digest: &Digest,
        size: u64,
        offset: u64,
        data: ByteStream,
    ) -> Result<()> {
        self.inner.receive(caller, digest, size, offset, data).await
    }

    async fn activate(&self, caller: &Caller, revision: &ProfileRevision) -> Result<()> {
        self.call(caller, |inner, caller| inner.access.permissions(caller)).await?;
        let (renderers, revision) = (self.inner.probe().await, revision.clone());
        self.call(caller, move |inner, caller| inner.activate(caller, &revision, &renderers)).await
    }

    async fn offer(&self, caller: &Caller, offer: &JobOffer) -> Result<WorkerJobStatus> {
        let copy = offer.clone();
        if let Some(status) = self.call(caller, move |inner, caller| inner.known_offer(caller, &copy)).await?
        {
            return Ok(status);
        }
        let (renderers, offer) = (self.inner.probe().await, offer.clone());
        self.call(caller, move |inner, caller| inner.accept(caller, &offer, &renderers)).await
    }

    async fn job_status(
        &self,
        caller: &Caller,
        job: &JobId,
        attempt: u32,
    ) -> Result<Option<WorkerJobStatus>> {
        let job = job.clone();
        self.call(caller, move |inner, caller| {
            inner.access.permissions(caller)?;
            let status = inner.store.db.worker_status(caller, &job, attempt)?;
            Ok(status.map(|s| inner.ledger.with_progress(s)))
        })
        .await
    }

    async fn cancel(&self, caller: &Caller, job: &JobId, attempt: u32) -> Result<WorkerJobStatus> {
        let job = job.clone();
        self.call(caller, move |inner, caller| {
            inner.access.own_job(caller, &job, attempt)?;
            let status = inner.ledger.cancel(&job, attempt)?;
            if status.state == JobState::Cancelled {
                JobDir::to_clean(&inner.config.jobs_dir, &(job, attempt)).discard();
            }
            Ok(status)
        })
        .await
    }

    async fn updates(
        &self,
        caller: &Caller,
        after: u64,
    ) -> Result<BoxStream<'static, Result<WorkerJobStatus>>> {
        self.call(caller, |inner, caller| inner.access.permissions(caller)).await?;
        let updates = Updates {
            caller: caller.clone(),
            after,
            seq: self.inner.store.db.worker_seq_updates(),
            progress: self.inner.ledger.progress_ticks(),
            phase: self.inner.phase.subscribe(),
            inner: self.inner.clone(),
            ready: VecDeque::new(),
            ended: false,
        };
        Ok(futures::stream::unfold(updates, Updates::next).boxed())
    }

    async fn open_artifact(
        &self,
        caller: &Caller,
        job: &JobId,
        attempt: u32,
        kind: ArtifactKind,
        offset: u64,
    ) -> Result<ByteStream> {
        let job = job.clone();
        self.call(caller, move |inner, caller| {
            let own = inner.access.own_job(caller, &job, attempt)?;
            let state = own.status.state;
            let past_end = || Error::invalid("The offset is past the end of the file.").at(Stage::Return);
            match kind {
                ArtifactKind::Log => {
                    let logs = inner.store.db.logs(LogRole::Worker, &job, Some(attempt))?;
                    let text = logs.into_iter().map(|l| l.text).collect::<String>().into_bytes();
                    let mut log = Cursor::new(text);
                    if offset > log.get_ref().len() as u64 {
                        return Err(past_end());
                    }
                    log.set_position(offset);
                    Ok(Box::pin(log) as ByteStream)
                }
                ArtifactKind::Video | ArtifactKind::File(_) if state == JobState::Returning => {
                    let dir = JobDir::of(&inner.config.jobs_dir, &own.offer);
                    let path = match kind {
                        ArtifactKind::File(index) => {
                            let files = own.status.result.iter().flat_map(|r| &r.files);
                            let file = files.into_iter().nth(index as usize);
                            let missing = || Error::not_found(format!("File {index} of this attempt"));
                            dir.files().join(&file.ok_or_else(missing)?.name)
                        }
                        _ => dir.output(),
                    };
                    let io = |e: std::io::Error| Error::from(e).at(Stage::Return);
                    let mut file = std::fs::File::open(path).map_err(io)?;
                    if offset > file.metadata().map_err(io)?.len() {
                        return Err(past_end());
                    }
                    file.seek(SeekFrom::Start(offset)).map_err(io)?;
                    Ok(Box::pin(tokio::fs::File::from_std(file)) as ByteStream)
                }
                ArtifactKind::Video | ArtifactKind::File(_) if state == JobState::Cancelled => {
                    Err(cancelled_error().at(Stage::Return))
                }
                ArtifactKind::Video | ArtifactKind::File(_) => {
                    let message = if state == JobState::Completed {
                        "The video was received and acknowledged before, so the worker deleted it."
                    } else {
                        "This attempt has no video to fetch."
                    };
                    Err(Error::new(ErrorCode::InvalidState, Stage::Return, message))
                }
            }
        })
        .await
    }

    async fn acknowledge(&self, caller: &Caller, job: &JobId, attempt: u32) -> Result<()> {
        let job = job.clone();
        self.call(caller, move |inner, caller| {
            inner.access.own_job(caller, &job, attempt)?;
            let status = inner.store.db.acknowledge(caller, &job, attempt)?;
            inner.retire(caller, &status)
        })
        .await
    }
}

/// One subscriber: journaled statuses in order, and live progress in between.
struct Updates {
    inner: Arc<Inner>,
    caller: Caller,
    after: u64,
    seq: watch::Receiver<u64>,
    progress: watch::Receiver<u64>,
    phase: watch::Receiver<Phase>,
    ready: VecDeque<WorkerJobStatus>,
    ended: bool,
}

impl Updates {
    async fn next(mut self) -> Option<(Result<WorkerJobStatus>, Self)> {
        if self.ended {
            return None;
        }
        loop {
            if let Some(status) = self.ready.pop_front() {
                return Some((Ok(status), self));
            }
            // Looked at before the journal, so nothing written before the stop is lost.
            let stopped = *self.phase.borrow_and_update() == Phase::Stopped;
            self.seq.borrow_and_update();
            let moved = self.progress.has_changed().unwrap_or(false);
            self.progress.borrow_and_update();
            let error = match self.read(moved).await {
                Ok(()) if !self.ready.is_empty() => continue,
                Ok(()) if !stopped => {
                    // The senders live in `inner`, so these cannot fail.
                    tokio::select! {
                        _ = self.seq.changed() => {}
                        _ = self.progress.changed() => self.progress.mark_changed(),
                        _ = self.phase.changed() => {}
                    }
                    continue;
                }
                Ok(()) => unavailable("The worker has stopped."),
                Err(e) => e,
            };
            self.ended = true;
            return Some((Err(error), self));
        }
    }

    async fn read(&mut self, with_progress: bool) -> Result<()> {
        let (inner, caller, after) = (self.inner.clone(), self.caller.clone(), self.after);
        let (statuses, live) = blocking(move || {
            inner.access.permissions(&caller)?;
            // Live first: if the journal moves on in between, it wins below.
            let live = if with_progress { inner.ledger.running(&caller) } else { Vec::new() };
            Ok((inner.store.db.worker_statuses_after(&caller, after)?, live))
        })
        .await?;
        self.after = statuses.last().map_or(after, |s| s.seq);
        let newer =
            |l: &WorkerJobStatus| statuses.iter().any(|s| s.job_id == l.job_id && s.attempt == l.attempt);
        let live: Vec<_> = live.into_iter().filter(|l| !newer(l)).collect();
        self.ready.extend(statuses);
        self.ready.extend(live);
        Ok(())
    }
}
