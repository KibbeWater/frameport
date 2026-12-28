//! Renders through Flashback inside an isolated Minecraft client.

mod card;
mod launch;
mod session;

pub use session::Timeouts;

use crate::{
    job::{OutputGuard, cancelled, cancelled_error, check_request, emit},
    monitor::{Monitor, Sample},
    protocol::{EncoderInfo, Hello, JobKey, SceneProvider, StartJob, StartScene},
    sleep::SleepGuard,
    spare::{Record, Room},
};
use async_trait::async_trait;
use card::{Card, Reach, Stage as Progressed};
use frameport_core::{
    Digest, Error, ErrorCode, RENDERER_FLASHBACK, Result, Stage,
    api::{FlashbackSetup, SpareGame},
    job::{Timing, Usage},
    peer::RendererInfo,
    profile::{EncoderPolicy, ProfileRevision, VideoCodec},
    scene::{self, SceneData},
    supports_flashback,
    traits::{RenderEvent, RenderOutcome, RenderRequest, Renderer},
};
use futures::future::join_all;
use launch::{
    Installation, Java, LaunchOptions, Platform, Wanted, dependency, find_mod, mismatch, same_version,
    version_order,
};
use session::{Completion, LogSink, Rendezvous, Session};
use std::{
    collections::{BTreeMap, btree_map::Entry},
    convert::Infallible,
    path::{Path, PathBuf},
    sync::{Arc, Mutex as StdMutex, MutexGuard, PoisonError},
    time::Instant,
};
use tokio::{
    sync::{Mutex, mpsc, watch},
    time::{MissedTickBehavior, interval},
};

/// The versions the bridge is built against.
const MINECRAFT: &str = "26.3";
const FLASHBACK: &str = frameport_core::FLASHBACK_VERSIONS;
const MIN_LOADER: &str = "0.19.5";
const FLASHBACK_ID: &str = "flashback";
const REPLACE_BRIDGE: &str = "Reinstall Frameport. If you built it from source, build the bridge mod too and put frameport-bridge.jar next to the program.";
/// Keyframe types that change how many frames an export has.
const TIME_KEYFRAMES: [&str; 3] = ["SPEED", "TIMELAPSE", "FREEZE"];
/// Largest texture any supported GPU offers. Lowered once the game reports.
const MAX_TEXTURE: u32 = 16_384;

#[derive(Clone, Debug)]
pub struct FlashbackConfig {
    pub setup: FlashbackSetup,
    /// The bridge mod shipped with Frameport.
    pub bridge_jar: PathBuf,
    /// Private writable directory for natives, asset links and the
    /// connection file. Survives between launches.
    pub runtime_dir: PathBuf,
    pub prevent_sleep: bool,
    /// Starts the game without a visible window, where that is known to work.
    pub hide_window: bool,
    pub spare_game: SpareGame,
    pub timeouts: Timeouts,
}

impl FlashbackConfig {
    pub fn new(setup: FlashbackSetup, bridge_jar: PathBuf, runtime_dir: PathBuf) -> Self {
        Self {
            setup,
            bridge_jar,
            runtime_dir,
            prevent_sleep: true,
            hide_window: true,
            spare_game: SpareGame::default(),
            timeouts: Timeouts::default(),
        }
    }
}

/// Facts only a running game can report.
#[derive(Clone)]
struct Capabilities {
    encoders: Vec<EncoderInfo>,
    max_texture_size: u32,
}

struct Client {
    session: Session,
    revision: Digest,
    /// The `instance_dir` of the requests it was started for.
    instance_dir: PathBuf,
    /// The replay whose shaders and textures are already loaded.
    replay: Option<Digest>,
    /// Frees the directory once the game is gone.
    _place: Place,
}

/// A game directory in use, and the process in it. Two games never share one.
struct Place {
    dir: PathBuf,
    taken: Arc<Places>,
}

type Places = StdMutex<BTreeMap<PathBuf, Option<u32>>>;

impl Place {
    fn take(taken: &Arc<Places>, dir: &Path) -> Option<Self> {
        match lock(taken).entry(dir.to_owned()) {
            Entry::Occupied(_) => None,
            Entry::Vacant(free) => {
                free.insert(None);
                Some(Self { dir: dir.to_owned(), taken: taken.clone() })
            }
        }
    }

    fn is_used_by(&self, process: Option<u32>) {
        lock(&self.taken).insert(self.dir.clone(), process);
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        lock(&self.taken).remove(&self.dir);
    }
}

fn lock<T>(mutex: &StdMutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One finished export and what it was made with.
struct Shot {
    done: Completion,
    encoder: String,
    substitutions: Vec<String>,
    version: String,
    startup_ms: Option<u64>,
    usage: Option<Usage>,
}

pub struct FlashbackRenderer {
    config: FlashbackConfig,
    platform: Platform,
    /// Open games that no render is using.
    idle: StdMutex<Vec<Client>>,
    places: Arc<Places>,
    /// Held during an export, so exports never overlap.
    card: Mutex<()>,
    capabilities: StdMutex<Option<Capabilities>>,
    /// Opened with the first export.
    monitor: Arc<StdMutex<Option<Monitor>>>,
    memory: StdMutex<Room>,
    /// Whether a second game may load the next shot now.
    room: watch::Sender<bool>,
}

impl FlashbackRenderer {
    pub fn new(config: FlashbackConfig) -> Self {
        Self {
            config,
            platform: Platform::host(),
            idle: StdMutex::default(),
            places: Arc::default(),
            card: Mutex::new(()),
            capabilities: StdMutex::new(None),
            monitor: Arc::default(),
            memory: StdMutex::default(),
            room: watch::Sender::new(false),
        }
    }

    fn known_capabilities(&self) -> Option<Capabilities> {
        lock(&self.capabilities).clone()
    }

    /// An open game that fits the request, and the ones that fit nothing any more.
    fn take_idle(&self, request: &RenderRequest) -> (Option<Client>, Vec<Client>) {
        let mut idle = lock(&self.idle);
        let (mut usable, stale): (Vec<_>, Vec<_>) = idle.drain(..).partition(|c| {
            c.revision == request.revision.digest
                && c.instance_dir == request.instance_dir
                && c.session.is_alive()
        });
        let replay = request.offer.inputs.get("replay").map(|i| &i.digest);
        let best = usable.iter().position(|c| c.replay.is_some() && c.replay.as_ref() == replay).unwrap_or(0);
        let chosen = (!usable.is_empty()).then(|| usable.remove(best));
        idle.extend(usable);
        (chosen, stale)
    }

    /// Reuses an open game when one still fits, or starts a new one. Returns
    /// the startup time of a new one.
    async fn client(
        &self,
        request: &RenderRequest,
        card: &mut Card<'_>,
        events: &mpsc::Sender<RenderEvent>,
        cancel: &mut watch::Receiver<bool>,
    ) -> Result<(Client, Option<u64>)> {
        let place = loop {
            let (found, stale) = self.take_idle(request);
            join_all(stale.into_iter().map(|c| c.session.stop(&self.config.timeouts))).await;
            if let Some(client) = found {
                client.session.log.attach(Some(events.clone()));
                return Ok((client, None));
            }
            let mut dirs = std::iter::once(&request.instance_dir).chain(&request.spare_dir);
            match dirs.find_map(|dir| Place::take(&self.places, dir)) {
                Some(place) => break place,
                // The other render is over once this one has the card.
                None if !card.taken() => tokio::select! {
                    () = card.take() => {}
                    () = cancelled(cancel) => return Err(cancelled_error()),
                },
                None => return Err(Error::internal("Every game directory is in use.")),
            }
        };
        let started = Instant::now();
        let mut config = self.config.clone();
        if request.spare_dir.as_ref() == Some(&place.dir) {
            emit(events, RenderEvent::Log("Starting a spare game for the next shots.".into())).await;
            config.runtime_dir.push("spare");
        }
        create_private_dir(&self.config.runtime_dir)?;
        create_private_dir(&config.runtime_dir)?;
        let rendezvous = Rendezvous::open(&config.runtime_dir).await?;
        let spec = {
            let platform = self.platform;
            let (revision, instance) = (request.revision.clone(), place.dir.clone());
            let connection_file = rendezvous.connection_file().to_owned();
            blocking(move || prepare_launch(&config, platform, &revision, &instance, &connection_file))
                .await??
        };
        let log = LogSink::default();
        log.attach(Some(events.clone()));
        let session = Session::start(&spec, rendezvous, log, &self.config.timeouts, cancel).await?;
        place.is_used_by(session.id());
        if let Err(e) = check_versions(&session.hello, &request.revision) {
            session.kill().await;
            return Err(e);
        }
        *lock(&self.capabilities) = Some(Capabilities {
            encoders: session.hello.encoders.clone(),
            max_texture_size: session.hello.max_texture_size,
        });
        let client = Client {
            session,
            revision: request.revision.digest.clone(),
            instance_dir: request.instance_dir.clone(),
            replay: None,
            _place: place,
        };
        Ok((client, Some(started.elapsed().as_millis() as u64)))
    }

    /// Renders with one game. Without the card it loads the shot and waits.
    async fn shot(
        &self,
        request: &RenderRequest,
        card: &mut Card<'_>,
        events: &mpsc::Sender<RenderEvent>,
        cancel: &mut watch::Receiver<bool>,
    ) -> Result<Shot> {
        // While the client is in here, dropping this future kills it.
        let (mut client, startup_ms) = self
            .client(request, card, events, cancel)
            .await
            .map_err(|e| if e.stage == Stage::Render { e } else { e.at(Stage::Prepare) })?;
        let (mut start, substitutions) = match plan(request, &client) {
            Ok(plan) => plan,
            Err(e) => {
                client.session.log.attach(None);
                lock(&self.idle).push(client);
                return Err(e);
            }
        };
        start.hold = !card.taken();
        let (replay, encoder) = (start.replay_digest.clone(), start.encoder.clone());
        let progressed = Progressed::default();
        let mut record = Record::default();
        let own = client.session.id();
        let ending = tokio::select! {
            ending = client.session.run(start, card, &progressed, events, cancel, &self.config.timeouts) => ending,
            never = self.measure(request, &progressed, own, &mut record, events) => match never {},
        };
        client.session.log.attach(None);
        let version = client.session.hello.versions.flashback.clone();
        // Beside another open game, this one would only take memory from it.
        let surplus = lock(&self.memory).is_blocked() && lock(&self.places).len() > 1;
        if ending.client_usable && surplus {
            client.session.stop(&self.config.timeouts).await;
        } else if ending.client_usable {
            client.replay = ending.result.is_ok().then_some(replay);
            lock(&self.idle).push(client);
        } else {
            client.session.kill().await;
        }
        let done = ending.result?;
        Ok(Shot { done, encoder, substitutions, version, startup_ms, usage: record.finish() })
    }

    /// Watches the computer while `request` has the graphics card, and says
    /// when there is room for a second game.
    async fn measure(
        &self,
        request: &RenderRequest,
        progressed: &Progressed,
        own: Option<u32>,
        record: &mut Record,
        events: &mpsc::Sender<RenderEvent>,
    ) -> Infallible {
        let heap = u64::from(request.revision.spec.runtime.memory_mb) << 20;
        let mut ticks = interval(self.config.timeouts.sample);
        ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut told = false;
        loop {
            ticks.tick().await;
            let reach = progressed.get();
            if reach == Reach::Waiting {
                continue;
            }
            let games: Vec<u32> = lock(&self.places).values().flatten().copied().collect();
            let sample = self.sample(games.clone()).await;
            let mut note = None;
            let allowed = {
                let mut memory = lock(&self.memory);
                if let Some(sample) = sample.as_ref().filter(|_| reach == Reach::Exporting) {
                    record.add(sample);
                    if memory.observe(sample, own) {
                        note = Some(
                            "The graphics memory is full, so there is no spare game from now on.".into(),
                        );
                    }
                }
                memory.check(self.config.spare_game, sample.as_ref(), heap, games.len())
            };
            let allowed = allowed.unwrap_or_else(|reason| {
                note = note.take().or((!told).then_some(reason));
                false
            });
            self.room.send_if_modified(|room| std::mem::replace(room, allowed) != allowed);
            if let Some(note) = note {
                told = true;
                emit(events, RenderEvent::Log(note)).await;
            }
        }
    }

    async fn sample(&self, games: Vec<u32>) -> Option<Sample> {
        let monitor = self.monitor.clone();
        let sample = blocking(move || {
            let mut monitor = lock(&monitor);
            if monitor.is_none() {
                *monitor = Monitor::open();
            }
            monitor.as_mut().map(|m| m.sample(&games))
        });
        sample.await.ok().flatten()
    }
}

#[async_trait]
impl Renderer for FlashbackRenderer {
    fn id(&self) -> &str {
        RENDERER_FLASHBACK
    }

    async fn probe(&self) -> Result<RendererInfo> {
        let (config, platform) = (self.config.clone(), self.platform);
        let (version, problems) = blocking(move || inspect(&config, platform)).await?;
        let known = self.known_capabilities();
        let max = known.as_ref().map_or(MAX_TEXTURE, |c| c.max_texture_size.min(MAX_TEXTURE));
        Ok(RendererInfo {
            id: RENDERER_FLASHBACK.into(),
            version: version.unwrap_or_else(|| "unknown".into()),
            available: problems.is_empty(),
            problems,
            encoders: known.map_or_else(Vec::new, |c| c.encoders.into_iter().map(|e| e.name).collect()),
            extensions: BTreeMap::from([(scene::EXTENSION.into(), scene::VERSION)]),
            max_width: max,
            max_height: max,
            reports_frames: true,
        })
    }

    async fn render(
        &self,
        request: RenderRequest,
        events: mpsc::Sender<RenderEvent>,
        mut cancel: watch::Receiver<bool>,
    ) -> Result<RenderOutcome> {
        let started = Instant::now();
        emit(&events, RenderEvent::Preparing).await;
        check_request(&request, &[(scene::EXTENSION, scene::VERSION)])?;
        let has_scene = scene::of(&request.offer.manifest).is_some();
        for name in request.offer.manifest.extensions.keys() {
            if has_scene && name == scene::EXTENSION {
                continue;
            }
            emit(&events, RenderEvent::Log(format!("The optional extension '{name}' was ignored."))).await;
        }
        let length_may_change = has_time_keyframes(&request)?;
        let guard = OutputGuard::new(&request.output)?;
        let _awake = if self.config.prevent_sleep { keep_awake(&events).await } else { None };
        if *cancel.borrow() {
            return Err(cancelled_error());
        }

        let mut card = Card::new(&self.card, &self.room);
        let ahead = !card.taken();
        let mut shot = self.shot(&request, &mut card, &events, &mut cancel).await;
        if ahead && !card.taken() && shot.as_ref().is_err_and(is_game_failure) {
            // Nobody asked for the second game, so the shot must not suffer from it.
            let line = "The spare game failed. The shot is rendered again without one.";
            emit(&events, RenderEvent::Log(line.into())).await;
            tokio::select! {
                () = card.take() => {}
                () = cancelled(&mut cancel) => return Err(cancelled_error()),
            }
            // The first game is still open and does the rest alone.
            lock(&self.memory).block();
            self.room.send_replace(false);
            let _ = std::fs::remove_file(&request.output);
            shot = self.shot(&request, &mut card, &events, &mut cancel).await;
        } else if shot.as_ref().is_err_and(is_game_failure) && !lock(&self.places).is_empty() {
            // The other game may have taken the memory that this one needed.
            lock(&self.memory).block();
        }
        let Shot { done, encoder, mut substitutions, version, startup_ms, usage } = shot?;
        check_output(&request.output, &done)?;
        if done.encoder != encoder {
            substitutions.push(format!("{} was used instead of {encoder}.", done.encoder));
        }
        substitutions.extend(done.substitutions);
        // Without a reason in the shot, another total is a defect that the
        // check of the file has to find.
        let planned = request.offer.manifest.settings.frame_count();
        let frames = (length_may_change && done.frames != planned).then_some(done.frames);
        if let Some(frames) = frames {
            substitutions.push(format!(
                "Keyframes for speed, timelapse or freeze change the length from {planned} to {frames} frames."
            ));
        }
        guard.keep();
        Ok(RenderOutcome {
            renderer_version: version,
            encoder: done.encoder,
            substitutions,
            frames,
            applied: done.applied,
            scene: done.scene,
            timing: Timing {
                startup_ms,
                load_ms: done.timings.load_ms,
                held_ms: done.timings.held_ms,
                warmup_ms: done.timings.warmup_ms,
                export_ms: done.timings.export_ms,
                total_ms: Some(started.elapsed().as_millis() as u64),
                ..Timing::default()
            },
            usage,
        })
    }

    fn room(&self) -> watch::Receiver<bool> {
        self.room.subscribe()
    }

    /// Waits for an active render, so cancel that one first.
    async fn shutdown(&self) -> Result<()> {
        let _card = self.card.lock().await;
        let idle: Vec<_> = lock(&self.idle).drain(..).collect();
        join_all(idle.into_iter().map(|c| c.session.stop(&self.config.timeouts))).await;
        Ok(())
    }
}

/// Whether the game itself went wrong, not the shot.
fn is_game_failure(error: &Error) -> bool {
    matches!(error.code, ErrorCode::RendererCrashed | ErrorCode::Timeout)
}

async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|_| Error::internal("A renderer check stopped unexpectedly.").at(Stage::Prepare))
}

/// Looks for the names only. Flashback reads JSON less strictly than others.
fn has_time_keyframes(request: &RenderRequest) -> Result<bool> {
    let Some(path) = request.inputs.get("editor_state") else { return Ok(false) };
    let state = std::fs::read(path).map_err(|e| Error::from(e).at(Stage::Prepare))?;
    let state = String::from_utf8_lossy(&state);
    Ok(TIME_KEYFRAMES.iter().any(|name| state.contains(&format!("\"{name}\""))))
}

/// The display must stay on too: Minecraft stops drawing without one.
async fn keep_awake(events: &mpsc::Sender<RenderEvent>) -> Option<SleepGuard> {
    match SleepGuard::acquire() {
        Ok(guard) => Some(guard),
        Err(e) => {
            let line = format!("Sleep could not be prevented during this render: {}.", e.kind());
            emit(events, RenderEvent::Log(line)).await;
            None
        }
    }
}

fn create_private_dir(dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    std::fs::set_permissions(dir, std::os::unix::fs::PermissionsExt::from_mode(0o700))?;
    Ok(())
}

/// Everything wrong with the setup, without starting anything.
fn inspect(config: &FlashbackConfig, platform: Platform) -> (Option<String>, Vec<Error>) {
    let mut problems = Vec::new();
    if !config.bridge_jar.is_file() {
        problems.push(missing_bridge());
    }
    let wanted = Wanted { minecraft: MINECRAFT, loader: None };
    let installation = match Installation::find(Path::new(&config.setup.source_instance), wanted, platform) {
        Ok(installation) => installation,
        Err(e) => {
            problems.push(e);
            return (None, problems);
        }
    };
    if version_order(&installation.loader) < version_order(MIN_LOADER) {
        problems.push(
            mismatch("The source instance needs a newer Fabric Loader.")
                .versions(MIN_LOADER, &installation.loader),
        );
    }
    problems.extend(installation.missing_files());
    problems.extend(find_java(config, &installation).err());
    let flashback = find_mod(&installation.mods_dir, FLASHBACK_ID).map(|m| m.version);
    match &flashback {
        None => problems.push(
            dependency("Flashback is not installed in the source instance. Install it there first.")
                .versions(FLASHBACK, "none"),
        ),
        Some(version) if !supports_flashback(version) => problems.push(
            mismatch("The source instance has a Flashback version that does not work here.")
                .versions(FLASHBACK, version),
        ),
        Some(_) => {}
    }
    (flashback, problems)
}

fn missing_bridge() -> Error {
    dependency(format!("The Frameport bridge mod is missing. {REPLACE_BRIDGE}"))
}

fn find_java(config: &FlashbackConfig, installation: &Installation) -> Result<Java> {
    let configured = config.setup.java_executable.as_ref().map(Path::new);
    Java::find(configured, &installation.java_candidates, installation.java_major)
}

fn prepare_launch(
    config: &FlashbackConfig,
    platform: Platform,
    revision: &ProfileRevision,
    instance_dir: &Path,
    connection_file: &Path,
) -> Result<crate::process::LaunchSpec> {
    let runtime = &revision.spec.runtime;
    if runtime.minecraft != MINECRAFT {
        return Err(mismatch("This Frameport version renders a different Minecraft version.")
            .versions(&runtime.minecraft, MINECRAFT));
    }
    if !config.bridge_jar.is_file() {
        return Err(missing_bridge());
    }
    let wanted = Wanted { minecraft: MINECRAFT, loader: Some(&runtime.fabric_loader) };
    let installation = Installation::find(Path::new(&config.setup.source_instance), wanted, platform)?;
    if installation.java_major != runtime.java_major {
        return Err(mismatch("The profile asks for a Java version this Minecraft does not use.")
            .versions(runtime.java_major.to_string(), installation.java_major.to_string()));
    }
    if let Some(problem) = installation.missing_files().into_iter().next() {
        return Err(problem);
    }
    let java = find_java(config, &installation)?;
    if find_mod(&instance_dir.join("mods"), FLASHBACK_ID).is_none() {
        return Err(dependency(
            "Flashback is missing from the prepared instance. Synchronize the profile again.",
        )
        .versions(FLASHBACK, "none"));
    }
    installation.launch_spec(
        &LaunchOptions {
            java: &java,
            instance_dir: &std::path::absolute(instance_dir)?,
            runtime_dir: &std::path::absolute(&config.runtime_dir)?,
            connection_file: &std::path::absolute(connection_file)?,
            bridge_jar: &std::path::absolute(&config.bridge_jar)?,
            memory_mb: runtime.memory_mb,
            hide_window: config.hide_window,
            extra_jvm_args: &config.setup.extra_jvm_args,
        },
        platform,
    )
}

/// The running game must be the environment the revision describes.
fn check_versions(hello: &Hello, revision: &ProfileRevision) -> Result<()> {
    let v = &hello.versions;
    let runtime = &revision.spec.runtime;
    let mod_version = |id: &str| {
        let entry = revision.spec.mods.iter().find(|m| m.id == id && m.enabled);
        entry.map(|m| m.version.as_str())
    };
    let checks = [
        ("Minecraft", Some(runtime.minecraft.as_str()), Some(&v.minecraft)),
        ("Fabric Loader", Some(runtime.fabric_loader.as_str()), Some(&v.loader)),
        ("Flashback", mod_version(FLASHBACK_ID), Some(&v.flashback)),
        ("Iris", mod_version("iris"), v.iris.as_ref()),
        ("Sodium", mod_version("sodium"), v.sodium.as_ref()),
    ];
    for (name, required, running) in checks {
        let Some(required) = required else { continue };
        if !running.is_some_and(|r| same_version(r, required)) {
            return Err(mismatch(format!("The game started with a different {name} version."))
                .at(Stage::Prepare)
                .versions(required, running.map_or("none", String::as_str)));
        }
    }
    Ok(())
}

/// Resolves the request against what this client can do.
fn plan(request: &RenderRequest, warm: &Client) -> Result<(StartJob, Vec<String>)> {
    let settings = &request.offer.manifest.settings;
    let export = request.offer.manifest.export(&request.revision.spec.export)?;
    let hello = &warm.session.hello;
    let input = |name: &str| {
        request.inputs.get(name).ok_or_else(|| {
            Error::new(ErrorCode::InputMissing, Stage::Prepare, format!("The input '{name}' is missing."))
        })
    };
    let replay_digest =
        request.offer.inputs.get("replay").map(|i| i.digest.clone()).ok_or_else(|| {
            Error::new(ErrorCode::InputMissing, Stage::Prepare, "The replay has no digest.")
        })?;

    let scale = if export.supersampling { 2 } else { 1 };
    let side = settings.width.max(settings.height).saturating_mul(scale);
    if side > hello.max_texture_size {
        return Err(Error::new(
            ErrorCode::UnsupportedSetting,
            Stage::Prepare,
            "The picture is larger than this graphics card can render.",
        )
        .versions(side.to_string(), hello.max_texture_size.to_string()));
    }
    let mut substitutions = Vec::new();
    let encoder = choose_encoder(&hello.encoders, export.codec, &export.encoder, &mut substitutions)?;
    let scene = plan_scene(request, hello, &mut substitutions)?;
    // The previous shot of the same replay has warmed up everything but a new scene.
    let is_warm = warm.replay.as_ref() == Some(&replay_digest) && scene.is_none();
    let warmup_frames = if is_warm && settings.warmup_frames.is_none() { 0 } else { export.warmup_frames };
    let start = StartJob {
        key: JobKey { job_id: request.offer.job_id.clone(), attempt: request.offer.attempt },
        replay_path: std::path::absolute(input("replay")?)?,
        replay_digest,
        editor_state_path: std::path::absolute(input("editor_state")?)?,
        output_path: std::path::absolute(&request.output)?,
        start_tick: settings.start_tick,
        end_tick: settings.end_tick,
        width: settings.width,
        height: settings.height,
        fps: settings.fps,
        bitrate: export.bitrate,
        codec: export.codec,
        encoder,
        audio: settings.audio,
        supersampling: export.supersampling,
        initial_camera: settings.initial_camera,
        warmup_frames,
        transparent: settings.transparent,
        depth_range: settings.depth_range(),
        shaders: request.revision.spec.shader.as_ref().is_some_and(|s| s.enabled),
        files_path: std::path::absolute(&request.files)?,
        camera_track: settings.camera_track,
        scene,
        hold: false,
    };
    Ok((start, substitutions))
}

/// Finds the mod that can stage the shot's scene. An optional scene that no mod
/// can stage is left out.
fn plan_scene(
    request: &RenderRequest,
    hello: &Hello,
    substitutions: &mut Vec<String>,
) -> Result<Option<StartScene>> {
    let Some((extension, data)) = scene::of(&request.offer.manifest) else { return Ok(None) };
    if let Err(e) = find_provider(&data, hello.scene_providers.as_deref()) {
        if extension.required {
            return Err(e);
        }
        substitutions.push(format!("The optional scene was left out. {}", e.message));
        return Ok(None);
    }
    let mut assets = BTreeMap::new();
    for name in extension.assets.keys() {
        match request.inputs.get(&format!("ext/{}/{name}", scene::EXTENSION)) {
            Some(path) => drop(assets.insert(name.clone(), std::path::absolute(path)?)),
            // Only an optional scene gets this far without one.
            None => {
                substitutions.push(format!("The optional scene was left out. It has no asset '{name}'."));
                return Ok(None);
            }
        }
    }
    Ok(Some(StartScene { data, assets }))
}

fn find_provider(data: &SceneData, loaded: Option<&[SceneProvider]>) -> Result<()> {
    let unsupported = |message: String| Error::new(ErrorCode::UnsupportedExtension, Stage::Prepare, message);
    let Some(loaded) = loaded else {
        return Err(unsupported(format!("The bridge mod is too old for scenes. {REPLACE_BRIDGE}")));
    };
    let name = &data.provider;
    let found: Vec<_> = loaded.iter().filter(|p| p.provider == *name).collect();
    match found[..] {
        [] => Err(unsupported(format!(
            "No mod in the profile offers the scene provider '{name}'. Add the mod to the profile."
        ))),
        [one] if one.interface != scene::INTERFACE_VERSION => {
            Err(unsupported(format!("The mod {} was built for another version of Frameport.", one.mod_id))
                .versions(scene::INTERFACE_VERSION.to_string(), one.interface.to_string()))
        }
        [one] if !one.api.contains(&data.provider_api) => {
            let versions: Vec<_> = one.api.iter().map(u32::to_string).collect();
            Err(unsupported(format!("The mod {} does not read this version of its scenes.", one.mod_id))
                .versions(data.provider_api.to_string(), versions.join(", ")))
        }
        [_] => Ok(()),
        [one, other, ..] => Err(unsupported(format!(
            "The mods {} and {} both offer the scene provider '{name}'. Remove one from the profile.",
            one.mod_id, other.mod_id
        ))),
    }
}

/// Picks from the bridge's list, which is ordered best first.
fn choose_encoder(
    encoders: &[EncoderInfo],
    codec: VideoCodec,
    policy: &EncoderPolicy,
    substitutions: &mut Vec<String>,
) -> Result<String> {
    let usable: Vec<&EncoderInfo> = encoders.iter().filter(|e| e.codec == codec).collect();
    let names = || usable.iter().map(|e| e.name.as_str()).collect::<Vec<_>>().join(", ");
    let unsupported = |message: &str, required: &str| {
        let available = names();
        Error::new(ErrorCode::UnsupportedSetting, Stage::Prepare, message)
            .versions(required, if available.is_empty() { "none".into() } else { available })
    };
    let Some(first) = usable.first() else {
        return Err(unsupported("This worker has no encoder for the requested codec.", "any"));
    };
    let hardware = match policy {
        EncoderPolicy::Exact(name) => {
            return match usable.iter().find(|e| e.name == *name) {
                Some(e) => Ok(e.name.clone()),
                None => Err(unsupported("The requested encoder is not available on this worker.", name)),
            };
        }
        EncoderPolicy::PreferSoftware => false,
        EncoderPolicy::PreferHardware => true,
    };
    if codec == VideoCodec::Prores {
        // The fullest of them, and hardly any computer has one in hardware.
        let best = usable.iter().find(|e| e.name == "prores_ks").unwrap_or(first);
        return Ok(best.name.clone());
    }
    // libx264 is the reference for H.264, so it wins over other software.
    let preferred = usable
        .iter()
        .find(|e| !hardware && e.name == "libx264")
        .or_else(|| usable.iter().find(|e| e.hardware == hardware));
    Ok(match preferred {
        Some(e) => e.name.clone(),
        None => {
            let kind = if hardware { "hardware" } else { "software" };
            substitutions.push(format!("No {kind} encoder is available, so {} was used.", first.name));
            first.name.clone()
        }
    })
}

/// A completion message alone proves nothing.
fn check_output(output: &Path, done: &Completion) -> Result<()> {
    let bytes = std::fs::symlink_metadata(output).ok().filter(|m| m.is_file()).map_or(0, |m| m.len());
    if bytes == 0 || bytes != done.output_bytes {
        return Err(Error::new(
            ErrorCode::OutputInvalid,
            Stage::Render,
            "The game reported success, but the video file is missing or incomplete.",
        )
        .versions(format!("{} bytes", done.output_bytes), format!("{bytes} bytes")));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encoder(name: &str, codec: VideoCodec, hardware: bool) -> EncoderInfo {
        EncoderInfo { name: name.into(), codec, hardware }
    }

    #[test]
    fn encoder_choice_is_never_silent() {
        let all = [
            encoder("h264_nvenc", VideoCodec::H264, true),
            encoder("libopenh264", VideoCodec::H264, false),
            encoder("libx264", VideoCodec::H264, false),
            encoder("hevc_nvenc", VideoCodec::H265, true),
        ];
        let pick = |codec, policy| {
            let mut notes = Vec::new();
            choose_encoder(&all, codec, &policy, &mut notes).map(|name| (name, notes.len()))
        };
        use EncoderPolicy::*;
        assert_eq!(pick(VideoCodec::H264, PreferSoftware).unwrap(), ("libx264".into(), 0));
        assert_eq!(pick(VideoCodec::H264, PreferHardware).unwrap(), ("h264_nvenc".into(), 0));
        assert_eq!(pick(VideoCodec::H265, PreferSoftware).unwrap(), ("hevc_nvenc".into(), 1));
        assert_eq!(pick(VideoCodec::H264, Exact("libopenh264".into())).unwrap(), ("libopenh264".into(), 0));
        // Right name, wrong codec.
        let error = pick(VideoCodec::H265, Exact("libx264".into())).unwrap_err();
        assert_eq!(error.available.as_deref(), Some("hevc_nvenc"));
        assert_eq!(pick(VideoCodec::Av1, PreferSoftware).unwrap_err().available.as_deref(), Some("none"));
    }
}
