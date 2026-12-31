//! Events in the service journal and on the watch stream.

use crate::{
    ApprovalId, BatchId, Cursor, Error, JobId, PeerId, Timestamp,
    job::{Artifacts, JobState, Progress, WorkerTarget},
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Event {
    pub schema_version: u32,
    /// Unique, ordered event ID. Pass to `--after` to resume.
    pub cursor: Cursor,
    pub at: Timestamp,
    #[serde(flatten)]
    pub body: EventBody,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type")]
pub enum EventBody {
    #[serde(rename = "job.state")]
    JobState {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        batch_id: Option<BatchId>,
        job_id: JobId,
        attempt: u32,
        state: JobState,
    },
    /// Rate limited. Never persisted, so its cursor is the last journaled one.
    #[serde(rename = "job.progress")]
    JobProgress {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        batch_id: Option<BatchId>,
        job_id: JobId,
        attempt: u32,
        state: JobState,
        progress: Progress,
    },
    /// Sent only after local verification and atomic publication.
    #[serde(rename = "job.completed")]
    JobCompleted {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        batch_id: Option<BatchId>,
        job_id: JobId,
        attempt: u32,
        artifacts: Artifacts,
    },
    #[serde(rename = "job.failed")]
    JobFailed {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        batch_id: Option<BatchId>,
        job_id: JobId,
        attempt: u32,
        error: Error,
    },
    #[serde(rename = "job.cancelled")]
    JobCancelled {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        batch_id: Option<BatchId>,
        job_id: JobId,
        attempt: u32,
        error: Error,
    },
    /// A worker took a pool job for this attempt.
    #[serde(rename = "job.assigned")]
    JobAssigned {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        batch_id: Option<BatchId>,
        job_id: JobId,
        attempt: u32,
        worker: WorkerTarget,
    },
    /// Every member is terminal. Repeats if a retried member finishes again.
    #[serde(rename = "batch.finished")]
    BatchFinished { batch_id: BatchId, summary: BatchSummary },
    #[serde(rename = "queue.changed")]
    QueueChanged { paused: bool },
    /// The amount of unfinished work for other computers.
    #[serde(rename = "hosted.changed")]
    HostedChanged { hosted: u32 },
    #[serde(rename = "worker.connection")]
    WorkerConnection { peer_id: PeerId, connected: bool },
    /// A device was paired, no matter which side showed the code. Repeats if a
    /// known device is paired again.
    #[serde(rename = "device.paired")]
    DevicePaired { peer_id: PeerId, name: String },
    /// Another member of the network told this device about a new member.
    #[serde(rename = "device.joined")]
    DeviceJoined { peer_id: PeerId, name: String, introduced_by: PeerId },
    /// A device left the network, removed here or on another member.
    #[serde(rename = "device.removed")]
    DeviceRemoved { peer_id: PeerId },
    #[serde(rename = "approval.requested")]
    ApprovalRequested { approval_id: ApprovalId, label: String },
    #[serde(rename = "approval.decided")]
    ApprovalDecided { approval_id: ApprovalId, granted: bool },
}

impl EventBody {
    pub fn job_id(&self) -> Option<&JobId> {
        match self {
            Self::JobState { job_id, .. }
            | Self::JobProgress { job_id, .. }
            | Self::JobCompleted { job_id, .. }
            | Self::JobFailed { job_id, .. }
            | Self::JobCancelled { job_id, .. }
            | Self::JobAssigned { job_id, .. } => Some(job_id),
            _ => None,
        }
    }
    pub fn batch_id(&self) -> Option<&BatchId> {
        match self {
            Self::JobState { batch_id, .. }
            | Self::JobProgress { batch_id, .. }
            | Self::JobCompleted { batch_id, .. }
            | Self::JobFailed { batch_id, .. }
            | Self::JobCancelled { batch_id, .. }
            | Self::JobAssigned { batch_id, .. } => batch_id.as_ref(),
            Self::BatchFinished { batch_id, .. } => Some(batch_id),
            _ => None,
        }
    }
    /// Kept under `--terminal-only`.
    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            Self::JobCompleted { .. }
                | Self::JobFailed { .. }
                | Self::JobCancelled { .. }
                | Self::BatchFinished { .. }
        )
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct BatchSummary {
    pub total: u32,
    pub completed: Vec<JobId>,
    pub failed: Vec<JobId>,
    pub cancelled: Vec<JobId>,
}
