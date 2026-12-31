//! Whole services with a real store, a real worker and the simulated renderer.
//! All content is synthetic. Nothing leaves this machine.

mod api;
mod delivery;
mod network;
mod pool;
mod queue;
mod remote;
mod watch;

use crate::{RunOptions, Service, delivery::Step, lock};
use frameport_core::{
    BatchId, Error, ErrorCode, JobId, RENDERER_FLASHBACK, RENDERER_SIMULATED, Result,
    api::{Empty, JobFilter, Request, Settings, StopMode, SubmitBatch, SubmitShot, Submitted, WatchRequest},
    event::{Event, EventBody},
    job::{Artifacts, Job, JobState, RenderReport},
    manifest::{BatchManifest, Extension, ShotManifest},
    peer::Roles,
    profile::{ProfileRevision, ProfileSpec},
};
use frameport_ipc::{Client, Layout};
use frameport_media::Mp4Verifier;
use frameport_net::{MemoryStore, NodeConfig};
use frameport_profiles::{Starter, starter};
use frameport_render::SIMULATION_EXTENSION;
use frameport_store::Store;
use frameport_worker::Quotas;
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tempfile::TempDir;
use tokio::time::timeout;

const PATIENCE: Duration = Duration::from_secs(30);
const PROFILE: &str = "Preview";

/// Fails a test that hangs.
async fn soon<T>(what: impl Future<Output = T>) -> T {
    timeout(PATIENCE, what).await.expect("this happens in time")
}

fn options() -> RunOptions {
    RunOptions {
        secrets: Some(Arc::new(MemoryStore::default())),
        verifier: Arc::new(Mp4Verifier::built_in_only()),
        network: NodeConfig {
            listen: ([127, 0, 0, 1], 0).into(),
            keep_alive: Duration::from_millis(100),
            idle_timeout: Duration::from_millis(600),
            connect_timeout: Duration::from_millis(600),
            retry_min: Duration::from_millis(20),
            retry_max: Duration::from_millis(100),
            ..NodeConfig::default()
        },
        quotas: Quotas { reserve_bytes: 0, ..Quotas::default() },
        retry_delay: Duration::from_millis(20),
        members_every: Duration::from_millis(100),
        ..RunOptions::default()
    }
}

fn settings(name: &str) -> Settings {
    Settings {
        device_name: name.into(),
        discovery: false,
        simulated_renderer: true,
        prevent_sleep_while_rendering: false,
        ..Settings::default()
    }
}

/// One device with its data, its files and a client.
struct Device {
    dir: TempDir,
    options: RunOptions,
    service: Service,
    client: Client,
}

impl Device {
    async fn new() -> Self {
        Self::with(settings("Desk")).await
    }

    async fn with(settings: Settings) -> Self {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("files")).unwrap();
        std::fs::write(dir.path().join("files/replay.zip"), b"synthetic replay").unwrap();
        std::fs::write(dir.path().join("files/camera.json"), b"{}").unwrap();
        let layout = Layout::at(dir.path().join("home")).unwrap();
        layout.create().unwrap();
        // Before the first start, so that no test ever opens the default setup.
        Store::open(layout.home()).unwrap().db.set_settings(&settings).unwrap();
        let device = Self::open(dir, options()).await;
        let spec = ProfileSpec {
            name: PROFILE.into(),
            renderer: RENDERER_SIMULATED.into(),
            ..starter(Starter::Preview)
        };
        let _: ProfileRevision = device.call(Request::ProfilesSave { spec: Box::new(spec) }).await;
        device
    }

    async fn open(dir: TempDir, options: RunOptions) -> Self {
        let layout = Layout::at(dir.path().join("home")).unwrap();
        let service = Service::start(layout.clone(), options.clone()).await.unwrap();
        let client = Client::connect(&layout).await.unwrap();
        Self { dir, options, service, client }
    }

    /// Ends like a killed process and starts again.
    async fn crash(self) -> Self {
        let Self { dir, options, service, client } = self;
        drop(client);
        service.abandon().await;
        Self::open(dir, options).await
    }

    async fn restart(self, mode: StopMode) -> Self {
        let Self { dir, options, service, client } = self;
        soon(service.stop(mode)).await;
        drop(client);
        Self::open(dir, options).await
    }

    fn files(&self) -> PathBuf {
        self.dir.path().join("files")
    }

    fn renders(&self) -> PathBuf {
        self.dir.path().join("renders")
    }

    fn store(&self) -> &Store {
        &self.service.inner().store
    }

    async fn try_call<T: serde::de::DeserializeOwned>(&self, request: Request) -> Result<T> {
        soon(self.client.call(request)).await
    }

    #[track_caller]
    fn call<T: serde::de::DeserializeOwned>(&self, request: Request) -> impl Future<Output = T> {
        let caller = std::panic::Location::caller();
        async move { self.try_call(request).await.unwrap_or_else(|e| panic!("{caller}: {e:?}")) }
    }

    fn request(&self, manifest: ShotManifest) -> SubmitShot {
        SubmitShot {
            manifest,
            base_dir: self.files().to_str().unwrap().into(),
            worker: Some("local".into()),
            output_dir: Some(self.renders().to_str().unwrap().into()),
            output_label: Some("./renders".into()),
            project: Some("tests".into()),
        }
    }

    async fn try_submit(&self, shot: SubmitShot) -> Result<Submitted> {
        self.try_call(Request::Submit(Box::new(shot))).await
    }

    async fn submit(&self, manifest: ShotManifest) -> Job {
        self.try_submit(self.request(manifest)).await.unwrap().jobs.remove(0)
    }

    async fn submit_batch(&self, id: &str, shots: Vec<ShotManifest>) -> Submitted {
        self.call(Request::SubmitBatch(Box::new(self.batch(id, shots)))).await
    }

    fn batch(&self, id: &str, shots: Vec<ShotManifest>) -> SubmitBatch {
        let text = json!({ "schema_version": 1, "external_id": id, "shots": shots }).to_string();
        SubmitBatch {
            manifest: BatchManifest::parse(&text).unwrap(),
            base_dir: self.files().to_str().unwrap().into(),
            worker: Some("local".into()),
            output_dir: self.renders().to_str().unwrap().into(),
            output_label: None,
            project: Some("tests".into()),
        }
    }

    async fn job(&self, id: &JobId) -> Job {
        self.call(Request::JobsGet { job_id: id.clone() }).await
    }

    /// Waits until the journal shows this state, now or in the past.
    async fn reaches(&self, id: &JobId, wanted: JobState) -> Job {
        let mut wakes = self.store().db.cursor_updates();
        soon(async {
            loop {
                wakes.borrow_and_update();
                let job = self.store().db.job(id).unwrap();
                if job.state == wanted {
                    return job;
                }
                assert!(!job.state.is_terminal(), "ended as {:?}: {:?}", job.state, job.error);
                wakes.changed().await.unwrap();
            }
        })
        .await
    }

    /// Follows a job until it is over.
    async fn outcome(&self, id: &JobId) -> Job {
        let request = WatchRequest { job_id: Some(id.clone()), terminal_only: true, ..watch_all() };
        self.events(request).await;
        self.job(id).await
    }

    async fn completes(&self, id: &JobId) -> Job {
        let job = self.outcome(id).await;
        assert_eq!(job.state, JobState::Completed, "{:?}", job.error);
        job
    }

    async fn fails(&self, id: &JobId) -> Error {
        let job = self.outcome(id).await;
        assert_eq!(job.state, JobState::Failed);
        job.error.unwrap()
    }

    /// Everything after the snapshot of a watch that ends by itself.
    async fn events(&self, request: WatchRequest) -> Vec<Event> {
        let (_, mut events) = soon(self.client.watch(request)).await.unwrap();
        let mut seen = Vec::new();
        while let Some(event) = soon(events.next()).await {
            seen.push(event.unwrap());
        }
        seen
    }

    fn states(&self, id: &JobId) -> Vec<JobState> {
        let filter = frameport_store::EventFilter { job_id: Some(id.clone()), ..Default::default() };
        let page = self.store().db.events_after(frameport_core::Cursor(0), &filter, 1000).unwrap();
        let states = page.events.into_iter().filter_map(|e| match e.body {
            EventBody::JobState { state, .. } => Some(state),
            EventBody::JobCompleted { .. } => Some(JobState::Completed),
            EventBody::JobFailed { .. } => Some(JobState::Failed),
            EventBody::JobCancelled { .. } => Some(JobState::Cancelled),
            _ => None,
        });
        states.collect()
    }

    /// Names in the output directory, sorted.
    fn delivered(&self) -> Vec<String> {
        names(&self.renders())
    }

    /// Waits until no attempt is open on any worker.
    async fn settles(&self) {
        soon(async {
            while !crate::attempts::OpenAttempts::all(&self.store().db).unwrap().is_empty() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await;
    }

    /// Makes a write to the state database fail while `when` holds.
    fn break_writes(&self, what: &str, when: &str) {
        self.sql(&format!(
            "CREATE TRIGGER broken BEFORE {what} WHEN {when} BEGIN SELECT RAISE(FAIL, 'broken'); END"
        ));
    }

    fn repair_writes(&self) {
        self.sql("DROP TRIGGER broken");
    }

    fn sql(&self, text: &str) {
        let db = rusqlite::Connection::open(self.dir.path().join("home/state.sqlite")).unwrap();
        db.busy_timeout(PATIENCE).unwrap();
        db.execute_batch(text).unwrap();
    }

    fn stop_at(&self, step: Step) {
        *lock(&self.service.inner().crash.at) = Some(step);
    }

    /// Continues after `stops_at`.
    fn go_on(&self) {
        *lock(&self.service.inner().crash.at) = None;
        self.service.inner().crash.resume.notify_one();
    }

    /// What the worker on this device knows about an attempt.
    fn on_worker(&self, id: &JobId, attempt: u32) -> Option<JobState> {
        self.store().db.worker_status(crate::SELF, id, attempt).unwrap().map(|s| s.state)
    }

    fn renders_started(&self, id: &JobId) -> usize {
        self.states(id).iter().filter(|s| **s == JobState::Rendering).count()
    }

    async fn stops_at(&self, step: Step) {
        soon(self.service.inner().crash.reached.notified()).await;
        assert_eq!(*lock(&self.service.inner().crash.at), Some(step));
    }
}

fn names(dir: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut names: Vec<_> = entries.map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    names.sort();
    names
}

fn three(stem: &str) -> Vec<String> {
    ["json", "log", "mp4"].map(|e| format!("{stem}.{e}")).to_vec()
}

fn report(dir: &Path, stem: &str) -> RenderReport {
    serde_json::from_slice(&std::fs::read(dir.join(format!("{stem}.json"))).unwrap()).unwrap()
}

/// A small shot. `name` is its external ID and its file name.
fn shot(name: &str) -> ShotManifest {
    let manifest = json!({
        "schema_version": 1, "external_id": name, "renderer": RENDERER_SIMULATED, "profile": PROFILE,
        "inputs": {"replay": "replay.zip", "editor_state": "camera.json"},
        "settings": {"width": 64, "height": 128, "fps": 20, "start_tick": 0, "end_tick": 20, "audio": true},
        "output": {"filename": format!("{name}.mp4"), "format": "mp4"}
    });
    ShotManifest::parse(&manifest.to_string()).unwrap()
}

fn simulated(name: &str, data: Value) -> ShotManifest {
    let mut manifest = shot(name);
    let extension = Extension { version: 1, required: true, data, assets: Default::default() };
    manifest.extensions.insert(SIMULATION_EXTENSION.into(), extension);
    manifest
}

/// Renders until it is cancelled.
fn endless(name: &str) -> ShotManifest {
    simulated(name, json!({ "delay_ms_per_frame": 60_000 }))
}

fn watch_all() -> WatchRequest {
    WatchRequest { job_id: None, batch_id: None, after: None, terminal_only: false, progress: false }
}

fn watch_batch(id: &BatchId) -> WatchRequest {
    WatchRequest { batch_id: Some(id.clone()), ..watch_all() }
}

#[track_caller]
fn code<T>(result: Result<T>) -> ErrorCode {
    result.map(|_| ()).expect_err("the call is refused").code
}
