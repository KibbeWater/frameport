//! Queue entries, their state machine and delivery reports.

use crate::{
    BatchId, Cursor, Digest, Error, JobId, PeerId, Timestamp, manifest::ShotManifest, scene::SceneReport,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum JobState {
    Queued,
    WaitingForWorker,
    Paused,
    Transferring,
    Preparing,
    Rendering,
    Validating,
    Returning,
    Cancelling,
    Completed,
    Failed,
    Cancelled,
}

impl JobState {
    pub const ALL: [Self; 12] = [
        Self::Queued,
        Self::WaitingForWorker,
        Self::Paused,
        Self::Transferring,
        Self::Preparing,
        Self::Rendering,
        Self::Validating,
        Self::Returning,
        Self::Cancelling,
        Self::Completed,
        Self::Failed,
        Self::Cancelled,
    ];

    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }

    /// Assigned to a worker and not finished.
    pub fn is_active(self) -> bool {
        matches!(
            self,
            Self::Transferring
                | Self::Preparing
                | Self::Rendering
                | Self::Validating
                | Self::Returning
                | Self::Cancelling
        )
    }

    fn rank(self) -> u8 {
        match self {
            Self::Queued | Self::WaitingForWorker | Self::Paused => 0,
            Self::Transferring => 1,
            Self::Preparing => 2,
            Self::Rendering => 3,
            Self::Validating => 4,
            Self::Returning => 5,
            Self::Cancelling => 6,
            Self::Completed | Self::Failed | Self::Cancelled => 7,
        }
    }

    /// Whether the store may move a job from `self` to `next`.
    ///
    /// Forward jumps are legal because a reconnecting controller can learn
    /// about several worker stages at once. Active work can return to the
    /// waiting states only when the worker confirmed it never accepted it.
    /// Terminal states change only through an explicit retry.
    pub fn can_become(self, next: Self) -> bool {
        if self.is_terminal() {
            return next == Self::Queued && matches!(self, Self::Failed | Self::Cancelled);
        }
        match (self, next) {
            (Self::Cancelling, n) => n.is_terminal(),
            (_, Self::Completed) => self == Self::Returning,
            (_, Self::Failed | Self::Cancelled | Self::Cancelling) => true,
            (Self::Transferring | Self::Preparing, Self::Queued | Self::WaitingForWorker) => true,
            (a, b) if a.rank() == 0 && b.rank() == 0 => a != b,
            // Paused jobs must be resumed first.
            (Self::Paused, _) => false,
            (a, b) => b.rank() > a.rank(),
        }
    }
}

/// Which computer should do the work.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WorkerTarget {
    /// This machine, through the same queue.
    Local,
    Peer(PeerId),
    /// Whichever computer of the network is free first. Only a pool job that
    /// no worker has taken yet has it.
    Pool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Job {
    pub id: JobId,
    pub external_id: String,
    /// Scope for idempotency. Defaults to the canonical manifest directory's digest.
    pub project: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch_id: Option<BatchId>,
    /// Position inside the batch, from zero.
    #[serde(default)]
    pub batch_index: u32,
    pub state: JobState,
    pub attempt: u32,
    /// Covers the manifest and every snapshotted input.
    pub input_digest: Digest,
    pub profile_revision: Digest,
    /// The worker of the current attempt. `pool` until a worker takes a pool job.
    pub worker: WorkerTarget,
    /// Any free worker may take the job. Each new attempt goes back to the pool.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pool: bool,
    /// Tracked separately from `state`, which is the last confirmed state.
    pub worker_connected: bool,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<Timestamp>,
    pub progress: Progress,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<Error>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifacts: Option<Artifacts>,
    /// Journal position of the newest event for this job.
    pub cursor: Cursor,
}

/// Unknown values stay `null`. Nothing here is estimated.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Progress {
    #[serde(default)]
    pub bytes_sent: u64,
    #[serde(default)]
    pub bytes_to_send: u64,
    #[serde(default)]
    pub bytes_received: u64,
    #[serde(default)]
    pub bytes_to_receive: u64,
    pub frames_done: Option<u64>,
    pub frames_total: Option<u64>,
    pub render_fps: Option<f64>,
    pub eta_seconds: Option<f64>,
}

/// Paths on the controller, relative to the caller's `--output` as given.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Artifacts {
    pub video: String,
    pub report: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log: Option<String>,
    /// Files that the shot delivers besides its video.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
}

/// A file that comes with a video, such as its camera track.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ExtraFile {
    pub name: String,
    pub digest: Digest,
    pub bytes: u64,
}

/// Most files that one shot can deliver besides its video.
pub const MAX_EXTRA_FILES: usize = 256;
/// For all of them together.
pub const MAX_EXTRA_BYTES: u64 = 1 << 30;
/// The file that `camera_track` asks for.
pub const CAMERA_TRACK: &str = "camera.json";

/// Settings as the renderer really used them.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Applied {
    /// Frames that were rendered and thrown away before the first real one.
    pub warmup_frames: u32,
    pub supersampling: bool,
    /// The shader pack that was drawing.
    pub shader_pack: Option<String>,
}

/// Everything a worker needs to run one attempt.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct JobOffer {
    pub job_id: JobId,
    pub attempt: u32,
    pub manifest: ShotManifest,
    pub profile_revision: Digest,
    /// Logical name to object. Keys are `replay`, `editor_state` and
    /// `ext/<extension>/<asset name>`.
    pub inputs: BTreeMap<String, InputRef>,
    pub input_digest: Digest,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct InputRef {
    pub digest: Digest,
    pub size: u64,
    pub filename: String,
}

/// Technical facts measured from a media file.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct MediaInfo {
    pub bytes: u64,
    pub digest: Digest,
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub duration_seconds: f64,
    pub frames: Option<u64>,
    pub video_codec: String,
    pub audio: bool,
    /// Representative frames were decoded, not just indexed.
    pub decoded: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct MediaCheck {
    pub info: MediaInfo,
    pub passed: bool,
    pub discrepancies: Vec<String>,
}

/// Written next to the video as JSON before the video is published.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RenderReport {
    pub schema_version: u32,
    pub job_id: JobId,
    pub external_id: String,
    pub attempt: u32,
    pub manifest: ShotManifest,
    pub profile_revision: Digest,
    pub input_digest: Digest,
    pub renderer: String,
    pub renderer_version: String,
    /// The encoder that ran, not the one requested.
    pub encoder: String,
    pub media: MediaCheck,
    /// Settings that differ from the request, with reasons.
    pub substitutions: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applied: Option<Applied>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scene: Option<SceneReport>,
    /// What the directory next to the video holds.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<ExtraFile>,
    pub timing: Timing,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<Usage>,
    /// Name of the log next to the report.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log: Option<String>,
}

/// How busy the rendering computer was during the export, all programs
/// together. What could not be measured is absent.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct Usage {
    /// Average load of the busiest part of the graphics card.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gpu_percent: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gpu_memory_peak_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gpu_memory_bytes: Option<u64>,
    /// Average load of all processor cores.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cpu_percent: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory_peak_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory_bytes: Option<u64>,
}

/// Milliseconds spent in each stage. Unmeasured stages are `null`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Timing {
    pub queued_ms: Option<u64>,
    pub transfer_ms: Option<u64>,
    pub startup_ms: Option<u64>,
    /// Opening the replay, seeking, loading the world and staging the scene.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load_ms: Option<u64>,
    /// How long the loaded shot waited for the one before it. Only shots that
    /// a spare game loaded ahead of time have this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held_ms: Option<u64>,
    pub warmup_ms: Option<u64>,
    pub export_ms: Option<u64>,
    pub validation_ms: Option<u64>,
    pub return_ms: Option<u64>,
    pub total_ms: Option<u64>,
}

#[cfg(test)]
mod tests {
    use super::JobState::*;

    #[test]
    fn transitions() {
        for (a, b, ok) in [
            (Queued, Transferring, true),
            (Queued, Rendering, true),
            (Queued, Completed, false),
            (Returning, Completed, true),
            (Rendering, Transferring, false),
            (Rendering, Queued, false),
            (Preparing, WaitingForWorker, true),
            (Paused, Rendering, false),
            (Paused, Queued, true),
            (Cancelling, Rendering, false),
            (Cancelling, Completed, true),
            (Completed, Queued, false),
            (Failed, Queued, true),
            (Failed, Rendering, false),
        ] {
            assert_eq!(a.can_become(b), ok, "{a:?} -> {b:?}");
        }
    }
}
