//! Renders through Flashback inside an isolated Minecraft client.

mod launch;
mod session;

pub use session::Timeouts;

use crate::{
    job::{OutputGuard, cancelled_error, check_request, emit},
    protocol::{EncoderInfo, Hello, JobKey, SceneProvider, StartJob, StartScene},
    sleep::SleepGuard,
};
use async_trait::async_trait;
use frameport_core::{
    Digest, Error, ErrorCode, RENDERER_FLASHBACK, Result, Stage,
    api::FlashbackSetup,
    job::Timing,
    peer::RendererInfo,
    profile::{EncoderPolicy, ProfileRevision, VideoCodec},
    scene::{self, SceneData},
    supports_flashback,
    traits::{RenderEvent, RenderOutcome, RenderRequest, Renderer},
};
use launch::{
    Installation, Java, LaunchOptions, Platform, Wanted, dependency, find_mod, mismatch, same_version,
    version_order,
};
use session::{Completion, LogSink, Rendezvous, Session};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Mutex as StdMutex, PoisonError},
    time::Instant,
};
use tokio::sync::{Mutex, mpsc, watch};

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

struct Warm {
    session: Session,
    revision: Digest,
    instance_dir: PathBuf,
    /// The replay whose shaders and textures are already loaded.
    replay: Option<Digest>,
}

pub struct FlashbackRenderer {
    config: FlashbackConfig,
    platform: Platform,
    /// Locked for the length of a render, so exports never overlap.
    warm: Mutex<Option<Warm>>,
    capabilities: StdMutex<Option<Capabilities>>,
}

impl FlashbackRenderer {
    pub fn new(config: FlashbackConfig) -> Self {
        Self { config, platform: Platform::host(), warm: Mutex::new(None), capabilities: StdMutex::new(None) }
    }

    fn known_capabilities(&self) -> Option<Capabilities> {
        self.capabilities.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Reuses the running client when it still fits, or starts a new one.
    /// Returns the startup time of a new client.
    async fn client(
        &self,
        previous: Option<Warm>,
        request: &RenderRequest,
        events: &mpsc::Sender<RenderEvent>,
        cancel: &mut watch::Receiver<bool>,
    ) -> Result<(Warm, Option<u64>)> {
        if let Some(warm) = previous {
            if warm.revision == request.revision.digest
                && warm.instance_dir == request.instance_dir
                && warm.session.is_alive()
            {
                warm.session.log.attach(Some(events.clone()));
                return Ok((warm, None));
            }
            warm.session.stop(&self.config.timeouts).await;
        }
        let started = Instant::now();
        create_private_dir(&self.config.runtime_dir)?;
        let rendezvous = Rendezvous::open(&self.config.runtime_dir).await?;
        let spec = {
            let (config, platform) = (self.config.clone(), self.platform);
            let (revision, instance) = (request.revision.clone(), request.instance_dir.clone());
            let connection_file = rendezvous.connection_file().to_owned();
            blocking(move || prepare_launch(&config, platform, &revision, &instance, &connection_file))
                .await??
        };
        let log = LogSink::default();
        log.attach(Some(events.clone()));
        let session = Session::start(&spec, rendezvous, log, &self.config.timeouts, cancel).await?;
        if let Err(e) = check_versions(&session.hello, &request.revision) {
            session.kill().await;
            return Err(e);
        }
        *self.capabilities.lock().unwrap_or_else(PoisonError::into_inner) = Some(Capabilities {
            encoders: session.hello.encoders.clone(),
            max_texture_size: session.hello.max_texture_size,
        });
        let warm = Warm {
            session,
            revision: request.revision.digest.clone(),
            instance_dir: request.instance_dir.clone(),
            replay: None,
        };
        Ok((warm, Some(started.elapsed().as_millis() as u64)))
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
        let mut slot = self.warm.lock().await;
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

        // While the client is out of its slot, dropping this future kills it.
        let (mut warm, startup_ms) = self
            .client(slot.take(), &request, &events, &mut cancel)
            .await
            .map_err(|e| if e.stage == Stage::Render { e } else { e.at(Stage::Prepare) })?;
        let (start, mut substitutions) = match plan(&request, &warm) {
            Ok(plan) => plan,
            Err(e) => {
                warm.session.log.attach(None);
                *slot = Some(warm);
                return Err(e);
            }
        };
        let (replay, encoder) = (start.replay_digest.clone(), start.encoder.clone());
        let ending = warm.session.run(start, &events, &mut cancel, &self.config.timeouts).await;
        warm.session.log.attach(None);
        if ending.client_usable {
            warm.replay = ending.result.is_ok().then_some(replay);
            *slot = Some(warm);
        } else {
            warm.session.kill().await;
        }

        let done = ending.result?;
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
        let version = slot.as_ref().map_or(FLASHBACK, |w| &w.session.hello.versions.flashback);
        Ok(RenderOutcome {
            renderer_version: version.to_owned(),
            encoder: done.encoder,
            substitutions,
            frames,
            applied: done.applied,
            scene: done.scene,
            timing: Timing {
                startup_ms,
                warmup_ms: done.timings.warmup_ms,
                export_ms: done.timings.export_ms,
                total_ms: Some(started.elapsed().as_millis() as u64),
                ..Timing::default()
            },
        })
    }

    /// Waits for an active render, so cancel that one first.
    async fn shutdown(&self) -> Result<()> {
        if let Some(warm) = self.warm.lock().await.take() {
            warm.session.stop(&self.config.timeouts).await;
        }
        Ok(())
    }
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
fn plan(request: &RenderRequest, warm: &Warm) -> Result<(StartJob, Vec<String>)> {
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
