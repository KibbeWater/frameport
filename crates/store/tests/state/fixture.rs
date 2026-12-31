use frameport_core::{
    Digest, Error, ErrorCode, JobId, PeerId, Stage, Timestamp,
    job::{Artifacts, InputRef, Job, JobOffer, JobState, MediaCheck, MediaInfo, Timing, WorkerTarget},
    manifest::ShotManifest,
    peer::{PeerRecord, Permissions, Roles, WorkerResult},
    profile::{ExportDefaults, GameSettings, ProfileRevision, ProfileSpec, RuntimeSpec},
};
use frameport_store::{Change, Delivery, NewJob, Store};
use std::collections::BTreeMap;

pub struct Home {
    pub dir: tempfile::TempDir,
    store: Store,
}

impl std::ops::Deref for Home {
    type Target = Store;
    fn deref(&self) -> &Store {
        &self.store
    }
}

impl Home {
    pub fn new() -> Self {
        Self::at(tempfile::tempdir().unwrap())
    }

    /// Opens a directory that another process may have left in any state.
    pub fn at(dir: tempfile::TempDir) -> Self {
        let store = Store::open(dir.path()).unwrap();
        Self { dir, store }
    }

    pub fn reopen(self) -> Self {
        let Self { dir, store } = self;
        drop(store);
        Self::at(dir)
    }

    pub fn revision(&self) -> ProfileRevision {
        self.db.save_profile(&spec("cinematic")).unwrap()
    }

    /// A shot whose content depends on `content`.
    pub fn shot(&self, external_id: &str, content: &str) -> NewJob {
        let inputs = BTreeMap::from([
            ("replay".to_owned(), self.input(&format!("replay {content}"), "replay.zip")),
            ("editor_state".to_owned(), self.input(&format!("camera {content}"), "camera.json")),
        ]);
        NewJob {
            manifest: manifest(external_id),
            inputs,
            input_digest: Digest::of(content.as_bytes()),
            profile_revision: self.revision().digest,
            worker: WorkerTarget::Local,
            output_dir: "/out".into(),
            output_label: Some("./out".into()),
        }
    }

    pub fn input(&self, content: &str, filename: &str) -> InputRef {
        let (digest, size) = self.objects.import(content.as_bytes()).unwrap();
        InputRef { digest, size, filename: filename.into() }
    }

    pub fn submit(&self, external_id: &str) -> Job {
        self.db.submit("p", &self.shot(external_id, external_id)).unwrap().jobs.remove(0)
    }

    pub fn set(&self, job: &JobId, state: JobState) {
        let attempt = self.db.job(job).unwrap().attempt;
        self.db.change_job(job, attempt, Change::State(state)).unwrap();
    }

    pub fn complete(&self, job: &JobId) -> Vec<frameport_core::event::Event> {
        self.set(job, JobState::Returning);
        let attempt = self.db.job(job).unwrap().attempt;
        self.db.change_job(job, attempt, completed()).unwrap().1
    }

    pub fn has(&self, input: &InputRef) -> bool {
        self.objects.contains(&input.digest, input.size).unwrap()
    }
}

pub fn spec(name: &str) -> ProfileSpec {
    ProfileSpec {
        schema_version: 1,
        name: name.into(),
        renderer: "frameport.simulated".into(),
        runtime: RuntimeSpec {
            minecraft: "26.3".into(),
            fabric_loader: "0.19.5".into(),
            java_major: 25,
            memory_mb: 4096,
        },
        mods: Vec::new(),
        shader: None,
        resource_packs: Vec::new(),
        game: GameSettings::default(),
        export: ExportDefaults::preview(),
        config_files: BTreeMap::new(),
    }
}

pub fn manifest(external_id: &str) -> ShotManifest {
    ShotManifest::parse(
        &serde_json::json!({
            "schema_version": 1, "external_id": external_id,
            "renderer": "frameport.simulated", "profile": "cinematic",
            "inputs": {"replay": "replay.zip", "editor_state": "camera.json"},
            "settings": {"width": 540, "height": 960, "fps": 29.97, "start_tick": 0, "end_tick": 20},
            "output": {"filename": format!("{external_id}.mp4"), "format": "mp4"}
        })
        .to_string(),
    )
    .unwrap()
}

pub fn delivery() -> Delivery {
    Delivery {
        directory: "/out".into(),
        video: "shot.mp4".into(),
        report: "shot.json".into(),
        log: None,
        digest: Digest::of(b"video"),
        bytes: 5,
    }
}

pub fn artifacts() -> Artifacts {
    Artifacts { video: "out/shot.mp4".into(), report: "out/shot.json".into(), log: None, files: Vec::new() }
}

pub fn completed() -> Change {
    Change::Completed { artifacts: artifacts(), delivery: delivery() }
}

pub fn failure() -> Error {
    Error::new(ErrorCode::RenderFailed, Stage::Render, "The renderer stopped.")
}

pub fn peer(id: &str) -> PeerRecord {
    PeerRecord {
        id: PeerId(id.into()),
        name: "Desktop".into(),
        paired_at: Timestamp::now(),
        last_seen: None,
        addresses: vec!["192.0.2.1:4000".into()],
        permissions: Permissions::default(),
        revoked: false,
        connected: false,
        roles: Roles { controller: false, worker: true },
        revoked_at: None,
        introduced_by: None,
    }
}

pub fn offer(shot: &NewJob, attempt: u32) -> JobOffer {
    JobOffer {
        job_id: JobId(format!("job_{}", shot.manifest.external_id)),
        attempt,
        manifest: shot.manifest.clone(),
        profile_revision: shot.profile_revision.clone(),
        inputs: shot.inputs.clone(),
        input_digest: shot.input_digest.clone(),
    }
}

pub fn worker_result(video: Digest) -> WorkerResult {
    WorkerResult {
        media: MediaCheck {
            info: MediaInfo {
                bytes: 5,
                digest: video,
                width: 540,
                height: 960,
                fps: 29.97,
                duration_seconds: 1.0,
                frames: Some(30),
                video_codec: "h264".into(),
                audio: false,
                decoded: true,
            },
            passed: true,
            discrepancies: Vec::new(),
        },
        renderer_version: "1".into(),
        encoder: "simulated".into(),
        substitutions: Vec::new(),
        applied: None,
        scene: None,
        files: Vec::new(),
        timing: Timing::default(),
        frames: None,
        usage: None,
        log_bytes: 0,
    }
}
