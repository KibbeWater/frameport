//! Synthetic data for `--demo`: every screen without a service, a game or a
//! second computer. Nothing is written to disk.

use crate::{
    format::now_ms,
    local::LocalState,
    profile_edit::{EUPHORIA_ID, EUPHORIA_PROJECT, Preset, ShaderControls, pack_key, with_import, with_mods},
};
use async_trait::async_trait;
use frameport_core::{
    Digest, Error, ErrorCode, JobId, PEER_PROTOCOL_MIN, PEER_PROTOCOL_VERSION, PeerId, Result, Stage,
    Timestamp,
    api::{
        AttemptLog, CacheInfo, CatalogProject, Discovery, Hardware, ImportKind, ImportResult, PairingSession,
        Request, Settings, ShaderOption, ShaderReport, SpareGame, Status, SupportBundle, WatchRequest,
        WatchSnapshot, WorkerEntry,
    },
    event::{BatchSummary, EventBody},
    job::{Artifacts, Job, JobState, Progress, RenderReport, WorkerTarget},
    peer::{
        Approval, DiscoveredPeer, Grant, PeerRecord, Permission, Permissions, RendererInfo, Roles, WorkerInfo,
    },
    profile::{
        ApprovalNeed, AssetRef, ContentSource, DiffReport, MissingAsset, ModEntry, PackContent,
        ProfileRevision, ProfileSpec, RestartNeed,
    },
};
use frameport_ipc::{Handler, WatchEvents, testing::FakeHandler};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

const MB: u64 = 1_000_000;
const STUDIO: &str = "peer_studio";

fn ago(minutes: i64) -> Timestamp {
    Timestamp::from_unix_millis(now_ms() - minutes * 60_000)
}

fn asset(filename: &str, size: u64, source: ContentSource) -> AssetRef {
    AssetRef { digest: Digest::of(filename.as_bytes()), size, filename: filename.into(), source }
}

fn local(filename: &str, size: u64) -> AssetRef {
    asset(filename, size, ContentSource::Local { label: filename.into() })
}

fn module(id: &str, version: &str, size: u64) -> ModEntry {
    let source = ContentSource::Modrinth { project_id: id.into(), version_id: version.into() };
    ModEntry {
        id: id.into(),
        version: version.into(),
        enabled: true,
        asset: asset(&format!("{id}-{version}.jar"), size, source),
    }
}

fn shader_import() -> ImportResult {
    let option = |name: &str, label: &str, screen: &str, default: &str, values: &[&str]| ShaderOption {
        name: name.into(),
        label: Some(label.into()),
        default: default.into(),
        values: values.iter().map(|v| v.to_string()).collect(),
        screen: Some(screen.into()),
    };
    ImportResult::Pack {
        content: PackContent::Zip { asset: local("Example Shaders 4.zip", 3 * MB) },
        options: vec![
            option("SHADOW_QUALITY", "Shadow quality", "Lighting", "2", &["0", "1", "2", "3"]),
            option("VOLUMETRIC_LIGHT", "Volumetric light", "Lighting", "true", &["true", "false"]),
            option("BLOOM", "Bloom", "Post-processing", "true", &["true", "false"]),
            option("MOTION_BLUR", "Motion blur", "Post-processing", "false", &["true", "false"]),
            option("WATER_STYLE", "Water style", "World", "1", &["1", "2", "3"]),
        ],
        presets: ["LOW", "MEDIUM", "HIGH", "ULTRA"].map(String::from).to_vec(),
        warnings: vec![],
    }
}

pub fn local_state() -> LocalState {
    let ImportResult::Pack { content, options, presets, .. } = shader_import() else {
        return LocalState::default();
    };
    let controls = [(pack_key(&content), ShaderControls { options, presets, ..Default::default() })];
    LocalState { onboarded: false, shader_controls: controls.into() }
}

fn revision(spec: ProfileSpec, number: u32, created_at: Timestamp) -> ProfileRevision {
    ProfileRevision {
        profile_id: format!("prof_{}", spec.name).as_str().into(),
        number,
        digest: spec.digest(),
        created_at,
        spec,
    }
}

pub fn profiles() -> Vec<ProfileRevision> {
    let mods = || {
        vec![
            module("fabric-api", "0.160.0", 2 * MB),
            module("flashback", "0.41.6", 8 * MB),
            module("sodium", "0.9.2", MB),
            module("iris", "1.11.6", 3 * MB),
        ]
    };
    let mut cinematic = with_mods(Preset::Cinematic.spec("cinematic".into()), mods());
    cinematic = with_import(cinematic, ImportKind::Shader, &shader_import());
    if let Some(shader) = &mut cinematic.shader {
        shader.preset = Some("HIGH".into());
        shader.options.insert("SHADOW_QUALITY".into(), "3".into());
    }
    for (name, size) in [("Soft Leaves.zip", 24 * MB), ("Clear Glass.zip", 2 * MB)] {
        let pack = ImportResult::Pack {
            content: PackContent::Zip { asset: local(name, size) },
            options: vec![],
            presets: vec![],
            warnings: vec![],
        };
        cinematic = with_import(cinematic, ImportKind::ResourcePack, &pack);
    }
    let mut preview = with_mods(Preset::Preview.spec("preview".into()), mods());
    preview.mods[3].enabled = false;
    vec![revision(cinematic, 4, ago(190)), revision(preview, 2, ago(3000))]
}

pub fn devices() -> Vec<PeerRecord> {
    let device = |id: &str, name: &str, connected, last: i64, roles, permissions| PeerRecord {
        id: id.into(),
        name: name.into(),
        paired_at: ago(20_000),
        last_seen: Some(ago(last)),
        addresses: vec!["192.0.2.10:47800".into()],
        permissions,
        revoked: false,
        connected,
        roles,
        revoked_at: None,
        introduced_by: None,
    };
    let mut trusted = Permissions::default();
    trusted.0.insert(Permission::InstallMods, Grant::Allow);
    vec![
        device(
            STUDIO,
            "Studio PC",
            true,
            0,
            Roles { controller: false, worker: true },
            Permissions::default(),
        ),
        device(
            "peer_laptop",
            "Travel laptop",
            false,
            2900,
            Roles { controller: true, worker: false },
            trusted,
        ),
    ]
}

pub fn approvals() -> Vec<Approval> {
    let module = module("lithium", "0.21.0", MB);
    vec![Approval {
        id: "appr_1".into(),
        peer_id: Some("peer_laptop".into()),
        permission: Permission::InstallMods,
        digest: module.asset.digest,
        label: module.asset.filename,
        version: module.version,
        source: module.asset.source,
        requested_at: ago(4),
        granted: None,
    }]
}

fn workers() -> Vec<WorkerEntry> {
    let renderer = |id: &str, version: &str, encoders: &[&str]| RendererInfo {
        id: id.into(),
        version: version.into(),
        available: true,
        problems: vec![],
        encoders: encoders.iter().map(|e| e.to_string()).collect(),
        extensions: Default::default(),
        max_width: 16384,
        max_height: 16384,
        reports_frames: true,
    };
    let worker = |target, name: &str, platform: &str, renderer, free| WorkerEntry {
        target,
        name: name.into(),
        connected: true,
        info: Some(WorkerInfo {
            app_version: env!("CARGO_PKG_VERSION").into(),
            protocol_min: PEER_PROTOCOL_MIN,
            protocol_max: PEER_PROTOCOL_VERSION,
            platform: platform.into(),
            renderers: vec![renderer],
            free_bytes: free,
            accepting_jobs: true,
            unavailable_reason: None,
            permissions: Permissions::default(),
        }),
    };
    vec![
        worker(
            WorkerTarget::Local,
            "local",
            "macos-arm64",
            renderer("minecraft.flashback", "0.41.6", &["h264_videotoolbox"]),
            212_000 * MB,
        ),
        worker(
            WorkerTarget::Peer(STUDIO.into()),
            "Studio PC",
            "windows-x64",
            renderer("minecraft.flashback", "0.41.6", &["libx264", "h264_nvenc"]),
            840_000 * MB,
        ),
    ]
}

/// One batch in progress, a few waiting shots and a varied history.
pub fn jobs() -> Vec<Job> {
    let revision = profiles()[0].digest.clone();
    let job = |id: &str, name: &str, state: JobState, minutes: i64| Job {
        id: format!("job_{id}").as_str().into(),
        external_id: name.into(),
        project: "harbour-film".into(),
        profile_revision: revision.clone(),
        worker: WorkerTarget::Peer(STUDIO.into()),
        created_at: ago(minutes),
        updated_at: ago(minutes),
        ..frameport_ipc::testing::job(id, state)
    };
    let finished = |mut job: Job, started: i64, ended: i64| {
        job.started_at = Some(ago(started));
        job.finished_at = Some(ago(ended));
        if job.state == JobState::Completed {
            job.artifacts = Some(artifacts(&job));
        }
        job
    };
    let batch = |mut job: Job, index| {
        job.batch_id = Some("batch_harbour".into());
        job.batch_index = index;
        job
    };

    let mut failed = finished(job("0", "ferry-night-take-02", JobState::Failed, 95), 92, 88);
    failed.error = Some(Error::new(
        ErrorCode::RendererCrashed,
        Stage::Render,
        "Minecraft stopped while it was exporting frame 412. No video was kept.",
    ));
    failed.attempt = 2;
    let mut cancelled = finished(job("1", "ferry-day-take-01", JobState::Cancelled, 130), 128, 126);
    cancelled.error =
        Some(Error::new(ErrorCode::Cancelled, Stage::Render, "The shot was cancelled on this computer."));

    let mut active = batch(job("4", "harbour-crane-take-03", JobState::Rendering, 14), 2);
    active.started_at = Some(ago(2));
    active.progress = Progress {
        bytes_sent: 186 * MB,
        bytes_to_send: 186 * MB,
        frames_done: Some(338),
        frames_total: Some(900),
        render_fps: Some(21.4),
        eta_seconds: Some(26.3),
        ..Progress::default()
    };
    let mut elsewhere = job("7", "title-card-preview", JobState::Queued, 9);
    elsewhere.worker = WorkerTarget::Local;
    vec![
        cancelled,
        failed,
        finished(batch(job("2", "harbour-wide-take-04", JobState::Completed, 14), 0), 14, 8),
        finished(batch(job("3", "harbour-dolly-take-01", JobState::Completed, 14), 1), 8, 2),
        active,
        batch(job("5", "harbour-pier-take-02", JobState::Queued, 14), 3),
        batch(job("6", "harbour-lighthouse-take-01", JobState::Queued, 14), 4),
        elsewhere,
    ]
}

fn artifacts(job: &Job) -> Artifacts {
    let base = if cfg!(windows) { "C:\\renders\\" } else { "/renders/" };
    Artifacts {
        video: format!("{base}{}.mp4", job.external_id),
        report: format!("{base}{}.report.json", job.external_id),
        log: None,
        files: Vec::new(),
    }
}

pub fn report(job: &Job) -> RenderReport {
    let preview = job.external_id.contains("dolly");
    serde_json::from_value(json!({
        "schema_version": 1,
        "job_id": job.id,
        "external_id": job.external_id,
        "attempt": job.attempt,
        "manifest": {
            "schema_version": 1,
            "external_id": job.external_id,
            "renderer": "minecraft.flashback",
            "profile": "cinematic",
            "inputs": { "replay": "harbour.zip", "editor_state": "harbour.json" },
            "settings": {
                "width": 1080, "height": 1920, "fps": 60.0, "start_tick": 200, "end_tick": 500, "audio": true
            },
            "output": { "filename": format!("{}.mp4", job.external_id), "format": "mp4" }
        },
        "profile_revision": job.profile_revision,
        "input_digest": job.input_digest,
        "renderer": "minecraft.flashback",
        "renderer_version": "0.41.6",
        "encoder": if preview { "h264_nvenc" } else { "libx264" },
        "media": {
            "info": {
                "bytes": 61_400_000, "digest": Digest::of(b"video"), "width": 1080, "height": 1920,
                "fps": 60.0, "duration_seconds": 15.0, "frames": 900, "video_codec": "h264",
                "audio": true, "decoded": true
            },
            "passed": true,
            "discrepancies": []
        },
        "substitutions": if preview {
            vec!["Encoder h264_nvenc was used because libx264 is not available."]
        } else {
            vec![]
        },
        "timing": {
            "queued_ms": 2100, "transfer_ms": 5400, "startup_ms": 41_000, "load_ms": 6100,
            "held_ms": 12_000, "warmup_ms": 3800, "export_ms": 276_000, "validation_ms": 1900,
            "return_ms": 6200, "total_ms": 354_500
        },
        "usage": {
            "gpu_percent": 96, "gpu_memory_peak_bytes": 6_120_000_000_u64, "gpu_memory_bytes": 8_589_934_592_u64,
            "cpu_percent": 31, "memory_peak_bytes": 21_400_000_000_u64, "memory_bytes": 34_359_738_368_u64
        }
    }))
    .expect("the demo report is valid")
}

pub fn reports() -> HashMap<JobId, RenderReport> {
    jobs().iter().filter(|j| j.state == JobState::Completed).map(|j| (j.id.clone(), report(j))).collect()
}

struct State {
    settings: Settings,
    profiles: Vec<ProfileRevision>,
    devices: Vec<PeerRecord>,
    approvals: Vec<Approval>,
    cache: CacheInfo,
    paused: bool,
}

pub struct DemoHandler {
    jobs: Arc<FakeHandler>,
    state: Mutex<State>,
}

fn value(reply: impl Serialize) -> Result<Value> {
    Ok(serde_json::to_value(reply).expect("demo replies serialize"))
}

impl DemoHandler {
    pub fn new() -> Arc<Self> {
        let fake = FakeHandler::new();
        jobs().into_iter().for_each(|job| fake.put_job(job));
        let settings = Settings {
            device_name: "Editing desk".into(),
            roles: Roles { controller: true, worker: true },
            ..Settings::default()
        };
        Arc::new(Self {
            jobs: fake,
            state: Mutex::new(State {
                cache: CacheInfo {
                    objects: 164,
                    bytes: 7_900 * MB,
                    pinned_bytes: 2_400 * MB,
                    limit_bytes: settings.cache_limit_bytes,
                },
                settings,
                profiles: profiles(),
                devices: devices(),
                approvals: approvals(),
                paused: false,
            }),
        })
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn job(&self, id: &JobId) -> Result<Job> {
        let job = self.jobs.call(Request::JobsGet { job_id: id.clone() }).await?;
        Ok(serde_json::from_value(job).expect("the demo job is valid"))
    }

    async fn all_jobs(&self) -> Vec<Job> {
        let jobs = self.jobs.call(Request::JobsList(Default::default())).await;
        jobs.ok().and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default()
    }

    async fn status(&self) -> Result<Status> {
        let status: Status =
            serde_json::from_value(self.jobs.call(Request::Status).await?).expect("the demo status is valid");
        let state = self.state();
        Ok(Status {
            roles: state.settings.roles,
            queue_paused: state.paused,
            pending_approvals: state.approvals.len() as u32,
            hardware: Some(Hardware {
                gpu: Some("Example graphics card".into()),
                gpu_memory_bytes: Some(8 << 30),
                memory_bytes: Some(32 << 30),
                spare_game: SpareGame::Automatic,
                advice: "8 GB of graphics memory has room for a second game with some shaders and sizes. \
                         Frameport measures each shot and decides."
                    .into(),
            }),
            ..status
        })
    }

    /// Moves the queue along until the app exits.
    pub async fn play(self: Arc<Self>) {
        const TICK: Duration = Duration::from_millis(500);
        loop {
            tokio::time::sleep(TICK).await;
            let jobs = self.all_jobs().await;
            if let Some(job) = jobs.iter().find(|j| j.state.is_active()) {
                self.advance(job).await;
            } else if !self.state().paused
                && let Some(job) = jobs.iter().find(|j| j.state == JobState::Queued)
            {
                self.enter(job, JobState::Transferring);
            }
        }
    }

    fn enter(&self, job: &Job, state: JobState) {
        self.jobs.push(EventBody::JobState {
            batch_id: job.batch_id.clone(),
            job_id: job.id.clone(),
            attempt: job.attempt,
            state,
        });
    }

    async fn advance(&self, job: &Job) {
        let mut p = job.progress.clone();
        let next = match job.state {
            JobState::Transferring => {
                p.bytes_to_send = 186 * MB;
                p.bytes_sent = (p.bytes_sent + 31 * MB).min(p.bytes_to_send);
                (p.bytes_sent == p.bytes_to_send).then_some(JobState::Preparing)
            }
            // These stages report nothing, so the bar stays indeterminate.
            JobState::Preparing => self.after(job, 3).then_some(JobState::Rendering),
            JobState::Validating => self.after(job, 2).then_some(JobState::Returning),
            JobState::Rendering => {
                let total = p.frames_total.unwrap_or(900);
                let done = (p.frames_done.unwrap_or(0) + 11).min(total);
                p = Progress {
                    frames_done: Some(done),
                    frames_total: Some(total),
                    render_fps: Some(21.4),
                    eta_seconds: Some((total - done) as f64 / 21.4),
                    ..p
                };
                (done == total).then_some(JobState::Validating)
            }
            _ => {
                p.bytes_to_receive = 61 * MB;
                p.bytes_received = (p.bytes_received + 15 * MB).min(p.bytes_to_receive);
                (p.bytes_received == p.bytes_to_receive).then_some(JobState::Completed)
            }
        };
        self.jobs.push(EventBody::JobProgress {
            batch_id: job.batch_id.clone(),
            job_id: job.id.clone(),
            attempt: job.attempt,
            state: job.state,
            progress: p,
        });
        match next {
            Some(JobState::Completed) => self.complete(job).await,
            Some(state) => self.enter(job, state),
            None => {}
        }
    }

    fn after(&self, job: &Job, seconds: i64) -> bool {
        job.updated_at.unix_millis().is_none_or(|at| now_ms() - at > seconds * 1000)
    }

    async fn complete(&self, job: &Job) {
        self.jobs.push(EventBody::JobCompleted {
            batch_id: job.batch_id.clone(),
            job_id: job.id.clone(),
            attempt: job.attempt,
            artifacts: artifacts(job),
        });
        self.finish_batch(job).await;
    }

    async fn finish_batch(&self, job: &Job) {
        let Some(batch_id) = &job.batch_id else { return };
        let jobs: Vec<_> =
            self.all_jobs().await.into_iter().filter(|j| j.batch_id.as_ref() == Some(batch_id)).collect();
        if jobs.iter().all(|j| j.state.is_terminal()) {
            let ids =
                |state| jobs.iter().filter(|j| j.state == state).map(|j| j.id.clone()).collect::<Vec<_>>();
            let summary = BatchSummary {
                total: jobs.len() as u32,
                completed: ids(JobState::Completed),
                failed: ids(JobState::Failed),
                cancelled: ids(JobState::Cancelled),
            };
            self.jobs.push(EventBody::BatchFinished { batch_id: batch_id.clone(), summary });
        }
    }

    async fn cancel(&self, id: &JobId) -> Result<Job> {
        let job = self.job(id).await?;
        self.jobs.push(EventBody::JobCancelled {
            batch_id: job.batch_id.clone(),
            job_id: id.clone(),
            attempt: job.attempt,
            error: Error::new(
                ErrorCode::Cancelled,
                Stage::Render,
                "The shot was cancelled on this computer.",
            ),
        });
        self.finish_batch(&job).await;
        self.job(id).await
    }

    async fn retry(&self, id: &JobId) -> Result<Job> {
        let mut job = self.job(id).await?;
        job.attempt += 1;
        job.state = JobState::Queued;
        job.progress = Progress::default();
        (job.error, job.artifacts, job.started_at, job.finished_at) = (None, None, None, None);
        self.jobs.put_job(job.clone());
        self.enter(&job, JobState::Queued);
        self.job(id).await
    }

    fn save_profile(&self, spec: ProfileSpec) -> ProfileRevision {
        let mut state = self.state();
        match state.profiles.iter_mut().find(|p| p.spec.name == spec.name) {
            Some(known) if known.spec == spec => known.clone(),
            Some(known) => {
                *known = revision(spec, known.number + 1, ago(0));
                known.clone()
            }
            None => {
                let new = revision(spec, 1, ago(0));
                state.profiles.push(new.clone());
                new
            }
        }
    }
}

fn diff(synced: bool) -> DiffReport {
    let missing = local("Clear Glass.zip", 2 * MB);
    let lithium = module("lithium", "0.21.0", MB);
    let base = DiffReport {
        ready: true,
        free_bytes: 840_000 * MB,
        required_bytes: 3_100 * MB,
        restart: RestartNeed::RestartClient,
        ..DiffReport::default()
    };
    if synced {
        return DiffReport { restart: RestartNeed::None, ..base };
    }
    DiffReport {
        ready: false,
        missing: vec![MissingAsset {
            digest: missing.digest,
            size: missing.size,
            label: missing.filename,
            source: missing.source,
        }],
        transfer_bytes: missing.size,
        approvals: vec![ApprovalNeed {
            permission: Permission::InstallMods,
            digest: lithium.asset.digest,
            label: lithium.asset.filename,
            version: lithium.version,
            source: lithium.asset.source,
        }],
        substitutions: vec!["Hardware encoding is not available. libx264 is used instead.".into()],
        ..base
    }
}

fn import(path: &str, kind: ImportKind) -> ImportResult {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    match (kind, shader_import()) {
        (ImportKind::Mod, _) => ImportResult::Mod {
            entry: ModEntry {
                id: name.trim_end_matches(".jar").to_lowercase(),
                version: "1.0.0".into(),
                enabled: true,
                asset: local(name, MB),
            },
            warnings: vec![],
        },
        (ImportKind::Shader, ImportResult::Pack { options, presets, .. }) => ImportResult::Pack {
            content: PackContent::Zip { asset: local(name, 3 * MB) },
            options,
            presets,
            warnings: vec![],
        },
        _ => ImportResult::Pack {
            content: PackContent::Zip { asset: local(name, 12 * MB) },
            options: vec![],
            presets: vec![],
            warnings: vec!["The pack was made for an older version of Minecraft.".into()],
        },
    }
}

/// The mod adds an option and a preset.
fn shader_report(spec: &ProfileSpec) -> Result<ShaderReport> {
    let ImportResult::Pack { mut options, mut presets, warnings, .. } = shader_import() else {
        return Err(Error::internal("The demo has no shader pack."));
    };
    let patcher = spec.mods.iter().find(|m| m.enabled && m.id == EUPHORIA_ID);
    if patcher.is_some() {
        options.push(ShaderOption {
            name: "AURORA_STYLE".into(),
            label: Some("Aurora style".into()),
            default: "0".into(),
            values: ["0", "1", "2"].map(String::from).to_vec(),
            screen: Some("Atmosphere".into()),
        });
        presets.push("EXTREME".into());
    }
    let patched_by = patcher.map(|m| format!("Euphoria Patches {}", m.version));
    Ok(ShaderReport {
        pack: "Example Shaders 4".into(),
        patched_by,
        options,
        presets,
        warnings,
        settings: None,
    })
}

fn catalog(query: &str) -> Vec<CatalogProject> {
    [
        (
            "lithium",
            "Lithium",
            "Speeds up game logic without changing behaviour.",
            "LGPL-3.0-only",
            71_000_000,
        ),
        ("sodium", "Sodium", "A faster renderer for Minecraft.", "PolyForm-Shield-1.0.0", 98_000_000),
        ("iris", "Iris Shaders", "Loads shader packs and works with Sodium.", "LGPL-3.0-only", 83_000_000),
    ]
    .into_iter()
    .filter(|(id, ..)| query.trim().is_empty() || id.contains(&query.trim().to_lowercase()))
    .map(|(id, title, description, license, downloads)| CatalogProject {
        project_id: id.into(),
        title: title.into(),
        description: description.into(),
        license: Some(license.into()),
        downloads,
    })
    .collect()
}

#[async_trait]
impl Handler for DemoHandler {
    async fn call(&self, request: Request) -> Result<Value> {
        use Request as R;
        match request {
            R::Status => value(self.status().await?),
            R::QueuePause | R::QueueResume => {
                let paused = matches!(request, R::QueuePause);
                self.state().paused = paused;
                self.jobs.push(EventBody::QueueChanged { paused });
                value(self.status().await?)
            }
            R::WorkersList => value(workers()),
            R::ProfilesList => value(&self.state().profiles),
            R::ProfilesGet { profile } => {
                let state = self.state();
                let known = state.profiles.iter().find(|p| p.spec.name == profile);
                value(known.ok_or_else(|| Error::not_found("The profile"))?)
            }
            R::ProfilesSave { spec } => value(self.save_profile(*spec)),
            R::ProfilesDelete { profile_id } => {
                self.state().profiles.retain(|p| p.profile_id != profile_id);
                value(json!({}))
            }
            R::ProfilesDiff { .. } => value(diff(false)),
            R::ProfilesSync { .. } => value(diff(true)),
            R::AssetsImport { path, kind } => value(import(&path, kind)),
            R::ProfilesShader { spec, .. } => value(shader_report(&spec)?),
            R::CatalogSearch { query, .. } => value(catalog(&query)),
            R::CatalogResolve { project_id, .. } if project_id == EUPHORIA_PROJECT => {
                value([module(EUPHORIA_ID, "1.0.0", MB)])
            }
            R::CatalogResolve { project_id, .. } => value([module(&project_id, "1.0.0", MB)]),
            R::JobsCancel { job_id } => value(self.cancel(&job_id).await?),
            R::JobsRetry { job_id } => value(self.retry(&job_id).await?),
            R::BatchesRetryFailed { batch_id } => {
                let mut retried = Vec::new();
                for job in self.all_jobs().await {
                    let ended = matches!(job.state, JobState::Failed | JobState::Cancelled);
                    if ended && job.batch_id.as_ref() == Some(&batch_id) {
                        retried.push(self.retry(&job.id).await?);
                    }
                }
                value(retried)
            }
            R::JobsFetch { job_id, .. } => value(artifacts(&self.job(&job_id).await?)),
            R::JobsLogs { job_id, .. } => {
                let job = self.job(&job_id).await?;
                value([AttemptLog {
                    attempt: job.attempt,
                    text: "[renderer] Loaded profile cinematic, revision 4\n\
                           [renderer] Opened harbour.zip, ticks 200 to 500\n\
                           [renderer] Exporting 900 frames with libx264\n"
                        .into(),
                    truncated: false,
                }])
            }
            R::DevicesList => value(&self.state().devices),
            R::DevicesDiscover => value(Discovery {
                peers: vec![DiscoveredPeer {
                    instance: "frameport-7f3a".into(),
                    addresses: vec!["192.0.2.24:47800".into()],
                    protocol_min: PEER_PROTOCOL_MIN,
                    protocol_max: PEER_PROTOCOL_VERSION,
                }],
                problems: vec![],
            }),
            R::DevicesIdentity => value("peer_demo"),
            R::DevicesConnect { .. } => value(json!({})),
            R::DevicesInternetListen | R::DevicesPairListen => value(PairingSession {
                code: "482-913-057".into(),
                expires_at: Timestamp::from_unix_millis(now_ms() + 120_000),
                addresses: vec!["192.0.2.5:47800".into()],
            }),
            R::DevicesPairConnect { address, .. } => {
                let mut device = devices().remove(0);
                device.id = PeerId::from("peer_new");
                device.name = "Render box".into();
                device.addresses = vec![address];
                let mut state = self.state();
                state.devices.retain(|d| d.id != device.id);
                state.devices.push(device.clone());
                value(device)
            }
            R::DevicesPairCancel | R::ServiceStop { .. } => value(json!({})),
            R::DevicesRevoke { peer_id } => {
                self.state().devices.retain(|d| d.id != peer_id);
                value(json!({}))
            }
            R::DevicesSetPermissions { peer_id, permissions } => {
                let mut state = self.state();
                let device = state.devices.iter_mut().find(|d| d.id == peer_id);
                let device = device.ok_or_else(|| Error::not_found("The device"))?;
                device.permissions = permissions;
                value(device)
            }
            R::ApprovalsList { .. } => value(&self.state().approvals),
            R::ApprovalsDecide { approval_id, grant } => {
                let mut approval = {
                    let mut state = self.state();
                    let index = state.approvals.iter().position(|a| a.id == approval_id);
                    state.approvals.remove(index.ok_or_else(|| Error::not_found("The approval"))?)
                };
                approval.granted = Some(grant);
                self.jobs.push(EventBody::ApprovalDecided { approval_id, granted: grant });
                value(approval)
            }
            R::CacheInfo => value(&self.state().cache),
            R::CacheEvict { target_bytes } => {
                let mut state = self.state();
                state.cache.bytes = state.cache.bytes.min(target_bytes.max(state.cache.pinned_bytes));
                value(&state.cache)
            }
            R::SettingsGet => value(&self.state().settings),
            R::SettingsSet(settings) => {
                let mut state = self.state();
                state.cache.limit_bytes = settings.cache_limit_bytes;
                state.settings = *settings;
                value(&state.settings)
            }
            R::SupportPreview => value(SupportBundle {
                text: format!(
                    "Frameport {}\nPlatform: {}\nRoles: controller, worker\nService: ready, API {}\n\n\
                     Workers\n  This computer: minecraft.flashback 0.41.6, h264_videotoolbox\n  \
                     Peer 1: windows-x64, minecraft.flashback 0.41.6, libx264, h264_nvenc\n\n\
                     Recent errors\n  RENDERER_CRASHED in render, 1 time\n\n\
                     Cache: 164 objects, 7.9 GB\n",
                    env!("CARGO_PKG_VERSION"),
                    std::env::consts::OS,
                    frameport_core::API_VERSION,
                ),
            }),
            other => self.jobs.call(other).await,
        }
    }

    async fn watch(&self, request: WatchRequest) -> Result<(WatchSnapshot, WatchEvents)> {
        self.jobs.watch(request).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Reply;

    #[tokio::test]
    async fn answers_what_the_screens_ask() {
        let demo = DemoHandler::new();
        for request in [
            Request::Status,
            Request::WorkersList,
            Request::ProfilesList,
            Request::ProfilesDiff { profile: "cinematic".into(), worker: "Studio PC".into() },
            Request::CatalogSearch { query: String::new(), kind: ImportKind::Mod, minecraft: "26.3".into() },
            Request::DevicesList,
            Request::DevicesDiscover,
            Request::DevicesPairListen,
            Request::ApprovalsList { pending_only: true },
            Request::CacheInfo,
            Request::SettingsGet,
            Request::SupportPreview,
            Request::JobsLogs { job_id: "job_0".into(), attempt: None },
        ] {
            let reply = demo.call(request.clone()).await.unwrap();
            Reply::decode(&request, reply).unwrap();
        }
        assert_eq!(reports().len(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn plays_until_the_batch_is_finished() {
        let demo = DemoHandler::new();
        demo.jobs.put_job(Job { attempt: 1, ..demo.job(&"job_4".into()).await.unwrap() });
        for id in ["job_5", "job_6", "job_7"] {
            demo.cancel(&id.into()).await.unwrap();
        }
        let mut job = demo.job(&"job_4".into()).await.unwrap();
        for state in [JobState::Rendering, JobState::Returning] {
            demo.enter(&job, state);
            while job.state != JobState::Completed && job.state != JobState::Validating {
                job = demo.job(&job.id).await.unwrap();
                demo.advance(&job).await;
                job = demo.job(&job.id).await.unwrap();
            }
            if job.state == JobState::Validating {
                job.state = JobState::Returning;
            }
        }
        assert_eq!(job.state, JobState::Completed);
        let retried = demo.call(Request::BatchesRetryFailed { batch_id: "batch_harbour".into() }).await;
        assert_eq!(retried.unwrap().as_array().unwrap().len(), 2);
    }
}
