//! Drives `FlashbackRenderer` against a synthetic launcher whose "Java" is
//! `examples/fake_bridge.rs`. No Minecraft files are involved.

mod common;

use common::{offer, revision};
use frameport_core::{
    BRIDGE_VERSION, Digest, Error, ErrorCode,
    api::{FlashbackSetup, SpareGame},
    manifest::OutputFormat,
    profile::{EncoderPolicy, VideoCodec},
    traits::{RenderEvent, RenderOutcome, RenderRequest, Renderer},
};
use frameport_render::{FlashbackConfig, FlashbackRenderer, Timeouts};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    io::Write,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::sync::{mpsc, watch};

struct Rig {
    dir: tempfile::TempDir,
    renderer: Arc<FlashbackRenderer>,
}

fn write(path: &Path, content: impl AsRef<[u8]>) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

fn flashback_jar(path: &Path, version: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut zip = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
    zip.start_file("fabric.mod.json", zip::write::SimpleFileOptions::default()).unwrap();
    // The raw line break is invalid JSON that Fabric accepts.
    write!(zip, "{{\"id\":\"flashback\",\"version\":\"{version}\",\"description\":\"a\nb\"}}").unwrap();
    zip.finish().unwrap();
}

fn launcher(root: &Path) {
    let version = root.join("versions/26.3");
    write(&version.join("26.3.jar"), "jar");
    write(
        &version.join("26.3.json"),
        r#"{"id":"26.3","type":"release","mainClass":"net.minecraft.client.main.Main",
            "javaVersion":{"component":"java-runtime-epsilon","majorVersion":25},
            "assetIndex":{"id":"34"},
            "libraries":[{"name":"org.example:game:1"}],
            "arguments":{"game":["--gameDir","${game_directory}"],"jvm":["-cp","${classpath}"]}}"#,
    );
    write(
        &root.join("versions/fabric/fabric.json"),
        r#"{"id":"fabric","inheritsFrom":"26.3","mainClass":"net.fabricmc.loader.impl.launch.knot.KnotClient",
            "libraries":[{"name":"net.fabricmc:fabric-loader:0.19.5"}]}"#,
    );
    write(&root.join("libraries/org/example/game/1/game-1.jar"), "jar");
    write(&root.join("libraries/net/fabricmc/fabric-loader/0.19.5/fabric-loader-0.19.5.jar"), "jar");
    write(&root.join("assets/indexes/34.json"), r#"{"objects":{"icon":{"hash":"abcd","size":1}}}"#);
    write(&root.join("assets/objects/ab/abcd"), "x");
    flashback_jar(&root.join("mods/flashback.jar"), "0.50.0");
}

fn fake_java(home: &Path) -> PathBuf {
    let name = format!("examples/fake_bridge{}", std::env::consts::EXE_SUFFIX);
    // Cargo's layout differs between versions, but examples stay in the profile directory.
    let test = std::env::current_exe().unwrap();
    let built = test.ancestors().map(|dir| dir.join(&name)).find(|path| path.is_file());
    let built = built.expect("cargo builds examples unless a single test target is selected");
    let java = home.join("bin").join(format!("java{}", std::env::consts::EXE_SUFFIX));
    std::fs::create_dir_all(java.parent().unwrap()).unwrap();
    std::fs::copy(built, &java).unwrap();
    write(&home.join("release"), "JAVA_VERSION=\"25.0.1\"\n");
    java
}

fn quick() -> Timeouts {
    let short = Duration::from_millis(400);
    let sample = Duration::from_millis(5);
    Timeouts { cancel: short, shutdown: Duration::from_secs(5), sample, ..Timeouts::default() }
}

impl Rig {
    fn new(mode: &str, timeouts: Timeouts) -> Self {
        Self::with(mode, timeouts, SpareGame::default())
    }

    fn with(mode: &str, timeouts: Timeouts, spare_game: SpareGame) -> Self {
        let dir = tempfile::tempdir().unwrap();
        launcher(&dir.path().join("launcher"));
        flashback_jar(&dir.path().join("instance/mods/flashback.jar"), "0.50.0");
        flashback_jar(&dir.path().join("spare/mods/flashback.jar"), "0.50.0");
        write(&dir.path().join("bridge.jar"), "jar");
        write(&dir.path().join("replay.zip"), "replay");
        write(&dir.path().join("editor.json"), "{}");
        let setup = FlashbackSetup {
            source_instance: dir.path().join("launcher").to_str().unwrap().into(),
            java_executable: Some(fake_java(&dir.path().join("jdk")).to_str().unwrap().into()),
            extra_jvm_args: vec![format!("-Dfake.mode={mode}")],
        };
        let mut config =
            FlashbackConfig::new(setup, dir.path().join("bridge.jar"), dir.path().join("runtime"));
        config.timeouts = timeouts;
        config.prevent_sleep = false;
        config.spare_game = spare_game;
        Self { dir, renderer: Arc::new(FlashbackRenderer::new(config)) }
    }

    fn request(&self, job: &str) -> RenderRequest {
        RenderRequest {
            offer: offer(job, b"replay"),
            revision: revision("26.3"),
            inputs: BTreeMap::from([
                ("replay".into(), self.dir.path().join("replay.zip")),
                ("editor_state".into(), self.dir.path().join("editor.json")),
            ]),
            instance_dir: self.dir.path().join("instance"),
            spare_dir: None,
            job_dir: self.dir.path().to_owned(),
            output: self.dir.path().join(format!("{job}.mp4")),
            files: self.dir.path().join("files"),
        }
    }

    /// Runs a job and cancels it at the first progress event if asked to.
    async fn run(
        &self,
        request: RenderRequest,
        cancel_on_progress: bool,
    ) -> (Result<RenderOutcome, Error>, Vec<RenderEvent>) {
        let (tx, mut rx) = mpsc::channel(64);
        let (stop, cancel) = watch::channel(false);
        let renderer = self.renderer.clone();
        let output = request.output.clone();
        let task = tokio::spawn(async move { renderer.render(request, tx, cancel).await });
        let mut events = Vec::new();
        while let Some(event) = rx.recv().await {
            if cancel_on_progress && matches!(event, RenderEvent::Progress(_)) {
                stop.send_replace(true);
            }
            events.push(event);
        }
        let result = task.await.unwrap();
        assert_eq!(output.exists(), result.is_ok(), "partial output must not survive");
        let leftover = std::fs::read_dir(self.dir.path().join("runtime"))
            .map(|d| d.flatten().filter(|e| e.file_name().to_string_lossy().starts_with("bridge-")).count());
        assert_eq!(leftover.unwrap_or(0), 0, "the token file must be removed");
        (result, events)
    }

    fn notes(&self) -> Vec<String> {
        self.notes_in("instance")
    }

    /// Starts a job that may have to wait for another one.
    fn start(&self, job: &str) -> Running {
        let mut request = self.request(job);
        request.spare_dir = Some(self.dir.path().join("spare"));
        let (tx, events) = mpsc::channel(1000);
        let (stop, cancel) = watch::channel(false);
        let renderer = self.renderer.clone();
        let go = request.output.with_extension("go");
        let task = tokio::spawn(async move { renderer.render(request, tx, cancel).await });
        Running { task, events, stop, go }
    }

    async fn room(&self, wanted: bool) {
        let mut room = self.renderer.room();
        tokio::time::timeout(PATIENCE, room.wait_for(|r| *r == wanted)).await.unwrap().unwrap();
    }

    async fn note(&self, dir: &str, wanted: &str) {
        let seen = async {
            while !self.notes_in(dir).iter().any(|n| n == wanted) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        tokio::time::timeout(PATIENCE, seen).await.unwrap_or_else(|_| panic!("no {wanted} in {dir}"));
    }

    fn notes_in(&self, dir: &str) -> Vec<String> {
        let log = std::fs::read_to_string(self.dir.path().join(dir).join("fake.log")).unwrap_or_default();
        log.lines().map(str::to_owned).collect()
    }
}

const PATIENCE: Duration = Duration::from_secs(20);

struct Running {
    task: tokio::task::JoinHandle<Result<RenderOutcome, Error>>,
    events: mpsc::Receiver<RenderEvent>,
    stop: watch::Sender<bool>,
    go: PathBuf,
}

impl Running {
    /// Lets a slow export end.
    fn go(&self) {
        std::fs::write(&self.go, "").unwrap();
    }

    async fn end(mut self) -> (Result<RenderOutcome, Error>, String) {
        let result = tokio::time::timeout(PATIENCE, self.task).await.unwrap().unwrap();
        let mut events = Vec::new();
        while let Ok(event) = self.events.try_recv() {
            events.push(event);
        }
        (result, logs(&events))
    }
}

#[tokio::test]
async fn a_spare_game_loads_the_next_shot() {
    let rig = Rig::with("slow", quick(), SpareGame::On);
    assert!(!*rig.renderer.room().borrow(), "nothing renders yet");
    let a = rig.start("job_a");
    rig.room(true).await;
    let b = rig.start("job_b");
    rig.note("spare", "held").await;
    assert!(!rig.notes_in("spare").contains(&"proceed".to_owned()), "one export at a time");
    a.go();
    a.end().await.0.unwrap();
    rig.note("spare", "proceed").await;

    // The first game is free now and takes the third shot.
    rig.room(true).await;
    let c = rig.start("job_c");
    rig.note("instance", "held").await;
    b.go();
    let (b, log) = b.end().await;
    assert!(b.unwrap().timing.startup_ms.is_some());
    assert!(log.contains("Starting a spare game") && log.contains("waits for the one before"), "{log}");
    c.go();
    assert_eq!(c.end().await.0.unwrap().timing.startup_ms, None, "both games stay open");
    rig.room(false).await;

    rig.renderer.shutdown().await.unwrap();
    let first = ["launch", "start job_a warmup=60", "start job_c warmup=0", "held", "proceed", "shutdown"];
    assert_eq!(rig.notes_in("instance"), first);
    assert_eq!(rig.notes_in("spare"), ["launch", "start job_b warmup=60", "held", "proceed", "shutdown"]);
}

#[tokio::test]
async fn a_waiting_shot_can_be_cancelled() {
    let rig = Rig::with("slow", quick(), SpareGame::On);
    let a = rig.start("job_a");
    rig.room(true).await;
    let b = rig.start("job_b");
    rig.note("spare", "held").await;
    b.stop.send_replace(true);
    assert_eq!(b.end().await.0.unwrap_err().code, ErrorCode::Cancelled);
    assert!(*rig.renderer.room().borrow(), "the running export still allows another one");
    a.go();
    a.end().await.0.unwrap();
}

#[tokio::test]
async fn a_shot_survives_a_broken_spare() {
    let rig = Rig::with("spare_crash", quick(), SpareGame::On);
    let a = rig.start("job_a");
    rig.room(true).await;
    let b = rig.start("job_b");
    rig.note("spare", "start job_b warmup=60").await;
    a.go();
    a.end().await.0.unwrap();
    b.go();
    let (b, log) = b.end().await;
    b.unwrap();
    assert!(log.contains("rendered again without one"), "{log}");
    let c = rig.start("job_c");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!*rig.renderer.room().borrow(), "one failure is enough");
    c.go();
    c.end().await.0.unwrap();
    let launches = rig.notes().iter().filter(|n| *n == "launch").count();
    assert_eq!(launches, 1, "the first game does the rest");
}

#[tokio::test]
async fn without_a_spare_there_is_no_room() {
    for mode in [SpareGame::Off, SpareGame::Automatic] {
        let rig = Rig::with("slow", quick(), mode);
        let a = rig.start("job_a");
        rig.note("instance", "start job_a warmup=60").await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        // Automatic measures first, and this computer may not be measurable.
        assert!(!*rig.renderer.room().borrow() || cfg!(windows));
        a.go();
        a.end().await.0.unwrap();
    }
}

fn logs(events: &[RenderEvent]) -> String {
    let lines =
        events.iter().filter_map(|e| if let RenderEvent::Log(l) = e { Some(l.as_str()) } else { None });
    lines.collect::<Vec<_>>().join("\n")
}

#[tokio::test]
async fn renders_and_stays_warm() {
    let rig = Rig::new("ok", quick());
    let info = rig.renderer.probe().await.unwrap();
    assert!(info.available, "{:?}", info.problems);
    assert_eq!(info.version, "0.50.0");
    assert!(info.encoders.is_empty(), "unknown until the game has reported");

    let (result, events) = rig.run(rig.request("job_a"), false).await;
    let outcome = result.unwrap();
    assert_eq!((outcome.encoder.as_str(), outcome.renderer_version.as_str()), ("libx264", "0.50.0"));
    assert!(outcome.substitutions.is_empty());
    assert!(outcome.timing.startup_ms.is_some());
    assert_eq!(outcome.timing.export_ms, Some(3));
    assert!(matches!(events[0], RenderEvent::Preparing));
    assert_eq!(events.iter().filter(|e| matches!(e, RenderEvent::Rendering)).count(), 1);
    let frames: Vec<_> = events
        .iter()
        .filter_map(|e| if let RenderEvent::Progress(p) = e { p.frames_done } else { None })
        .collect();
    assert_eq!(frames, [0, 30, 60, 60]);
    assert_eq!(outcome.frames, None);
    let log = logs(&events);
    assert!(log.contains("fake game starting") && log.contains("[bridge/info] Loading"), "{log}");

    let (result, _) = rig.run(rig.request("job_b"), false).await;
    assert_eq!(result.unwrap().timing.startup_ms, None);
    let mut other_replay = rig.request("job_c");
    other_replay.offer.inputs.get_mut("replay").unwrap().digest = Digest::of(b"another");
    rig.run(other_replay, false).await.0.unwrap();
    rig.renderer.shutdown().await.unwrap();
    assert_eq!(
        rig.notes(),
        ["launch", "start job_a warmup=60", "start job_b warmup=0", "start job_c warmup=60", "shutdown"]
    );
    assert_eq!(rig.renderer.probe().await.unwrap().encoders, ["h264_fast", "libx264", "prores_ks"]);
}

#[tokio::test]
async fn speed_keyframes_change_the_expected_length() {
    let rig = Rig::new("half_speed", quick());
    // Nothing in this editor state explains twice the frames.
    let plain = rig.run(rig.request("job_a"), false).await.0.unwrap();
    assert_eq!((plain.frames, plain.substitutions.len()), (None, 0));
    for (job, track) in [("job_b", "SPEED"), ("job_c", "TIMELAPSE"), ("job_d", "FREEZE")] {
        let state = format!(r#"{{"scenes":[{{"keyframeTracks":[{{"keyframeType":"{track}"}}]}}]}}"#);
        write(&rig.dir.path().join("editor.json"), state);
        let outcome = rig.run(rig.request(job), false).await.0.unwrap();
        assert_eq!(outcome.frames, Some(120), "{track}");
        assert_eq!(
            outcome.substitutions,
            ["Keyframes for speed, timelapse or freeze change the length from 60 to 120 frames."]
        );
    }
}

#[tokio::test]
async fn a_new_revision_restarts_the_client() {
    let rig = Rig::new("ok", quick());
    rig.run(rig.request("job_a"), false).await.0.unwrap();
    let mut changed = rig.request("job_b");
    changed.revision.spec.export.encoder = EncoderPolicy::PreferHardware;
    changed.revision.digest = changed.revision.spec.digest();
    assert_eq!(rig.run(changed, false).await.0.unwrap().encoder, "h264_fast");
    assert_eq!(
        rig.notes(),
        ["launch", "start job_a warmup=60", "shutdown", "launch", "start job_b warmup=60"]
    );
}

#[tokio::test]
async fn a_wrong_token_is_refused_and_does_not_block_the_bridge() {
    let rig = Rig::new("wrong_token", quick());
    rig.run(rig.request("job_a"), false).await.0.unwrap();
    assert!(rig.notes().contains(&"intruder read 0".to_owned()), "{:?}", rig.notes());
}

#[tokio::test]
async fn stale_messages_are_ignored() {
    let rig = Rig::new("stale", quick());
    let (result, events) = rig.run(rig.request("job_a"), false).await;
    assert_eq!(result.unwrap().encoder, "libx264");
    assert!(!events.iter().any(|e| matches!(e, RenderEvent::Progress(p) if p.frames_done == Some(99))));
}

#[tokio::test]
async fn a_crash_after_acceptance_is_a_crash() {
    let rig = Rig::new("crash", quick());
    let (result, events) = rig.run(rig.request("job_a"), false).await;
    let error = result.unwrap_err();
    assert_eq!(error.code, ErrorCode::RendererCrashed);
    assert!(error.retryable && error.message.contains("134"), "{error:?}");
    assert!(logs(&events).contains("simulated crash"));
    // The next attempt gets a fresh client.
    rig.run(rig.request("job_a"), false).await.0.unwrap_err();
    assert_eq!(rig.notes().iter().filter(|n| *n == "launch").count(), 2);
}

#[tokio::test]
async fn completion_counts_even_if_the_game_exits_right_after() {
    let rig = Rig::new("exit_after_completion", quick());
    rig.run(rig.request("job_a"), false).await.0.unwrap();
}

#[tokio::test]
async fn cancellation_keeps_a_client_that_confirms() {
    let rig = Rig::new("wait_for_cancel", quick());
    for job in ["job_a", "job_b"] {
        let (result, _) = rig.run(rig.request(job), true).await;
        assert_eq!(result.unwrap_err().code, ErrorCode::Cancelled);
    }
    assert_eq!(rig.notes().iter().filter(|n| *n == "launch").count(), 1);
}

#[tokio::test]
async fn cancellation_kills_a_client_that_does_not_answer() {
    let rig = Rig::new("ignore_cancel", quick());
    let (result, _) = rig.run(rig.request("job_a"), true).await;
    assert_eq!(result.unwrap_err().code, ErrorCode::Cancelled);
    rig.run(rig.request("job_b"), true).await.0.unwrap_err();
    assert_eq!(rig.notes().iter().filter(|n| *n == "launch").count(), 2);
}

#[tokio::test]
async fn every_wait_has_a_limit() {
    let short = Duration::from_millis(300);
    for (mode, timeouts, message) in [
        ("never_connects", Timeouts { startup: short, ..quick() }, "become ready"),
        ("no_accept", Timeouts { accept: short, ..quick() }, "did not accept"),
        ("stall", Timeouts { progress: short, ..quick() }, "no progress"),
        ("silent", Timeouts { ping: short / 6, silence: short, ..quick() }, "stopped responding"),
    ] {
        let rig = Rig::new(mode, timeouts);
        let error = rig.run(rig.request("job_a"), false).await.0.unwrap_err();
        assert_eq!(error.code, ErrorCode::Timeout, "{mode}: {error:?}");
        assert!(error.message.contains(message), "{mode}: {error:?}");
    }
}

#[tokio::test]
async fn startup_problems_are_specific() {
    let (ours, theirs) = (BRIDGE_VERSION.to_string(), (BRIDGE_VERSION + 1).to_string());
    for (mode, code, versions) in [
        ("exit_early", ErrorCode::RendererCrashed, None),
        ("old_bridge", ErrorCode::ProtocolMismatch, Some((ours.as_str(), theirs.as_str()))),
        ("old_flashback", ErrorCode::ProfileMismatch, Some(("0.50.0", "0.43.5"))),
    ] {
        let rig = Rig::new(mode, quick());
        let error = rig.run(rig.request("job_a"), false).await.0.unwrap_err();
        assert_eq!(error.code, code, "{mode}: {error:?}");
        let found = error.required.as_deref().zip(error.available.as_deref());
        assert_eq!(found, versions, "{mode}");
        // Whoever built from source has nothing to reinstall.
        let advice = error.message.contains("If you built it from source");
        assert_eq!(advice, mode == "old_bridge", "{error:?}");
    }
}

#[tokio::test]
async fn failures_carry_codes_but_no_paths() {
    let rig = Rig::new("fail", quick());
    let (result, events) = rig.run(rig.request("job_a"), false).await;
    let error = result.unwrap_err();
    assert_eq!(error.code, ErrorCode::InvalidInput);
    assert!(!error.to_string().contains("/srv") && !error.retryable, "{error:?}");
    assert!(logs(&events).contains("/srv/secret"), "the raw message belongs in the log");
}

#[tokio::test]
async fn completion_without_a_file_is_not_success() {
    let rig = Rig::new("lie", quick());
    let error = rig.run(rig.request("job_a"), false).await.0.unwrap_err();
    assert_eq!(error.code, ErrorCode::OutputInvalid);
}

#[tokio::test]
async fn impossible_settings_keep_the_client() {
    let rig = Rig::new("ok", quick());
    let mut request = rig.request("job_a");
    request.offer.manifest.settings.encoder = Some("h264_nvenc".into());
    let error = rig.run(request, false).await.0.unwrap_err();
    assert_eq!(error.code, ErrorCode::UnsupportedSetting);
    assert_eq!(error.available.as_deref(), Some("h264_fast, libx264"));
    let mut request = rig.request("job_b");
    request.offer.manifest.settings.width = 8000;
    assert_eq!(rig.run(request, false).await.0.unwrap_err().code, ErrorCode::UnsupportedSetting);
    rig.run(rig.request("job_c"), false).await.0.unwrap();
    assert_eq!(rig.notes(), ["launch", "start job_c warmup=60"]);
}

#[tokio::test]
async fn an_existing_output_is_never_touched() {
    let rig = Rig::new("ok", quick());
    let request = rig.request("job_a");
    write(&request.output, "earlier take");
    let (tx, _rx) = mpsc::channel(64);
    let (_stop, cancel) = watch::channel(false);
    let output = request.output.clone();
    let error = rig.renderer.render(request, tx, cancel).await.unwrap_err();
    assert_eq!(error.code, ErrorCode::DestinationExists);
    assert_eq!(std::fs::read(output).unwrap(), b"earlier take");
}

#[tokio::test]
async fn probe_lists_exact_problems() {
    let rig = Rig::new("ok", quick());
    let root = rig.dir.path().join("launcher");
    flashback_jar(&root.join("mods/flashback.jar"), "0.43.5");
    std::fs::remove_file(root.join("assets/objects/ab/abcd")).unwrap();
    std::fs::remove_file(root.join("libraries/org/example/game/1/game-1.jar")).unwrap();
    write(&rig.dir.path().join("jdk/release"), "JAVA_VERSION=\"21.0.3\"\n");
    std::fs::remove_file(rig.dir.path().join("bridge.jar")).unwrap();
    let info = rig.renderer.probe().await.unwrap();
    assert!(!info.available);
    let found: Vec<_> =
        info.problems.iter().map(|p| (p.code, p.required.as_deref(), p.available.as_deref())).collect();
    assert_eq!(
        found,
        [
            (ErrorCode::DependencyMissing, None, None), // bridge
            (ErrorCode::DependencyMissing, None, None), // library
            (ErrorCode::DependencyMissing, None, None), // asset
            (ErrorCode::ProfileMismatch, Some("25"), Some("21")),
            (ErrorCode::ProfileMismatch, Some("0.43.6 to 0.50.0"), Some("0.43.5")),
        ]
    );
    std::fs::remove_file(root.join("mods/flashback.jar")).unwrap();
    let info = rig.renderer.probe().await.unwrap();
    assert_eq!(info.problems.last().unwrap().code, ErrorCode::DependencyMissing);
    assert!(rig.notes().is_empty(), "probing must not launch anything");
    let text = serde_json::to_string(&info).unwrap();
    assert!(!text.contains(rig.dir.path().to_str().unwrap()), "{text}");
}

fn with_scene(mut request: RenderRequest, change: impl FnOnce(&mut Value)) -> RenderRequest {
    let mut scene = json!({
        "version": 1, "required": true,
        "data": {"provider": "com.example.staging", "provider_api": 2, "options": {"actor_speed": 0.85}},
        "assets": {"cast": "scene/cast.tsv"}
    });
    change(&mut scene);
    let scene = serde_json::from_value(scene).unwrap();
    request.offer.manifest.extensions.insert("dev.frameport.scene".into(), scene);
    let cast = request.job_dir.join("cast.tsv");
    write(&cast, "a line");
    request.inputs.insert("ext/dev.frameport.scene/cast".into(), cast);
    request
}

#[tokio::test]
async fn a_scene_reaches_its_provider() {
    let rig = Rig::new("ok", quick());
    let files = rig.dir.path().join("files");
    std::fs::create_dir(&files).unwrap();
    assert_eq!(rig.renderer.probe().await.unwrap().extensions["dev.frameport.scene"], 1);

    let outcome = rig.run(with_scene(rig.request("job_a"), |_| {}), false).await.0.unwrap();
    let seen: Value = serde_json::from_slice(&std::fs::read(files.join("scene.json")).unwrap()).unwrap();
    let cast = rig.dir.path().join("cast.tsv");
    let expected = json!({
        "provider": "com.example.staging", "provider_api": 2, "options": {"actor_speed": 0.85},
        "assets": {"cast": cast}
    });
    assert_eq!(seen, expected);
    let scene = outcome.scene.unwrap();
    assert_eq!((scene.mod_id.as_str(), scene.assets), ("staging", 1));
    assert_eq!(scene.warnings, ["The scene has a warning. See the job log."]);

    // A new scene has to settle, even if the replay is still open.
    rig.run(with_scene(rig.request("job_b"), |_| {}), false).await.0.unwrap();
    let plain = rig.run(rig.request("job_c"), false).await.0.unwrap();
    assert_eq!(plain.scene, None);
    let mut asked = rig.request("job_d");
    asked.offer.manifest.settings.warmup_frames = Some(9);
    rig.run(asked, false).await.0.unwrap();
    assert_eq!(
        rig.notes()[1..],
        ["start job_a warmup=60", "start job_b warmup=60", "start job_c warmup=0", "start job_d warmup=9"]
    );
}

#[tokio::test]
async fn a_scene_that_no_mod_can_stage_never_renders_quietly() {
    let rig = Rig::new("ok", quick());
    type Change = fn(&mut Value);
    let cases: [(Change, &str); 4] = [
        (|s| s["data"]["provider"] = json!("com.example.missing"), "No mod in the profile"),
        (|s| s["data"]["provider"] = json!("com.example.old"), "another version of Frameport"),
        (|s| s["data"]["provider"] = json!("com.example.twice"), "both offer"),
        (|s| s["data"]["provider_api"] = json!(3), "does not read this version"),
    ];
    for (index, (change, message)) in cases.into_iter().enumerate() {
        let error = rig.run(with_scene(rig.request("job_a"), change), false).await.0.unwrap_err();
        assert_eq!(error.code, ErrorCode::UnsupportedExtension);
        assert!(error.message.contains(message), "{error:?}");

        let optional = |scene: &mut Value| {
            change(scene);
            scene["required"] = json!(false);
        };
        let outcome =
            rig.run(with_scene(rig.request(&format!("job_{index}")), optional), false).await.0.unwrap();
        assert_eq!(outcome.scene, None);
        assert!(outcome.substitutions[0].contains("was left out"), "{:?}", outcome.substitutions);
    }
    let rig = Rig::new("no_scenes", quick());
    let error = rig.run(with_scene(rig.request("job_a"), |_| {}), false).await.0.unwrap_err();
    assert!(error.message.contains("too old for scenes"), "{error:?}");
}

#[tokio::test]
async fn a_shot_can_override_the_export_settings() {
    let rig = Rig::new("ok", quick());
    let mut request = rig.request("job_a");
    request.output.set_extension("mov");
    request.offer.manifest.output.format = OutputFormat::Mov;
    request.offer.manifest.settings.codec = Some(VideoCodec::Prores);
    // The profile's own encoder is for another codec.
    request.revision.spec.export.encoder = EncoderPolicy::Exact("libx264".into());
    assert_eq!(rig.run(request, false).await.0.unwrap().encoder, "prores_ks");

    let mut request = rig.request("job_b");
    request.offer.manifest.settings.codec = Some(VideoCodec::Prores);
    assert_eq!(rig.run(request, false).await.0.unwrap_err().code, ErrorCode::InvalidManifest);
}
