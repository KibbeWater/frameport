//! Everything the windows and the tray show. `apply` is a pure reducer: it
//! takes what the service said and returns the follow-up work to do.

use crate::profile_edit::{self, ShaderControls};
use frameport_core::{
    ApprovalId, BatchId, Cursor, Error, JobId, PeerId, ProfileId, Result, Timestamp,
    api::{
        AttemptLog, CacheInfo, CatalogProject, Discovery, ImportKind, ImportResult, OverallState,
        PairingSession, Request, Settings, ShaderReport, Status, WorkerEntry,
    },
    event::{Event, EventBody},
    job::{Artifacts, Job, JobState, Progress, RenderReport},
    peer::{Approval, PeerRecord},
    profile::{DiffReport, ModEntry, ProfileRevision, ProfileSpec},
};
use frameport_ipc::Update;
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    fmt,
    sync::Arc,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Screen {
    Overview,
    Queue,
    History,
    Profiles,
    Library,
    Devices,
    Storage,
    Settings,
    Support,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Connection {
    Connecting,
    Online,
    /// Reconnection is under way, unless `final_`.
    Offline {
        error: Error,
        final_: bool,
    },
}

/// Names one user action or background load, so its progress and failure show
/// up where it was started.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Op {
    Load(Topic),
    LoadJob(JobId),
    Logs(JobId),
    Report(JobId),
    Pause,
    Resume,
    Cancel(JobId),
    Retry(JobId),
    RetryBatch(BatchId),
    SaveCopy(JobId),
    SaveProfile,
    DeleteProfile(ProfileId),
    Diff,
    Sync,
    /// Imports a file and adds it to the named profile.
    Import(Option<String>),
    /// Reads what a shader pack offers, by `profile_edit::shader_key`.
    Shader(String),
    /// Reads an Iris settings file into the named profile.
    ShaderSettings(String),
    Search,
    /// Resolves a catalog project and adds it to the profile.
    AddMod {
        project: String,
        profile: String,
    },
    Discover,
    PairShow,
    Identity,
    PairEnter,
    PairCancel,
    Revoke(PeerId),
    Permissions(PeerId),
    Decide(ApprovalId),
    Evict,
    SaveSettings,
    Support,
    Stop,
    Update,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Topic {
    Status,
    Workers,
    Profiles,
    Devices,
    Approvals,
    Cache,
    Settings,
}

impl Topic {
    const ALL: [Self; 7] = [
        Self::Status,
        Self::Workers,
        Self::Profiles,
        Self::Devices,
        Self::Approvals,
        Self::Cache,
        Self::Settings,
    ];

    pub fn load(self) -> Effect {
        let request = match self {
            Self::Status => Request::Status,
            Self::Workers => Request::WorkersList,
            Self::Profiles => Request::ProfilesList,
            Self::Devices => Request::DevicesList,
            Self::Approvals => Request::ApprovalsList { pending_only: true },
            Self::Cache => Request::CacheInfo,
            Self::Settings => Request::SettingsGet,
        };
        Effect::Call(Op::Load(self), request)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum OpState {
    Busy,
    Failed(Error),
}

/// A typed result, decoded by the request that asked for it.
#[derive(Clone, Debug)]
pub enum Reply {
    Status(Status),
    Workers(Vec<WorkerEntry>),
    Profiles(Vec<ProfileRevision>),
    Profile(Box<ProfileRevision>),
    Diff(DiffReport),
    Import(Box<ImportResult>),
    Shader(Box<ShaderReport>),
    Catalog(Vec<CatalogProject>),
    Mods(Vec<ModEntry>),
    Job(Box<Job>),
    Jobs(Vec<Job>),
    Artifacts(Artifacts),
    Logs(Vec<AttemptLog>),
    Devices(Vec<PeerRecord>),
    Discovery(Discovery),
    Pairing(PairingSession),
    Identity(String),
    Device(Box<PeerRecord>),
    Approvals(Vec<Approval>),
    Approval(Box<Approval>),
    Cache(CacheInfo),
    Settings(Box<Settings>),
    Support(String),
    Done,
}

impl Reply {
    pub fn decode(request: &Request, value: Value) -> Result<Self> {
        fn read<T: DeserializeOwned>(value: Value) -> Result<T> {
            serde_json::from_value(value).map_err(|_| {
                Error::new(
                    frameport_core::ErrorCode::ProtocolMismatch,
                    frameport_core::Stage::Request,
                    "The service sent a response this app cannot read.",
                )
            })
        }
        use Request as R;
        Ok(match request {
            R::Status | R::QueuePause | R::QueueResume => Self::Status(read(value)?),
            R::WorkersList => Self::Workers(read(value)?),
            R::ProfilesList => Self::Profiles(read(value)?),
            R::ProfilesGet { .. } | R::ProfilesSave { .. } => Self::Profile(read(value)?),
            R::ProfilesDiff { .. } | R::ProfilesSync { .. } => Self::Diff(read(value)?),
            R::AssetsImport { .. } | R::CatalogResolvePack { .. } => Self::Import(read(value)?),
            R::ProfilesShader { .. } => Self::Shader(read(value)?),
            R::CatalogSearch { .. } => Self::Catalog(read(value)?),
            R::CatalogResolve { .. } => Self::Mods(read(value)?),
            R::JobsGet { .. } | R::JobsCancel { .. } | R::JobsRetry { .. } => Self::Job(read(value)?),
            R::JobsList(_) | R::BatchesRetryFailed { .. } => Self::Jobs(read(value)?),
            R::JobsFetch { .. } => Self::Artifacts(read(value)?),
            R::JobsLogs { .. } => Self::Logs(read(value)?),
            R::DevicesList => Self::Devices(read(value)?),
            R::DevicesDiscover => Self::Discovery(read(value)?),
            R::DevicesIdentity => Self::Identity(read(value)?),
            R::DevicesConnect { .. } => Self::Done,
            R::DevicesPairListen | R::DevicesInternetListen => Self::Pairing(read(value)?),
            R::DevicesPairConnect { .. } | R::DevicesSetPermissions { .. } => Self::Device(read(value)?),
            R::ApprovalsList { .. } => Self::Approvals(read(value)?),
            R::ApprovalsDecide { .. } => Self::Approval(read(value)?),
            R::CacheInfo | R::CacheEvict { .. } => Self::Cache(read(value)?),
            R::SettingsGet | R::SettingsSet(_) => Self::Settings(read(value)?),
            R::SupportPreview => Self::Support(read::<frameport_core::api::SupportBundle>(value)?.text),
            R::ProfilesDelete { .. }
            | R::DevicesPairCancel
            | R::DevicesRevoke { .. }
            | R::ServiceStop { .. } => Self::Done,
            // Not sent by this app.
            R::Capabilities | R::Validate(_) | R::Submit(_) | R::SubmitBatch(_) | R::Watch(_) => Self::Done,
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum UpdateState {
    #[default]
    NotChecked,
    Checking,
    /// Development builds have no update address.
    NotConfigured,
    Offline,
    UpToDate,
    Available(Offer),
    Downloading {
        offer: Offer,
        received: u64,
    },
    Ready(Offer),
    Installing(Offer),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Offer {
    pub version: String,
    pub size: u64,
    pub notes: Option<String>,
    /// Why this release waits for the user.
    pub hold: Option<String>,
}

#[derive(Debug)]
pub enum Msg {
    Watch(Update),
    /// The watch ended and needs the user or a new connection.
    WatchFailed(Error),
    Reply {
        op: Op,
        request: Request,
        result: Result<Reply>,
    },
    Report {
        job_id: JobId,
        result: Result<Box<RenderReport>>,
    },
    Update {
        state: UpdateState,
        last_check: Option<Timestamp>,
    },
    UpdateFailed(Error),
    /// The answers to `Change`, one for each and in the same order.
    SettingsEdited(Result<Box<Settings>>),
    ProfileEdited(Result<Box<ProfileRevision>>),
}

/// One change by the user. It is shown at once and then made to the newest
/// version in the service, so it keeps what the CLI or an agent changed.
#[derive(Clone)]
pub struct Edit<T>(Arc<dyn Fn(&mut T) + Send + Sync>);

impl<T> Edit<T> {
    pub fn new(change: impl Fn(&mut T) + Send + Sync + 'static) -> Self {
        Self(Arc::new(change))
    }
    pub fn apply(&self, to: &mut T) {
        (self.0)(to);
    }
}

impl<T> fmt::Debug for Edit<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Edit")
    }
}

#[derive(Clone, Debug)]
pub enum Change {
    Settings(Edit<Settings>),
    /// By name.
    Profile(String, Edit<ProfileSpec>),
}

#[derive(Clone, Debug)]
pub enum Effect {
    Call(Op, Request),
    Edit(Change),
    Notify(Notice),
    /// `shader_controls` changed and should survive a restart.
    Remember,
}

/// Tag of the notification about a downloaded update.
pub const UPDATE_NOTICE: &str = "update";

/// A system notification, if the settings allow it.
#[derive(Clone, Debug, PartialEq)]
pub struct Notice {
    pub tag: String,
    pub title: String,
    pub body: String,
}

#[derive(Clone, Debug)]
pub struct AppModel {
    pub connection: Connection,
    pub status: Option<Status>,
    /// Oldest first.
    pub jobs: Vec<Job>,
    pub paused: bool,
    pub workers: Vec<WorkerEntry>,
    pub profiles: Vec<ProfileRevision>,
    pub devices: Vec<PeerRecord>,
    pub approvals: Vec<Approval>,
    pub discovery: Option<Discovery>,
    pub pairing: Option<PairingSession>,
    pub public_id: Option<String>,
    /// The device that paired most recently in this session.
    pub paired: Option<PeerId>,
    pub cache: Option<CacheInfo>,
    pub settings: Option<Settings>,
    pub support: Option<String>,
    pub logs: HashMap<JobId, Vec<AttemptLog>>,
    pub reports: HashMap<JobId, RenderReport>,
    pub copies: HashMap<JobId, Artifacts>,
    pub search: Option<SearchResults>,
    /// The newest report per profile and worker name.
    pub diffs: BTreeMap<(String, String), DiffReport>,
    /// Imports of this session, oldest first.
    pub imported: Vec<(ImportKind, ImportResult)>,
    pub shader_controls: BTreeMap<String, ShaderControls>,
    /// Entries of the last settings file that its profile could not use.
    pub unused_settings: Option<(String, Vec<String>)>,
    pub updates: UpdateState,
    pub last_update_check: Option<Timestamp>,
    /// Failures since the history was last opened.
    pub unseen_failures: HashSet<JobId>,
    ops: HashMap<Op, OpState>,
    /// Shown already, but not answered by the service yet. Oldest first.
    settings_edits: VecDeque<Edit<Settings>>,
    profile_edits: VecDeque<(String, Edit<ProfileSpec>)>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SearchResults {
    pub query: String,
    pub kind: ImportKind,
    pub minecraft: String,
    pub projects: Vec<CatalogProject>,
}

impl Default for AppModel {
    fn default() -> Self {
        Self {
            connection: Connection::Connecting,
            status: None,
            jobs: Vec::new(),
            paused: false,
            workers: Vec::new(),
            profiles: Vec::new(),
            devices: Vec::new(),
            approvals: Vec::new(),
            discovery: None,
            pairing: None,
            public_id: None,
            paired: None,
            cache: None,
            settings: None,
            support: None,
            logs: HashMap::new(),
            reports: HashMap::new(),
            copies: HashMap::new(),
            search: None,
            diffs: BTreeMap::new(),
            imported: Vec::new(),
            shader_controls: BTreeMap::new(),
            unused_settings: None,
            updates: UpdateState::default(),
            last_update_check: None,
            unseen_failures: HashSet::new(),
            ops: HashMap::new(),
            settings_edits: VecDeque::new(),
            profile_edits: VecDeque::new(),
        }
    }
}

/// Shots of one batch, or of no batch, that belong on one progress line.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tally {
    pub total: usize,
    pub completed: usize,
    pub failed: usize,
    pub cancelled: usize,
}

impl AppModel {
    pub fn op(&self, op: &Op) -> Option<&OpState> {
        self.ops.get(op)
    }
    pub fn is_busy(&self, op: &Op) -> bool {
        matches!(self.op(op), Some(OpState::Busy))
    }
    #[cfg(test)]
    pub fn failure(&self, op: &Op) -> Option<&Error> {
        match self.op(op) {
            Some(OpState::Failed(error)) => Some(error),
            _ => None,
        }
    }
    pub fn begin(&mut self, op: Op) {
        self.ops.insert(op, OpState::Busy);
    }
    pub fn fail(&mut self, op: Op, error: Error) {
        self.ops.insert(op, OpState::Failed(error));
    }
    pub fn clear(&mut self, op: &Op) {
        self.ops.remove(op);
    }

    pub fn is_online(&self) -> bool {
        self.connection == Connection::Online
    }
    pub fn job(&self, id: &JobId) -> Option<&Job> {
        self.jobs.iter().find(|j| j.id == *id)
    }
    pub fn active(&self) -> impl Iterator<Item = &Job> {
        self.jobs.iter().filter(|j| j.state.is_active())
    }
    /// Not started yet, in the order they will run.
    pub fn waiting(&self) -> impl Iterator<Item = &Job> {
        self.jobs.iter().filter(|j| !j.state.is_active() && !j.state.is_terminal())
    }
    /// Newest first.
    pub fn finished(&self) -> Vec<&Job> {
        let mut jobs: Vec<_> = self.jobs.iter().filter(|j| j.state.is_terminal()).collect();
        jobs.sort_by(|a, b| b.finished_at.cmp(&a.finished_at).then_with(|| b.cursor.cmp(&a.cursor)));
        jobs
    }
    /// Renders this service runs for another computer. They are not in its queue.
    pub fn hosted(&self) -> usize {
        self.status.as_ref().map_or(0, |s| s.hosted as usize)
    }
    pub fn tally(&self, batch: &BatchId) -> Tally {
        let mut tally = Tally::default();
        for job in self.jobs.iter().filter(|j| j.batch_id.as_ref() == Some(batch)) {
            tally.total += 1;
            match job.state {
                JobState::Completed => tally.completed += 1,
                JobState::Failed => tally.failed += 1,
                JobState::Cancelled => tally.cancelled += 1,
                _ => {}
            }
        }
        tally
    }
    pub fn profile(&self, name: &str) -> Option<&ProfileRevision> {
        self.profiles.iter().find(|p| p.spec.name == name)
    }
    pub fn profile_label(&self, revision: &frameport_core::Digest) -> Option<String> {
        self.profiles
            .iter()
            .find(|p| p.digest == *revision)
            .map(|p| format!("{} revision {}", p.spec.name, p.number))
    }

    /// The one state that the tray and the sidebar show.
    pub fn overall(&self) -> OverallState {
        if !self.is_online() {
            return OverallState::Offline;
        }
        let reported = self.status.as_ref().is_some_and(|s| !s.problems.is_empty());
        if !self.approvals.is_empty() || reported {
            return OverallState::Attention;
        }
        if self.paused {
            return OverallState::Paused;
        }
        if self.active().next().is_some() || self.hosted() > 0 {
            return OverallState::Active;
        }
        if self.unseen_failures.is_empty() { OverallState::Ready } else { OverallState::Attention }
    }

    pub fn apply(&mut self, msg: Msg) -> Vec<Effect> {
        let mut effects = self.applied(msg);
        effects.extend(self.missing_controls());
        effects
    }

    /// Asks once for each shader pack that this app knows nothing about. A mod
    /// that patches a pack makes it another one.
    fn missing_controls(&self) -> Vec<Effect> {
        let mut wanted = BTreeMap::new();
        for spec in self.profiles.iter().map(|p| &p.spec) {
            let Some(key) = profile_edit::shader_key(spec) else { continue };
            if self.shader_controls.contains_key(&key) || self.op(&Op::Shader(key.clone())).is_some() {
                continue;
            }
            // The service may not have the files of an edit yet.
            if self.profile_edits.iter().all(|(name, _)| *name != spec.name) {
                wanted.insert(key, spec);
            }
        }
        let load = |(key, spec): (String, &ProfileSpec)| {
            let request = Request::ProfilesShader { spec: Box::new(spec.clone()), settings: None };
            Effect::Call(Op::Shader(key), request)
        };
        wanted.into_iter().map(load).collect()
    }

    fn applied(&mut self, msg: Msg) -> Vec<Effect> {
        match msg {
            Msg::Watch(update) => self.watched(update),
            Msg::WatchFailed(error) => {
                self.connection = Connection::Offline { error, final_: true };
                Vec::new()
            }
            Msg::Reply { op, request, result } => match result {
                Ok(reply) => {
                    self.ops.remove(&op);
                    self.replied(op, request, reply)
                }
                Err(error) => self.refused(op, error),
            },
            Msg::Report { job_id, result } => {
                let op = Op::Report(job_id.clone());
                match result {
                    Ok(report) => {
                        self.ops.remove(&op);
                        self.reports.insert(job_id, *report);
                    }
                    Err(error) => self.fail(op, error),
                }
                Vec::new()
            }
            Msg::Update { state, last_check } => {
                self.ops.remove(&Op::Update);
                let was_ready = matches!(self.updates, UpdateState::Ready(_));
                self.updates = state;
                if last_check.is_some() {
                    self.last_update_check = last_check;
                }
                match &self.updates {
                    UpdateState::Ready(offer) if !was_ready => vec![Effect::Notify(Notice {
                        tag: UPDATE_NOTICE.into(),
                        title: format!("Frameport {} is ready", offer.version),
                        body: "Open the settings to install it and restart.".into(),
                    })],
                    _ => Vec::new(),
                }
            }
            Msg::SettingsEdited(result) => {
                self.settings_edits.pop_front();
                match result {
                    Ok(settings) => {
                        self.edited(Op::SaveSettings, self.settings_edits.is_empty());
                        self.put_settings(*settings);
                        [Topic::Status, Topic::Cache, Topic::Workers].map(Topic::load).to_vec()
                    }
                    Err(error) => self.refused(Op::SaveSettings, error),
                }
            }
            Msg::ProfileEdited(result) => {
                self.profile_edits.pop_front();
                match result {
                    Ok(revision) => {
                        self.edited(Op::SaveProfile, self.profile_edits.is_empty());
                        self.put_profile(*revision);
                        Vec::new()
                    }
                    Err(error) => self.refused(Op::SaveProfile, error),
                }
            }
            Msg::UpdateFailed(error) => {
                self.updates = match std::mem::take(&mut self.updates) {
                    UpdateState::Downloading { offer, .. } => UpdateState::Available(offer),
                    UpdateState::Installing(offer) => UpdateState::Ready(offer),
                    UpdateState::Checking => UpdateState::NotChecked,
                    other => other,
                };
                self.fail(Op::Update, error);
                Vec::new()
            }
        }
    }

    fn watched(&mut self, update: Update) -> Vec<Effect> {
        match update {
            Update::Snapshot(snapshot) => {
                self.connection = Connection::Online;
                self.ops.retain(|op, _| !matches!(op, Op::Shader(_)));
                self.jobs = snapshot.jobs;
                self.sort_jobs();
                self.unseen_failures.retain(|id| self.jobs.iter().any(|j| j.id == *id));
                Topic::ALL.map(Topic::load).to_vec()
            }
            Update::Reconnected => {
                self.connection = Connection::Online;
                // Only jobs are journaled. The rest may have changed unseen.
                Topic::ALL.map(Topic::load).to_vec()
            }
            Update::Disconnected(error) => {
                self.connection = Connection::Offline { error, final_: false };
                // A code shown by a service that is gone cannot be used.
                self.pairing = None;
                Vec::new()
            }
            Update::Event(event) => self.event(event),
        }
    }

    fn event(&mut self, event: Event) -> Vec<Effect> {
        let Event { cursor, at, body, .. } = event;
        let mut effects = Vec::new();
        if let Some(id) = body.job_id() {
            if !self.jobs.iter().any(|j| j.id == *id) {
                // Newly submitted. The reply is at least as new as this event.
                effects.push(Effect::Call(Op::LoadJob(id.clone()), Request::JobsGet { job_id: id.clone() }));
                effects.push(Topic::Status.load());
            } else if body.is_terminal() {
                effects.push(Topic::Status.load());
            }
        }
        match body {
            EventBody::JobState { job_id, attempt, state, .. } => {
                self.edit(&job_id, attempt, cursor, &at, |job| job.state = state);
                if state == JobState::Queued {
                    self.unseen_failures.remove(&job_id);
                }
            }
            EventBody::JobProgress { job_id, attempt, state, progress, .. } => {
                if let Some(job) = self.jobs.iter_mut().find(|j| j.id == job_id)
                    && job.attempt == attempt
                    && job.state == state
                {
                    job.progress = progress;
                }
            }
            EventBody::JobCompleted { job_id, attempt, artifacts, .. } => {
                self.edit(&job_id, attempt, cursor, &at, |job| {
                    job.state = JobState::Completed;
                    job.artifacts = Some(artifacts);
                    job.error = None;
                });
            }
            EventBody::JobFailed { job_id, attempt, error, .. } => {
                effects.push(Effect::Notify(Notice {
                    tag: format!("job:{job_id}"),
                    title: "Shot failed".into(),
                    body: match self.job(&job_id) {
                        Some(job) => format!("{}: {}", job.external_id, error.message),
                        None => error.message.clone(),
                    },
                }));
                self.unseen_failures.insert(job_id.clone());
                self.edit(&job_id, attempt, cursor, &at, |job| {
                    job.state = JobState::Failed;
                    job.error = Some(error);
                });
            }
            EventBody::JobCancelled { job_id, attempt, error, .. } => {
                self.edit(&job_id, attempt, cursor, &at, |job| {
                    job.state = JobState::Cancelled;
                    job.error = Some(error);
                });
            }
            EventBody::JobAssigned { job_id, attempt, worker, .. } => {
                self.edit(&job_id, attempt, cursor, &at, |job| job.worker = worker);
            }
            EventBody::BatchFinished { batch_id, summary } => {
                let mut body = format!("{} of {} shots are ready", summary.completed.len(), summary.total);
                for (n, what) in [(summary.failed.len(), "failed"), (summary.cancelled.len(), "cancelled")] {
                    if n > 0 {
                        body.push_str(&format!(", {n} {what}"));
                    }
                }
                effects.push(Effect::Notify(Notice {
                    tag: format!("batch:{batch_id}"),
                    title: "Batch finished".into(),
                    body: body + ".",
                }));
            }
            EventBody::QueueChanged { paused } => {
                self.paused = paused;
                effects.push(Topic::Status.load());
            }
            EventBody::HostedChanged { hosted } => {
                if let Some(status) = &mut self.status {
                    status.hosted = hosted;
                }
                effects.push(Topic::Status.load());
            }
            EventBody::WorkerConnection { peer_id, connected } => {
                for device in self.devices.iter_mut().filter(|d| d.id == peer_id) {
                    device.connected = connected;
                }
                effects.extend([Topic::Workers, Topic::Devices, Topic::Status].map(Topic::load));
            }
            EventBody::DeviceJoined { .. } | EventBody::DeviceRemoved { .. } => {
                effects.extend([Topic::Workers, Topic::Devices, Topic::Status].map(Topic::load));
            }
            EventBody::DevicePaired { peer_id, .. } => {
                self.pairing = None;
                self.paired = Some(peer_id);
                effects.extend([Topic::Workers, Topic::Devices, Topic::Status].map(Topic::load));
            }
            EventBody::ApprovalRequested { approval_id, label } => {
                effects.push(Effect::Notify(Notice {
                    tag: format!("approval:{approval_id}"),
                    title: "Approval needed".into(),
                    body: format!("{label} waits for your decision."),
                }));
                effects.extend([Topic::Approvals, Topic::Status].map(Topic::load));
            }
            EventBody::ApprovalDecided { approval_id, .. } => {
                self.approvals.retain(|a| a.id != approval_id);
                effects.push(Topic::Status.load());
            }
        }
        effects
    }

    /// Applies a journaled event to its job. Replies can overtake events, so
    /// anything older than the job is ignored.
    fn edit(
        &mut self,
        id: &JobId,
        attempt: u32,
        cursor: Cursor,
        at: &Timestamp,
        change: impl FnOnce(&mut Job),
    ) {
        let Some(job) = self.jobs.iter_mut().find(|j| j.id == *id) else { return };
        if cursor <= job.cursor {
            return;
        }
        if attempt != job.attempt {
            job.attempt = attempt;
            job.progress = Progress::default();
            job.started_at = None;
            job.finished_at = None;
            job.error = None;
            job.artifacts = None;
            if job.pool {
                // A new attempt of a pool job waits for any worker again.
                job.worker = frameport_core::job::WorkerTarget::Pool;
            }
            self.logs.remove(id);
            self.reports.remove(id);
        }
        change(job);
        if job.state.is_active() && job.started_at.is_none() {
            job.started_at = Some(at.clone());
        }
        if job.state.is_terminal() {
            job.finished_at = Some(at.clone());
        }
        job.updated_at = at.clone();
        job.cursor = cursor;
    }

    fn put_job(&mut self, job: Job) {
        match self.jobs.iter_mut().find(|j| j.id == job.id) {
            Some(known) if known.cursor > job.cursor => {}
            Some(known) => *known = job,
            None => {
                self.jobs.push(job);
                self.sort_jobs();
            }
        }
    }

    fn sort_jobs(&mut self) {
        self.jobs.sort_by(|a, b| {
            (&a.created_at, &a.batch_id, a.batch_index).cmp(&(&b.created_at, &b.batch_id, b.batch_index))
        });
    }

    /// Shows the edit at once. `None` if nothing changed.
    pub fn edit_settings(&mut self, edit: Edit<Settings>) -> Option<Effect> {
        let settings = self.settings.as_mut()?;
        let before = settings.clone();
        edit.apply(settings);
        if *settings == before {
            return None;
        }
        self.settings_edits.push_back(edit.clone());
        self.begin(Op::SaveSettings);
        Some(Effect::Edit(Change::Settings(edit)))
    }

    /// Shows the edit at once. `None` if nothing changed.
    pub fn edit_profile(&mut self, name: &str, edit: Edit<ProfileSpec>) -> Option<Effect> {
        let known = self.profiles.iter_mut().find(|p| p.spec.name == name)?;
        let before = known.spec.clone();
        edit.apply(&mut known.spec);
        if known.spec == before {
            return None;
        }
        self.profile_edits.push_back((name.to_owned(), edit.clone()));
        self.begin(Op::SaveProfile);
        Some(Effect::Edit(Change::Profile(name.to_owned(), edit)))
    }

    fn edited(&mut self, op: Op, all: bool) {
        if all {
            self.ops.remove(&op);
        }
    }

    /// What the service has, with the edits that are still on their way.
    fn put_settings(&mut self, mut settings: Settings) {
        self.settings_edits.iter().for_each(|edit| edit.apply(&mut settings));
        self.settings = Some(settings);
    }

    fn put_profile(&mut self, mut revision: ProfileRevision) {
        // Earlier reports describe an older revision.
        self.diffs.retain(|(profile, _), _| *profile != revision.spec.name);
        self.edit_again(&mut revision);
        match self.profiles.iter_mut().find(|p| p.profile_id == revision.profile_id) {
            Some(known) => *known = revision,
            None => self.profiles.push(revision),
        }
        self.profiles.sort_by(|a, b| a.spec.name.cmp(&b.spec.name));
    }

    fn edit_again(&self, revision: &mut ProfileRevision) {
        for (name, edit) in &self.profile_edits {
            if *name == revision.spec.name {
                edit.apply(&mut revision.spec);
            }
        }
    }

    fn replied(&mut self, op: Op, request: Request, reply: Reply) -> Vec<Effect> {
        match (reply, request) {
            (Reply::Status(status), _) => {
                self.paused = status.queue_paused;
                self.status = Some(status);
            }
            (Reply::Workers(workers), _) => self.workers = workers,
            (Reply::Profiles(mut profiles), _) => {
                profiles.iter_mut().for_each(|p| self.edit_again(p));
                self.profiles = profiles;
                self.profiles.sort_by(|a, b| a.spec.name.cmp(&b.spec.name));
            }
            (Reply::Profile(revision), _) => self.put_profile(*revision),
            (
                Reply::Diff(report),
                Request::ProfilesDiff { profile, worker } | Request::ProfilesSync { profile, worker },
            ) => {
                self.diffs.insert((profile, worker), report);
                if op == Op::Sync {
                    return [Topic::Approvals, Topic::Cache].map(Topic::load).to_vec();
                }
            }
            (Reply::Import(import), Request::AssetsImport { kind, .. }) => {
                let mut effects = vec![Topic::Cache.load()];
                if let Op::Import(Some(profile)) = &op {
                    let import = import.clone();
                    let edit = Edit::new(move |spec: &mut ProfileSpec| {
                        *spec = profile_edit::with_import(spec.clone(), kind, &import);
                    });
                    effects.extend(self.edit_profile(profile, edit));
                }
                if let ImportResult::Pack { content, options, presets, .. } = &*import
                    && kind == ImportKind::Shader
                {
                    let (options, presets) = (options.clone(), presets.clone());
                    let controls = ShaderControls { options, presets, ..Default::default() };
                    self.shader_controls.insert(profile_edit::pack_key(content), controls);
                    effects.push(Effect::Remember);
                }
                self.imported.push((kind, *import));
                return effects;
            }
            (Reply::Shader(report), Request::ProfilesShader { spec, .. }) => {
                let ShaderReport { patched_by, options, presets, warnings, settings, .. } = *report;
                let mut effects = Vec::new();
                if let Some(key) = profile_edit::shader_key(&spec) {
                    let controls = ShaderControls { options, presets, patched_by, warnings };
                    self.shader_controls.insert(key, controls);
                    effects.push(Effect::Remember);
                }
                if let (Op::ShaderSettings(profile), Some(found)) = (&op, settings) {
                    self.unused_settings = Some((profile.clone(), found.unknown));
                    let content = spec.shader.map(|s| s.content);
                    let edit = Edit::new(move |spec: &mut ProfileSpec| {
                        let same = spec.shader.as_mut().filter(|s| Some(&s.content) == content.as_ref());
                        if let Some(shader) = same {
                            shader.preset = None;
                            shader.options = found.values.clone();
                        }
                    });
                    effects.extend(self.edit_profile(profile, edit));
                }
                return effects;
            }
            (Reply::Catalog(projects), Request::CatalogSearch { query, kind, minecraft }) => {
                self.search = Some(SearchResults { query, kind, minecraft, projects });
            }
            (Reply::Mods(mods), _) => {
                if let Op::AddMod { profile, .. } = &op {
                    let edit = Edit::new(move |spec: &mut ProfileSpec| {
                        *spec = profile_edit::with_mods(spec.clone(), mods.clone());
                    });
                    return self
                        .edit_profile(profile, edit)
                        .into_iter()
                        .chain([Topic::Cache.load()])
                        .collect();
                }
            }
            (Reply::Job(job), _) => self.put_job(*job),
            (Reply::Jobs(jobs), _) => jobs.into_iter().for_each(|job| self.put_job(job)),
            (Reply::Artifacts(artifacts), Request::JobsFetch { job_id, .. }) => {
                self.copies.insert(job_id, artifacts);
            }
            (Reply::Logs(logs), Request::JobsLogs { job_id, .. }) => {
                self.logs.insert(job_id, logs);
            }
            (Reply::Devices(devices), _) => {
                // The event about a used code may have been missed. A new device says the same.
                let joined = devices.iter().find(|d| !self.devices.iter().any(|known| known.id == d.id));
                if self.pairing.is_some()
                    && let Some(device) = joined
                {
                    self.paired = Some(device.id.clone());
                    self.pairing = None;
                }
                self.devices = devices;
            }
            (Reply::Discovery(discovery), _) => self.discovery = Some(discovery),
            (Reply::Identity(id), _) => self.public_id = Some(id),
            (Reply::Pairing(session), _) => {
                self.paired = None;
                self.pairing = Some(session);
            }
            (Reply::Device(device), request) => {
                if matches!(request, Request::DevicesPairConnect { .. }) {
                    self.paired = Some(device.id.clone());
                }
                match self.devices.iter_mut().find(|d| d.id == device.id) {
                    Some(known) => *known = *device,
                    None => self.devices.push(*device),
                }
                return vec![Topic::Workers.load()];
            }
            (Reply::Approvals(approvals), _) => {
                self.approvals = approvals.into_iter().filter(|a| a.granted.is_none()).collect();
            }
            (Reply::Approval(approval), _) => {
                self.approvals.retain(|a| a.id != approval.id);
                return vec![Topic::Status.load()];
            }
            (Reply::Cache(cache), _) => self.cache = Some(cache),
            (Reply::Settings(settings), _) => self.put_settings(*settings),
            (Reply::Support(text), _) => self.support = Some(text),
            (Reply::Done, Request::ProfilesDelete { profile_id }) => {
                self.profiles.retain(|p| p.profile_id != profile_id);
            }
            (Reply::Done, Request::DevicesPairCancel) => self.pairing = None,
            (Reply::Done, Request::DevicesRevoke { .. }) => {
                return [Topic::Devices, Topic::Workers].map(Topic::load).to_vec();
            }
            _ => {}
        }
        Vec::new()
    }

    fn refused(&mut self, op: Op, error: Error) -> Vec<Effect> {
        match op {
            // Jobs that belong to another computer cannot be looked up here.
            Op::LoadJob(_) => {
                self.ops.remove(&op);
                Vec::new()
            }
            // The optimistic edit did not stick.
            Op::SaveSettings => {
                self.fail(op, error);
                vec![Topic::Settings.load()]
            }
            Op::SaveProfile => {
                self.fail(op, error);
                vec![Topic::Profiles.load()]
            }
            op => {
                self.fail(op, error);
                Vec::new()
            }
        }
    }
}

#[cfg(test)]
#[path = "model_tests.rs"]
mod tests;
