//! Drives the whole runtime with the simulated renderer. All content is synthetic.

mod access;
mod approvals;
mod jobs;
mod lifecycle;
mod recovery;

use async_trait::async_trait;
use frameport_core::{
    Digest, Error, ErrorCode, JobId, PeerId, ProfileId, RENDERER_SIMULATED, Result, Stage, Timestamp,
    job::{InputRef, JobOffer, JobState, MediaCheck},
    manifest::{Extension, ShotManifest},
    peer::{
        ArtifactKind, Caller, Grant, PeerRecord, Permission, Permissions, RendererInfo, Roles,
        WorkerJobStatus,
    },
    profile::{AssetRef, ContentSource, ModEntry, ProfileRevision, ProfileSpec},
    traits::{
        MediaExpectation, MediaVerifier, RenderEvent, RenderOutcome, RenderRequest, Renderer, WorkerEndpoint,
    },
};
use frameport_media::Mp4Verifier;
use frameport_profiles::{Starter, starter};
use frameport_render::{SIMULATION_EXTENSION, SimulatedRenderer};
use frameport_store::Store;
use frameport_worker::{WorkerConfig, WorkerRuntime};
use futures::StreamExt;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    io::Write,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
    },
    time::Duration,
};
use tempfile::TempDir;
use tokio::{
    io::AsyncReadExt,
    sync::{mpsc, watch},
    time::timeout,
};

const PATIENCE: Duration = Duration::from_secs(30);

/// The simulated renderer with switches for behaviour it does not simulate.
#[derive(Default)]
struct TestRenderer {
    started: Mutex<Vec<String>>,
    /// Where each of them would have run a second game.
    spares: Mutex<Vec<Option<PathBuf>>>,
    room: watch::Sender<bool>,
    /// Exports wait here for each other.
    card: tokio::sync::Mutex<()>,
    shutdowns: AtomicUsize,
    /// Never gets past its preparation.
    stuck: AtomicBool,
    /// Does not react to cancellation.
    deaf: AtomicBool,
    panics: AtomicBool,
}

#[async_trait]
impl Renderer for TestRenderer {
    fn id(&self) -> &str {
        RENDERER_SIMULATED
    }
    async fn probe(&self) -> Result<RendererInfo> {
        SimulatedRenderer::new().probe().await
    }
    async fn render(
        &self,
        request: RenderRequest,
        events: mpsc::Sender<RenderEvent>,
        mut cancel: watch::Receiver<bool>,
    ) -> Result<RenderOutcome> {
        self.started.lock().unwrap().push(request.offer.job_id.to_string());
        self.spares.lock().unwrap().push(request.spare_dir.clone());
        assert!(!self.panics.load(SeqCst), "a bug in the renderer");
        if self.deaf.load(SeqCst) {
            let _ = events.send(RenderEvent::Rendering).await;
            std::future::pending::<()>().await;
        }
        if self.stuck.load(SeqCst) {
            let _ = events.send(RenderEvent::Preparing).await;
            let _ = cancel.wait_for(|c| *c).await;
        }
        // Inputs belong to the attempt, so writing to them is fine.
        for path in request.inputs.values() {
            std::fs::OpenOptions::new().append(true).open(path)?.write_all(b"!")?;
        }
        let secret = format!("Opened {} as PlayerOne", request.inputs["replay"].display());
        let _ = events.send(RenderEvent::Log(secret)).await;
        let _card = tokio::select! {
            card = self.card.lock() => card,
            _ = cancel.wait_for(|c| *c) => return Err(Error::new(ErrorCode::Cancelled, Stage::Render, "")),
        };
        SimulatedRenderer::new().render(request, events, cancel).await
    }
    fn room(&self) -> watch::Receiver<bool> {
        self.room.subscribe()
    }
    async fn shutdown(&self) -> Result<()> {
        self.shutdowns.fetch_add(1, SeqCst);
        Ok(())
    }
}

/// The real check, held back until `open`.
struct GatedVerifier {
    open: watch::Sender<bool>,
}

#[async_trait]
impl MediaVerifier for GatedVerifier {
    async fn verify(&self, file: &Path, expect: &MediaExpectation) -> Result<MediaCheck> {
        self.open.subscribe().wait_for(|o| *o).await.unwrap();
        Mp4Verifier::built_in_only().verify(file, expect).await
    }
}

struct World {
    dir: TempDir,
    store: Store,
    worker: WorkerRuntime,
    renderer: Arc<TestRenderer>,
    verifier: Arc<GatedVerifier>,
}

fn config(home: &Path) -> WorkerConfig {
    let mut config = WorkerConfig::new(home);
    config.quotas.reserve_bytes = 0;
    config.cancel_grace = Duration::from_millis(200);
    config.progress_interval = Duration::ZERO;
    config.private_words = vec!["PlayerOne".into()];
    config
}

impl World {
    async fn new() -> Self {
        Self::with(|_| {}).await
    }

    async fn with(change: impl FnOnce(&mut WorkerConfig)) -> Self {
        Self::open(tempfile::tempdir().unwrap(), change).await
    }

    async fn open(dir: TempDir, change: impl FnOnce(&mut WorkerConfig)) -> Self {
        let store = Store::open(dir.path()).unwrap();
        let mut config = config(dir.path());
        change(&mut config);
        let renderer = Arc::new(TestRenderer::default());
        let verifier = Arc::new(GatedVerifier { open: watch::Sender::new(true) });
        let worker = WorkerRuntime::start(store.clone(), vec![renderer.clone()], verifier.clone(), config)
            .await
            .unwrap();
        Self { dir, store, worker, renderer, verifier }
    }

    /// Ends like a killed process: nothing is journaled on the way out.
    async fn crash(self) -> Self {
        let Self { dir, store, worker, .. } = self;
        drop((worker, store));
        Self::open(dir, |_| {}).await
    }

    fn peer(&self, name: &str) -> Caller {
        self.peer_with(name, Permissions::default())
    }

    fn peer_with(&self, name: &str, permissions: Permissions) -> Caller {
        let id = PeerId(format!("peer_{name}"));
        let record = PeerRecord {
            id: id.clone(),
            name: name.into(),
            paired_at: Timestamp::now(),
            last_seen: None,
            addresses: vec![],
            permissions,
            revoked: false,
            connected: false,
            roles: Roles::default(),
            revoked_at: None,
            introduced_by: None,
        };
        self.store.db.save_peer(&record).unwrap();
        Caller::Peer(id)
    }

    async fn send(&self, caller: &Caller, bytes: &[u8]) -> Result<Digest> {
        let digest = Digest::of(bytes);
        let data = Box::pin(std::io::Cursor::new(bytes.to_vec()));
        self.worker.put_blob(caller, &digest, bytes.len() as u64, 0, data).await?;
        Ok(digest)
    }

    /// Sends the inputs and activates the plain profile, as a controller would.
    async fn job(&self, caller: &Caller, id: &str, simulation: Value) -> JobOffer {
        let revision = revision(spec());
        self.worker.activate(caller, &revision).await.unwrap();
        let offer = offer(id, &revision, simulation);
        for content in [REPLAY, CAMERA] {
            self.send(caller, content).await.unwrap();
        }
        offer
    }

    /// Runs one job until it ends or waits for its controller.
    async fn run(&self, caller: &Caller, id: &str, simulation: Value) -> WorkerJobStatus {
        let offer = self.job(caller, id, simulation).await;
        self.worker.offer(caller, &offer).await.unwrap();
        self.wait(caller, id, |s| s == JobState::Returning || s.is_terminal()).await
    }

    async fn wait(&self, caller: &Caller, id: &str, wanted: impl Fn(JobState) -> bool) -> WorkerJobStatus {
        let mut updates = self.worker.updates(caller, 0).await.unwrap();
        let found = async {
            loop {
                let status = updates.next().await.unwrap().unwrap();
                if status.job_id.as_str() == id && wanted(status.state) {
                    return status;
                }
            }
        };
        timeout(PATIENCE, found).await.expect("the job reaches this state")
    }

    async fn read(&self, caller: &Caller, id: &str, kind: ArtifactKind, offset: u64) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        let mut data = self.worker.open_artifact(caller, &id.into(), 1, kind, offset).await?;
        data.read_to_end(&mut out).await.unwrap();
        Ok(out)
    }

    async fn started(&self, count: usize) {
        let started = async {
            while self.renderer.started.lock().unwrap().len() < count {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        timeout(PATIENCE, started).await.expect("the renders start");
    }

    async fn state(&self, caller: &Caller, id: &str) -> JobState {
        self.worker.job_status(caller, &id.into(), 1).await.unwrap().unwrap().state
    }

    async fn log(&self, caller: &Caller, id: &str) -> String {
        String::from_utf8(self.read(caller, id, ArtifactKind::Log, 0).await.unwrap()).unwrap()
    }

    /// Directories of attempts that still take space.
    fn job_dirs(&self) -> Vec<PathBuf> {
        let entries = std::fs::read_dir(self.dir.path().join("jobs")).unwrap();
        entries.map(|e| e.unwrap().path()).filter(|p| !p.ends_with("quarantine")).collect()
    }
}

const REPLAY: &[u8] = b"synthetic replay";
const CAMERA: &[u8] = b"{}";
/// Long enough to act while it renders.
fn slow() -> Value {
    json!({"delay_ms_per_frame": 60_000})
}

fn spec() -> ProfileSpec {
    ProfileSpec { renderer: RENDERER_SIMULATED.into(), ..starter(Starter::Preview) }
}

fn revision(spec: ProfileSpec) -> ProfileRevision {
    ProfileRevision {
        profile_id: ProfileId("prof_test".into()),
        number: 1,
        digest: spec.digest(),
        created_at: Timestamp::from_unix_millis(0),
        spec,
    }
}

fn offer(id: &str, revision: &ProfileRevision, simulation: Value) -> JobOffer {
    let mut manifest = ShotManifest::parse(
        r#"{
          "schema_version": 1, "external_id": "shot", "renderer": "frameport.simulated", "profile": "preview",
          "inputs": {"replay": "replay.zip", "editor_state": "camera.json"},
          "settings": {"width": 64, "height": 128, "fps": 20, "start_tick": 0, "end_tick": 20, "audio": true},
          "output": {"filename": "shot.mp4", "format": "mp4"}
        }"#,
    )
    .unwrap();
    let extension = Extension { version: 1, required: true, data: simulation, assets: BTreeMap::new() };
    manifest.extensions.insert(SIMULATION_EXTENSION.into(), extension);
    let input = |bytes: &[u8], filename: &str| InputRef {
        digest: Digest::of(bytes),
        size: bytes.len() as u64,
        filename: filename.into(),
    };
    JobOffer {
        job_id: JobId(id.into()),
        attempt: 1,
        manifest,
        profile_revision: revision.digest.clone(),
        inputs: BTreeMap::from([
            ("replay".into(), input(REPLAY, "replay.zip")),
            ("editor_state".into(), input(CAMERA, "camera.json")),
        ]),
        input_digest: Digest::of(b"inputs"),
    }
}

fn jar(id: &str) -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    zip.start_file("fabric.mod.json", zip::write::SimpleFileOptions::default()).unwrap();
    write!(zip, r#"{{"schemaVersion":1,"id":"{id}","version":"1.0.0"}}"#).unwrap();
    zip.finish().unwrap().into_inner()
}

fn mod_entry(id: &str) -> ModEntry {
    let bytes = jar(id);
    ModEntry {
        id: id.into(),
        version: "1.0.0".into(),
        enabled: true,
        asset: AssetRef {
            digest: Digest::of(&bytes),
            size: bytes.len() as u64,
            filename: format!("{id}.jar"),
            source: ContentSource::Local { label: id.into() },
        },
    }
}

fn with_mod(id: &str) -> ProfileRevision {
    revision(ProfileSpec { mods: vec![mod_entry(id)], ..spec() })
}

fn grants(changes: &[(Permission, Grant)]) -> Permissions {
    let mut permissions = Permissions::default();
    permissions.0.extend(changes.iter().copied());
    permissions
}

#[track_caller]
fn code<T>(result: Result<T>) -> ErrorCode {
    result.map(|_| ()).expect_err("the call is refused").code
}

fn error(status: &WorkerJobStatus) -> &Error {
    status.error.as_ref().expect("the attempt failed")
}
