//! Seams between components. Each has a real and a simulated implementation.

use crate::{
    Digest, Error, JobId, Result,
    job::{Applied, JobOffer, MediaCheck, Progress, Timing, Usage},
    manifest::ShotSettings,
    peer::{ArtifactKind, BlobNeed, Caller, RendererInfo, WorkerInfo, WorkerJobStatus},
    profile::{DiffReport, ProfileRevision, VideoCodec},
    scene::SceneReport,
};
use async_trait::async_trait;
use futures::stream::BoxStream;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    pin::Pin,
};
use tokio::{
    io::AsyncRead,
    sync::{mpsc, watch},
};

pub type ByteStream = Pin<Box<dyn AsyncRead + Send>>;

/// A worker as seen by a controller.
///
/// The worker runtime implements this directly for local jobs. The network
/// crate implements it over QUIC for remote ones and serves the runtime's
/// implementation to paired peers. The scheduler cannot tell them apart.
///
/// Every method is safe to repeat. A transport failure returns a retryable
/// `WORKER_UNAVAILABLE` and says nothing about the remote outcome.
#[async_trait]
pub trait WorkerEndpoint: Send + Sync {
    async fn info(&self, caller: &Caller) -> Result<WorkerInfo>;

    /// Reports what `revision` needs without changing anything.
    async fn diff(&self, caller: &Caller, revision: &ProfileRevision) -> Result<DiffReport>;

    /// Returns the objects from `wanted` that are absent or incomplete.
    async fn missing(&self, caller: &Caller, wanted: &[(Digest, u64)]) -> Result<Vec<BlobNeed>>;

    /// Appends to a staged object from `offset`. The object becomes visible
    /// only once all `size` bytes match `digest`. An interrupted call keeps
    /// the verified prefix.
    async fn put_blob(
        &self,
        caller: &Caller,
        digest: &Digest,
        size: u64,
        offset: u64,
        data: ByteStream,
    ) -> Result<()>;

    /// Stages the revision and makes it available to jobs. Rechecks every
    /// permission and approval. The previous revision stays usable on failure.
    async fn activate(&self, caller: &Caller, revision: &ProfileRevision) -> Result<()>;

    /// Journals acceptance before returning. Repeating the same job and
    /// attempt returns its current status without starting it again.
    async fn offer(&self, caller: &Caller, offer: &JobOffer) -> Result<WorkerJobStatus>;

    /// `None` means this worker never accepted the attempt.
    async fn job_status(&self, caller: &Caller, job: &JobId, attempt: u32)
    -> Result<Option<WorkerJobStatus>>;

    async fn cancel(&self, caller: &Caller, job: &JobId, attempt: u32) -> Result<WorkerJobStatus>;

    /// Statuses for the caller's own jobs with `seq` above `after`, then live
    /// ones. Ends with an error if the transport drops.
    async fn updates(
        &self,
        caller: &Caller,
        after: u64,
    ) -> Result<BoxStream<'static, Result<WorkerJobStatus>>>;

    async fn open_artifact(
        &self,
        caller: &Caller,
        job: &JobId,
        attempt: u32,
        kind: ArtifactKind,
        offset: u64,
    ) -> Result<ByteStream>;

    /// Confirms receipt. Only then may the worker delete the result.
    async fn acknowledge(&self, caller: &Caller, job: &JobId, attempt: u32) -> Result<()>;
}

/// One attempt with every input staged on local disk.
#[derive(Clone, Debug)]
pub struct RenderRequest {
    pub offer: JobOffer,
    pub revision: ProfileRevision,
    /// Same keys as `offer.inputs`. Private to this attempt and writable.
    pub inputs: BTreeMap<String, PathBuf>,
    /// Isolated game directory for the active revision.
    pub instance_dir: PathBuf,
    /// Another directory with the same content, for an attempt that starts
    /// while one more game is running.
    pub spare_dir: Option<PathBuf>,
    /// Scratch space for this attempt.
    pub job_dir: PathBuf,
    /// The renderer must write exactly this file.
    pub output: PathBuf,
    /// Empty directory for files that go to the caller together with the video.
    pub files: PathBuf,
}

#[derive(Clone, Debug)]
pub enum RenderEvent {
    Preparing,
    Rendering,
    Progress(Progress),
    /// One log line. The worker sanitizes it before storing.
    Log(String),
}

#[derive(Clone, Debug)]
pub struct RenderOutcome {
    pub renderer_version: String,
    pub encoder: String,
    pub substitutions: Vec<String>,
    /// Frames the renderer made, if the shot's own content changed the number
    /// that follows from its settings. Speed keyframes do that.
    pub frames: Option<u64>,
    pub applied: Option<Applied>,
    pub scene: Option<SceneReport>,
    /// Only the fields the renderer measured.
    pub timing: Timing,
    pub usage: Option<Usage>,
}

/// Runs one export at a time and may stay warm between them.
///
/// A renderer with [`room`](Self::room) takes a second call to `render` early.
/// It loads that shot and starts its export when the running one is over.
#[async_trait]
pub trait Renderer: Send + Sync {
    fn id(&self) -> &str;

    async fn probe(&self) -> Result<RendererInfo>;

    /// Returns after the output file is closed. When `cancel` becomes true it
    /// must stop, remove partial output and return `CANCELLED`.
    async fn render(
        &self,
        request: RenderRequest,
        events: mpsc::Sender<RenderEvent>,
        cancel: watch::Receiver<bool>,
    ) -> Result<RenderOutcome>;

    /// Whether `render` may be called now although another call still runs.
    fn room(&self) -> watch::Receiver<bool> {
        watch::channel(false).1
    }

    /// Stops any warm process. Called when idle, on revision change and on exit.
    async fn shutdown(&self) -> Result<()>;
}

/// What a finished file is compared with.
#[derive(Clone, Debug)]
pub struct MediaExpectation {
    pub settings: ShotSettings,
    pub codec: VideoCodec,
    /// See `RenderOutcome::frames`.
    pub frames: Option<u64>,
}

#[async_trait]
pub trait MediaVerifier: Send + Sync {
    /// `Err` means the check could not run. A bad file is `passed: false`,
    /// or `OUTPUT_INVALID` if it cannot be opened at all.
    async fn verify(&self, file: &Path, expect: &MediaExpectation) -> Result<MediaCheck>;
}

/// Helper for transports.
pub fn unavailable(message: impl Into<String>) -> Error {
    Error::new(crate::ErrorCode::WorkerUnavailable, crate::Stage::Transfer, message)
}
