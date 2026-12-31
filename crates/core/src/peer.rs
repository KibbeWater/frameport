//! Paired devices, permissions and what a worker tells a controller.

use crate::{
    ApprovalId, Digest, Error, JobId, PeerId, Timestamp,
    job::{Applied, ExtraFile, JobState, MediaCheck, Progress, Timing, Usage},
    profile::ContentSource,
    scene::SceneReport,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Things a paired controller may be allowed to do. Executing commands and
/// browsing files are absent on purpose: the protocol cannot express them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Permission {
    SubmitRenders,
    SyncResourcePacks,
    SyncShaders,
    ChangeSettings,
    /// Without `Allow`, each JAR needs local approval.
    InstallMods,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Grant {
    Allow,
    Ask,
    Deny,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(transparent)]
pub struct Permissions(pub BTreeMap<Permission, Grant>);

impl Default for Permissions {
    fn default() -> Self {
        use Permission as P;
        Self(BTreeMap::from([
            (P::SubmitRenders, Grant::Allow),
            (P::SyncResourcePacks, Grant::Allow),
            (P::SyncShaders, Grant::Allow),
            (P::ChangeSettings, Grant::Allow),
            (P::InstallMods, Grant::Ask),
        ]))
    }
}

impl Permissions {
    /// A permission missing from the map is denied.
    pub fn get(&self, p: Permission) -> Grant {
        self.0.get(&p).copied().unwrap_or(Grant::Deny)
    }
}

/// Who is calling a worker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Caller {
    /// The signed-in user on this machine.
    Local,
    Peer(PeerId),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PeerRecord {
    pub id: PeerId,
    pub name: String,
    pub paired_at: Timestamp,
    pub last_seen: Option<Timestamp>,
    /// Last working `host:port` hints, most recent first.
    pub addresses: Vec<String>,
    pub permissions: Permissions,
    pub revoked: bool,
    pub connected: bool,
    pub roles: Roles,
    /// When it was removed from the network, here or on another member.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revoked_at: Option<Timestamp>,
    /// The member that told this device about it. `None` if the two paired directly.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub introduced_by: Option<PeerId>,
}

impl PeerRecord {
    /// The newer of joining and leaving. The latest statement about a device wins.
    pub fn changed_at(&self) -> i64 {
        latest(&self.paired_at, self.revoked_at.as_ref())
    }
}

/// What members of a network tell each other about the devices they trust.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Member {
    pub id: PeerId,
    pub name: String,
    pub roles: Roles,
    /// `host:port` hints that worked for the sender, most recent first.
    pub addresses: Vec<String>,
    /// When it joined the network.
    pub joined_at: Timestamp,
    /// When it was removed from the network, if it was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub removed_at: Option<Timestamp>,
}

impl Member {
    pub fn changed_at(&self) -> i64 {
        latest(&self.joined_at, self.removed_at.as_ref())
    }
}

fn latest(joined: &Timestamp, removed: Option<&Timestamp>) -> i64 {
    let millis = |t: &Timestamp| t.unix_millis().unwrap_or_default();
    removed.map_or(millis(joined), |r| millis(r).max(millis(joined)))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Roles {
    pub controller: bool,
    pub worker: bool,
}

/// An unauthenticated mDNS result. Grants nothing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DiscoveredPeer {
    /// Random per process start, so the record does not identify a device.
    pub instance: String,
    pub addresses: Vec<String>,
    pub protocol_min: u32,
    pub protocol_max: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct WorkerInfo {
    pub app_version: String,
    pub protocol_min: u32,
    pub protocol_max: u32,
    /// `macos-arm64` or `windows-x64`.
    pub platform: String,
    pub renderers: Vec<RendererInfo>,
    pub free_bytes: u64,
    pub accepting_jobs: bool,
    /// Reason when not accepting, for example a locked session.
    pub unavailable_reason: Option<String>,
    pub permissions: Permissions,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RendererInfo {
    pub id: String,
    pub version: String,
    pub available: bool,
    pub problems: Vec<Error>,
    pub encoders: Vec<String>,
    /// Extension name to newest supported version.
    pub extensions: BTreeMap<String, u32>,
    pub max_width: u32,
    pub max_height: u32,
    /// Whether progress events carry frame counts.
    pub reports_frames: bool,
}

/// Bytes of an object already staged on the worker.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct BlobNeed {
    pub digest: Digest,
    /// Resume offset. Zero means nothing usable is staged.
    pub have: u64,
}

/// Worker-side view of one attempt, journaled before it is reported.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct WorkerJobStatus {
    /// Strictly increasing across all attempts on this worker.
    pub seq: u64,
    pub job_id: JobId,
    pub attempt: u32,
    /// `Preparing`, `Rendering`, `Validating`, `Returning`, `Cancelling`,
    /// `Failed` or `Cancelled`. `Returning` means the result is ready to
    /// fetch. `Completed` appears after the controller acknowledges it.
    pub state: JobState,
    pub progress: Progress,
    pub error: Option<Error>,
    pub result: Option<WorkerResult>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct WorkerResult {
    pub media: MediaCheck,
    pub renderer_version: String,
    pub encoder: String,
    pub substitutions: Vec<String>,
    /// The renderer's frame total, if speed keyframes or similar changed the
    /// one that follows from the settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frames: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applied: Option<Applied>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scene: Option<SceneReport>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<ExtraFile>,
    pub timing: Timing,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<Usage>,
    pub log_bytes: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactKind {
    Video,
    /// Sanitized attempt log.
    Log,
    /// Index into `WorkerResult::files`.
    File(u32),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Approval {
    pub id: ApprovalId,
    pub peer_id: Option<PeerId>,
    pub permission: Permission,
    pub digest: Digest,
    pub label: String,
    pub version: String,
    /// As stated by the other device.
    pub source: ContentSource,
    pub requested_at: Timestamp,
    /// `None` while pending.
    pub granted: Option<bool>,
}
