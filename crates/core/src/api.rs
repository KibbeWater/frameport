//! Local API: JSON lines over a user-only Unix socket or named pipe.
//!
//! The client sends one `RequestFrame` per line. The service answers with
//! `ResponseFrame`s carrying the same `id`. Every method gets exactly one
//! `result` or `error`, except `watch`, which gets one `snapshot`, any number
//! of `event`s, optional `heartbeat`s and then `end` or `error`.

use crate::{
    ApprovalId, BatchId, Cursor, Error, JobId, PeerId, ProfileId, Timestamp,
    event::Event,
    job::{Job, JobState, WorkerTarget},
    manifest::{BatchManifest, ShotManifest, ValidationReport},
    peer::{Approval, DiscoveredPeer, PeerRecord, Permissions, Roles, WorkerInfo},
    profile::{DiffReport, ProfileRevision, ProfileSpec},
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct RequestFrame {
    pub api_version: u32,
    pub id: u64,
    #[serde(flatten)]
    pub request: Request,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct ResponseFrame {
    pub id: u64,
    #[serde(flatten)]
    pub body: ResponseBody,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum ResponseBody {
    /// The method's result type is given on each `Request` variant.
    Result(Value),
    Error(Error),
    Snapshot(WatchSnapshot),
    Event(Event),
    Heartbeat,
    End,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "method", content = "params")]
pub enum Request {
    /// -> `Status`
    #[serde(rename = "status")]
    Status,
    /// -> `Vec<WorkerEntry>`
    #[serde(rename = "workers.list")]
    WorkersList,
    /// -> `Capabilities`
    #[serde(rename = "capabilities")]
    Capabilities,

    /// -> `Vec<ProfileRevision>`, the newest revision of each profile
    #[serde(rename = "profiles.list")]
    ProfilesList,
    /// -> `ProfileRevision`
    #[serde(rename = "profiles.get")]
    ProfilesGet { profile: String },
    /// Creates the profile, or a new revision if content changed. -> `ProfileRevision`
    #[serde(rename = "profiles.save")]
    ProfilesSave { spec: Box<ProfileSpec> },
    /// Refused while a job uses it. -> `Empty`
    #[serde(rename = "profiles.delete")]
    ProfilesDelete { profile_id: ProfileId },
    /// -> `DiffReport`
    #[serde(rename = "profiles.diff")]
    ProfilesDiff { profile: String, worker: String },
    /// Transfers and activates, requesting approvals as needed. -> `DiffReport`
    #[serde(rename = "profiles.sync")]
    ProfilesSync { profile: String, worker: String },
    /// What the shader pack of a profile offers, with what its mods add. The
    /// profile does not have to be saved. `settings` is the absolute path of an
    /// Iris settings file to read values from. -> `ShaderReport`
    #[serde(rename = "profiles.shader")]
    ProfilesShader { spec: Box<ProfileSpec>, settings: Option<String> },
    /// Copies a local file or folder into the object store. -> `ImportResult`
    #[serde(rename = "assets.import")]
    AssetsImport { path: String, kind: ImportKind },
    /// Optional network call. -> `Vec<CatalogProject>`
    #[serde(rename = "catalog.search")]
    CatalogSearch { query: String, kind: ImportKind, minecraft: String },
    /// Resolves and downloads a pinned release with dependencies. -> `Vec<ModEntry>`
    #[serde(rename = "catalog.resolve")]
    CatalogResolve { project_id: String, version_id: Option<String>, minecraft: String },
    /// The same for one shader or resource pack. Names what it requires in the
    /// warnings and does not download that. -> `ImportResult`
    #[serde(rename = "catalog.resolve_pack")]
    CatalogResolvePack { project_id: String, version_id: Option<String>, kind: ImportKind, minecraft: String },

    /// -> `ValidationReport`
    #[serde(rename = "validate")]
    Validate(Box<SubmitShot>),
    /// Durable once this returns. -> `Submitted`
    #[serde(rename = "submit")]
    Submit(Box<SubmitShot>),
    /// -> `Submitted`
    #[serde(rename = "submit_batch")]
    SubmitBatch(Box<SubmitBatch>),

    /// -> `Job`
    #[serde(rename = "jobs.get")]
    JobsGet { job_id: JobId },
    /// -> `Vec<Job>`, oldest first
    #[serde(rename = "jobs.list")]
    JobsList(JobFilter),
    /// Returns before the worker confirms. -> `Job`
    #[serde(rename = "jobs.cancel")]
    JobsCancel { job_id: JobId },
    /// New attempt on the frozen job. -> `Job`
    #[serde(rename = "jobs.retry")]
    JobsRetry { job_id: JobId },
    /// Queues new attempts for failed and cancelled members only. -> `Vec<Job>`
    #[serde(rename = "batches.retry_failed")]
    BatchesRetryFailed { batch_id: BatchId },
    /// Copies a finished result elsewhere. -> `Artifacts`
    #[serde(rename = "jobs.fetch")]
    JobsFetch { job_id: JobId, output: String },
    /// -> `Vec<AttemptLog>`
    #[serde(rename = "jobs.logs")]
    JobsLogs { job_id: JobId, attempt: Option<u32> },
    /// Streams. See the module documentation.
    #[serde(rename = "watch")]
    Watch(WatchRequest),

    /// Lets the active shot finish. -> `Status`
    #[serde(rename = "queue.pause")]
    QueuePause,
    /// -> `Status`
    #[serde(rename = "queue.resume")]
    QueueResume,

    /// -> `Vec<PeerRecord>`
    #[serde(rename = "devices.list")]
    DevicesList,
    /// -> `Discovery`
    #[serde(rename = "devices.discover")]
    DevicesDiscover,
    /// Shows a code here for the other device to enter. -> `PairingSession`
    #[serde(rename = "devices.pair_listen")]
    DevicesPairListen,
    /// Public ID for enrollment with a coordinator. -> `String`
    #[serde(rename = "devices.identity")]
    DevicesIdentity,
    /// Ask an internet worker to reconnect on demand. -> `Empty`
    #[serde(rename = "devices.connect")]
    DevicesConnect { peer_id: PeerId },
    /// Publish an invitation on the configured coordinator. -> `PairingSession`
    #[serde(rename = "devices.internet_listen")]
    DevicesInternetListen,
    /// Uses the code shown on the other device. -> `PeerRecord`
    #[serde(rename = "devices.pair_connect")]
    DevicesPairConnect { address: String, code: String },
    /// -> `Empty`
    #[serde(rename = "devices.pair_cancel")]
    DevicesPairCancel,
    /// Takes effect at once, closing live connections. -> `Empty`
    #[serde(rename = "devices.revoke")]
    DevicesRevoke { peer_id: PeerId },
    /// -> `PeerRecord`
    #[serde(rename = "devices.set_permissions")]
    DevicesSetPermissions { peer_id: PeerId, permissions: Permissions },

    /// -> `Vec<Approval>`
    #[serde(rename = "approvals.list")]
    ApprovalsList { pending_only: bool },
    /// Local user only. -> `Approval`
    #[serde(rename = "approvals.decide")]
    ApprovalsDecide { approval_id: ApprovalId, grant: bool },

    /// -> `CacheInfo`
    #[serde(rename = "cache.info")]
    CacheInfo,
    /// Evicts unpinned objects by last use. -> `CacheInfo`
    #[serde(rename = "cache.evict")]
    CacheEvict { target_bytes: u64 },

    /// -> `Settings`
    #[serde(rename = "settings.get")]
    SettingsGet,
    /// -> `Settings`
    #[serde(rename = "settings.set")]
    SettingsSet(Box<Settings>),
    /// Redacted text for review before sharing. -> `SupportBundle`
    #[serde(rename = "support.preview")]
    SupportPreview,
    /// -> `Empty`, then the service exits
    #[serde(rename = "service.stop")]
    ServiceStop { mode: StopMode },
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
pub struct Empty {}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum StopMode {
    /// Finish the active shot and its delivery first.
    Drain,
    /// Stop now. Active work is recovered on the next start.
    Now,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Status {
    pub app_version: String,
    pub api_version: u32,
    pub state: OverallState,
    pub roles: Roles,
    pub queue_paused: bool,
    pub queued: u32,
    /// Jobs of this computer that a worker has. See `hosted` for the others.
    pub active: Vec<JobId>,
    /// Unfinished work for other computers. Its jobs are known only there.
    #[serde(default)]
    pub hosted: u32,
    pub pending_approvals: u32,
    pub cursor: Cursor,
    pub problems: Vec<Error>,
    /// This computer, if it renders.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hardware: Option<Hardware>,
}

/// Drives the tray icon.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OverallState {
    Offline,
    Ready,
    Active,
    Paused,
    Attention,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct WorkerEntry {
    pub target: WorkerTarget,
    /// Accepted wherever a request takes a `worker` string. `local` is reserved.
    pub name: String,
    pub connected: bool,
    /// Last known when disconnected.
    pub info: Option<WorkerInfo>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Capabilities {
    pub app_version: String,
    pub api_version: u32,
    pub manifest_versions: Vec<u32>,
    pub event_version: u32,
    pub workers: Vec<WorkerEntry>,
    pub profiles: Vec<String>,
}

/// The service reads and snapshots inputs from `base_dir`, an absolute path.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SubmitShot {
    pub manifest: ShotManifest,
    pub base_dir: String,
    /// Peer ID, unique peer name or `local`.
    pub worker: Option<String>,
    /// Absolute destination directory. Optional when validating.
    pub output_dir: Option<String>,
    /// How to spell `output_dir` in artifact paths, for example `./renders`.
    pub output_label: Option<String>,
    /// Overrides the default project scope.
    pub project: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SubmitBatch {
    pub manifest: BatchManifest,
    pub base_dir: String,
    pub worker: Option<String>,
    pub output_dir: String,
    pub output_label: Option<String>,
    pub project: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Submitted {
    pub batch_id: Option<BatchId>,
    /// In manifest order.
    pub jobs: Vec<Job>,
    /// True when an identical earlier submission was returned.
    pub existing: bool,
    pub warnings: Vec<String>,
    /// Watch from here to see everything after submission.
    pub cursor: Cursor,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct JobFilter {
    pub batch_id: Option<BatchId>,
    pub external_id: Option<String>,
    pub project: Option<String>,
    #[serde(default)]
    pub states: Vec<JobState>,
    /// Newest N, still returned oldest first.
    pub limit: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AttemptLog {
    pub attempt: u32,
    pub text: String,
    pub truncated: bool,
}

/// With no job or batch the stream covers everything and never ends.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct WatchRequest {
    pub job_id: Option<JobId>,
    pub batch_id: Option<BatchId>,
    /// Resume after this event. Without it the snapshot is authoritative.
    /// `CURSOR_EXPIRED` if the journal no longer reaches back this far.
    pub after: Option<Cursor>,
    #[serde(default)]
    pub terminal_only: bool,
    #[serde(default)]
    pub progress: bool,
}

/// Consistent with `cursor`. Without a target, it holds the unfinished jobs
/// and the most recently finished ones. Without `after`, the service follows it with the
/// terminal events of targets that had already finished.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct WatchSnapshot {
    pub cursor: Cursor,
    pub jobs: Vec<Job>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PairingSession {
    /// Short-lived and single use.
    pub code: String,
    pub expires_at: Timestamp,
    pub addresses: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Discovery {
    pub peers: Vec<DiscoveredPeer>,
    /// Blocked multicast, firewall or version problems.
    pub problems: Vec<Error>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ImportKind {
    Mod,
    Shader,
    ResourcePack,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ImportResult {
    Mod {
        entry: crate::profile::ModEntry,
        warnings: Vec<String>,
    },
    Pack {
        content: crate::profile::PackContent,
        /// Discovered shader controls; empty for resource packs.
        options: Vec<ShaderOption>,
        presets: Vec<String>,
        warnings: Vec<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ShaderOption {
    pub name: String,
    pub label: Option<String>,
    pub default: String,
    /// Allowed values. `["true", "false"]` for toggles.
    pub values: Vec<String>,
    /// Menu path inside the pack's settings screen.
    pub screen: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ShaderReport {
    /// Name of the pack in the game.
    pub pack: String,
    /// The mod that changes the pack when the game starts, with its version.
    pub patched_by: Option<String>,
    pub options: Vec<ShaderOption>,
    pub presets: Vec<String>,
    pub warnings: Vec<String>,
    /// Only if a settings file was given.
    pub settings: Option<ShaderSettings>,
}

/// Content of an Iris settings file, compared with a pack.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ShaderSettings {
    /// Fits `ShaderSelection::options`.
    pub values: std::collections::BTreeMap<String, String>,
    /// Entries the pack does not offer, or not with this value.
    pub unknown: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CatalogProject {
    pub project_id: String,
    pub title: String,
    pub description: String,
    pub license: Option<String>,
    pub downloads: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CacheInfo {
    pub objects: u64,
    pub bytes: u64,
    pub pinned_bytes: u64,
    pub limit_bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    pub device_name: String,
    pub roles: Roles,
    pub cache_limit_bytes: u64,
    /// Stop a warm renderer after this long without work.
    pub idle_timeout_seconds: u64,
    pub max_retries: u32,
    pub launch_at_login: bool,
    pub notifications: bool,
    pub prevent_sleep_while_rendering: bool,
    /// Render without a visible game window. Only has an effect on Windows.
    pub hide_game_window: bool,
    /// Load the next shot in a second game while the current one renders.
    pub spare_game: SpareGame,
    pub discovery: bool,
    /// Opt in to coordinator introductions for internet pairings only.
    pub internet: bool,
    /// DNS name only. Empty selects the bundled coordinator.
    pub coordinator_host: String,
    /// UDP port for peers. Zero picks one.
    pub listen_port: u16,
    pub update_channel: UpdateChannel,
    pub automatic_updates: bool,
    /// Machine-local renderer setup. Never sent to a peer.
    pub flashback: Option<FlashbackSetup>,
    /// Enables the simulated renderer.
    pub simulated_renderer: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            device_name: "Frameport".into(),
            roles: Roles { controller: true, worker: false },
            cache_limit_bytes: 20 * 1024 * 1024 * 1024,
            idle_timeout_seconds: 600,
            max_retries: 2,
            launch_at_login: true,
            notifications: true,
            prevent_sleep_while_rendering: true,
            hide_game_window: true,
            spare_game: SpareGame::Automatic,
            discovery: true,
            internet: false,
            coordinator_host: String::new(),
            listen_port: 0,
            update_channel: UpdateChannel::Stable,
            automatic_updates: true,
            flashback: None,
            simulated_renderer: false,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SpareGame {
    /// Measures each shot and starts a second game if there is room for it.
    #[default]
    Automatic,
    /// Without looking at the free memory.
    On,
    Off,
}

/// This computer's parts, and what they are good for.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Hardware {
    pub gpu: Option<String>,
    pub gpu_memory_bytes: Option<u64>,
    pub memory_bytes: Option<u64>,
    /// The recommended setting.
    pub spare_game: SpareGame,
    /// Why, in one or two sentences.
    pub advice: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum UpdateChannel {
    Stable,
    Beta,
}

/// Local administration only.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FlashbackSetup {
    /// Existing launcher instance to copy from. Treated as read-only.
    pub source_instance: String,
    pub java_executable: Option<String>,
    #[serde(default)]
    pub extra_jvm_args: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SupportBundle {
    pub text: String,
}

/// Result types by method name, for schema generation and typed clients.
pub fn result_schemas() -> Vec<(&'static str, schemars::Schema)> {
    use crate::{job::Artifacts, profile::ModEntry};
    macro_rules! table {
        ($($method:literal => $ty:ty),* $(,)?) => {
            vec![$(($method, schemars::schema_for!($ty))),*]
        };
    }
    table! {
        "status" => Status, "workers.list" => Vec<WorkerEntry>, "capabilities" => Capabilities,
        "profiles.list" => Vec<ProfileRevision>, "profiles.get" => ProfileRevision,
        "profiles.save" => ProfileRevision, "profiles.delete" => Empty,
        "profiles.diff" => DiffReport, "profiles.sync" => DiffReport,
        "profiles.shader" => ShaderReport,
        "assets.import" => ImportResult, "catalog.search" => Vec<CatalogProject>,
        "catalog.resolve" => Vec<ModEntry>, "catalog.resolve_pack" => ImportResult,
        "validate" => ValidationReport,
        "submit" => Submitted, "submit_batch" => Submitted, "jobs.get" => Job,
        "jobs.list" => Vec<Job>, "jobs.cancel" => Job, "jobs.retry" => Job,
        "batches.retry_failed" => Vec<Job>, "jobs.fetch" => Artifacts,
        "jobs.logs" => Vec<AttemptLog>, "queue.pause" => Status, "queue.resume" => Status,
        "devices.list" => Vec<PeerRecord>, "devices.discover" => Discovery,
        "devices.identity"=>String, "devices.internet_listen"=>PairingSession, "devices.connect"=>Empty,
        "devices.pair_listen" => PairingSession, "devices.pair_connect" => PeerRecord,
        "devices.pair_cancel" => Empty, "devices.revoke" => Empty,
        "devices.set_permissions" => PeerRecord, "approvals.list" => Vec<Approval>,
        "approvals.decide" => Approval, "cache.info" => CacheInfo, "cache.evict" => CacheInfo,
        "settings.get" => Settings, "settings.set" => Settings,
        "support.preview" => SupportBundle, "service.stop" => Empty,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_round_trip() {
        let f = RequestFrame { api_version: 1, id: 7, request: Request::JobsGet { job_id: "job_1".into() } };
        let s = serde_json::to_string(&f).unwrap();
        assert_eq!(s, r#"{"api_version":1,"id":7,"method":"jobs.get","params":{"job_id":"job_1"}}"#);
        assert!(matches!(serde_json::from_str::<RequestFrame>(&s).unwrap().request, Request::JobsGet { .. }));
        let unit: RequestFrame =
            serde_json::from_str(r#"{"api_version":1,"id":1,"method":"status"}"#).unwrap();
        assert!(matches!(unit.request, Request::Status));
    }

    #[test]
    fn completed_event_matches_the_documented_shape() {
        let json = r#"{"schema_version":1,"cursor":"evt_391","at":"2026-01-01T00:00:00.000Z","type":"job.completed","batch_id":"batch_42","job_id":"job_8421","attempt":1,"artifacts":{"video":"renders/a.mp4","report":"renders/a.json"}}"#;
        let e: Event = serde_json::from_str(json).unwrap();
        assert!(e.body.is_terminal());
        assert_eq!(serde_json::to_string(&e).unwrap(), json);
    }
}
