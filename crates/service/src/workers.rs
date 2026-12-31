//! The worker of this machine, and what is known about every worker.

use crate::{SELF, lock, service::Inner};
use frameport_core::{
    Error, ErrorCode, PeerId, Result, Stage,
    api::{FlashbackSetup, Settings, SpareGame, StopMode, WorkerEntry},
    job::{JobState, WorkerTarget},
    manifest::ShotManifest,
    peer::{Caller, PeerRecord, WorkerInfo},
    traits::{Renderer, WorkerEndpoint},
};
use frameport_render::{FlashbackConfig, FlashbackRenderer, SimulatedRenderer};
use frameport_worker::{WorkerConfig, WorkerRuntime};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::time::timeout;

/// Accepted wherever a request names a worker.
pub(crate) const LOCAL: &str = "local";
/// Accepted where a request names the worker of a new shot: any free worker.
pub(crate) const ANY: &str = "any";
const BRIDGE: &str = "frameport-bridge.jar";
/// How long a list may wait for one worker.
const INFO_TIMEOUT: Duration = Duration::from_secs(5);
const PROBLEM: &str = "local worker";

/// The settings that the local worker is built from.
#[derive(Clone, Debug, PartialEq)]
struct Setup {
    flashback: Option<FlashbackSetup>,
    simulated: bool,
    idle_timeout: u64,
    prevent_sleep: bool,
    hide_window: bool,
    spare_game: SpareGame,
}

impl Setup {
    fn of(settings: &Settings) -> Self {
        Self {
            flashback: settings.flashback.clone(),
            simulated: settings.simulated_renderer,
            idle_timeout: settings.idle_timeout_seconds,
            prevent_sleep: settings.prevent_sleep_while_rendering,
            hide_window: settings.hide_game_window,
            spare_game: settings.spare_game,
        }
    }
}

#[derive(Default)]
pub(crate) struct LocalWorker {
    running: Mutex<Option<(Setup, Arc<WorkerRuntime>)>>,
    info: Mutex<Option<WorkerInfo>>,
    /// One change at a time.
    changing: tokio::sync::Mutex<()>,
}

impl LocalWorker {
    pub fn runtime(&self) -> Option<Arc<WorkerRuntime>> {
        lock(&self.running).as_ref().map(|(_, runtime)| runtime.clone())
    }

    /// Renders for this device and for others.
    pub fn outstanding(&self) -> usize {
        self.runtime().map_or(0, |r| *r.outstanding().borrow())
    }

    pub async fn stop(&self, mode: StopMode) {
        if let Some(runtime) = self.runtime()
            && let Err(e) = runtime.stop(mode).await
        {
            tracing::warn!(code = ?e.code, "the local worker did not stop cleanly: {e}");
        }
    }

    pub fn last_info(&self) -> Option<WorkerInfo> {
        lock(&self.info).clone()
    }
}

impl Inner {
    /// Attempts for other computers that would suffer from a stop now.
    pub async fn hosted(&self) -> Result<u32> {
        let open = self.with_store(|s| s.db.unacknowledged_worker_jobs()).await?;
        let hosted = open.iter().filter(|w| match &w.caller {
            Caller::Local => false,
            // Nobody knows when a device that is away fetches its result.
            Caller::Peer(peer) if w.status.state == JobState::Returning => self.network.is_connected(peer),
            Caller::Peer(_) => !w.status.state.is_terminal(),
        });
        Ok(hosted.count() as u32)
    }

    /// Brings the local worker in line with the settings. Accepted renders
    /// finish first.
    pub async fn apply_local_worker(&self) {
        let _alone = self.local.changing.lock().await;
        loop {
            let setup = Setup::of(&self.settings.borrow());
            let unchanged = lock(&self.local.running).as_ref().is_some_and(|(current, _)| *current == setup);
            if let Some(runtime) = self.local.runtime() {
                if unchanged {
                    // The change was taken back while an earlier one waited.
                    let _ = runtime.set_unavailable(None).await;
                    return;
                }
                let drained = runtime.drain("The worker is applying new settings.").await;
                if setup != Setup::of(&self.settings.borrow()) {
                    continue;
                }
                *lock(&self.local.running) = None;
                if let Err(e) = drained.and(runtime.stop(StopMode::Now).await) {
                    tracing::warn!(code = ?e.code, "the previous local worker did not stop cleanly: {e}");
                }
            }
            match self.start_runtime(&setup).await {
                Ok(runtime) => {
                    let info = runtime.info(SELF).await;
                    self.set_problem(PROBLEM, info.as_ref().err().cloned());
                    *lock(&self.local.info) = info.ok();
                    *lock(&self.local.running) = Some((setup, Arc::new(runtime)));
                }
                Err(e) => self.set_problem(PROBLEM, Some(e)),
            }
            self.serve_peers();
            self.poke();
            return;
        }
    }

    async fn start_runtime(&self, setup: &Setup) -> Result<WorkerRuntime> {
        let mut config = WorkerConfig::new(self.layout.home());
        config.quotas = self.options.quotas.clone();
        config.idle_timeout = Duration::from_secs(setup.idle_timeout);
        config.source_instance = setup.flashback.as_ref().map(|f| PathBuf::from(&f.source_instance));
        let mut renderers: Vec<Arc<dyn Renderer>> = Vec::new();
        if let Some(flashback) = &setup.flashback {
            let bridge = self
                .options
                .bridge_jar
                .clone()
                .unwrap_or_else(|| find_bridge(&std::env::current_exe().unwrap_or_default()));
            let runtime_dir = self.layout.run().join("flashback");
            let mut config = FlashbackConfig::new(flashback.clone(), bridge, runtime_dir);
            config.prevent_sleep = setup.prevent_sleep;
            config.hide_window = setup.hide_window;
            config.spare_game = setup.spare_game;
            renderers.push(Arc::new(FlashbackRenderer::new(config)));
        }
        if setup.simulated {
            renderers.push(Arc::new(SimulatedRenderer::new()));
        }
        WorkerRuntime::start(self.store.clone(), renderers, self.options.verifier.clone(), config).await
    }

    /// The worker behind `target`, if it can be reached now.
    pub fn endpoint(&self, target: &WorkerTarget) -> Option<Arc<dyn WorkerEndpoint>> {
        match target {
            WorkerTarget::Local => self.local.runtime().map(|r| r as Arc<dyn WorkerEndpoint>),
            WorkerTarget::Peer(id) => {
                self.network.remote(id).filter(|r| r.is_connected()).map(|r| r as Arc<dyn WorkerEndpoint>)
            }
            WorkerTarget::Pool => None,
        }
    }

    pub fn connected_endpoint(&self, target: &WorkerTarget) -> Result<Arc<dyn WorkerEndpoint>> {
        self.endpoint(target).ok_or_else(|| match target {
            WorkerTarget::Peer(id) if self.network.error(id).is_some() => {
                self.network.error(id).expect("it was just there")
            }
            WorkerTarget::Pool => Error::invalid("Name a worker. `any` is only for new shots."),
            _ => Error::new(
                ErrorCode::WorkerUnavailable,
                Stage::Preflight,
                "The worker is not connected. Check that Frameport runs there, then try again.",
            ),
        })
    }

    pub async fn workers(&self) -> Result<Vec<WorkerEntry>> {
        let peers = self.with_store(|s| s.db.peers()).await?;
        let mut entries = vec![self.worker_entry(WorkerTarget::Local, LOCAL.into()).await?];
        let peers = peers.into_iter().filter(|p| !p.revoked && p.roles.worker);
        let peers = peers.map(|p| self.worker_entry(WorkerTarget::Peer(p.id), p.name));
        entries.extend(futures::future::try_join_all(peers).await?);
        Ok(entries)
    }

    async fn worker_entry(&self, target: WorkerTarget, name: String) -> Result<WorkerEntry> {
        let info = match self.endpoint(&target) {
            Some(worker) => self.refresh_info(&target, &worker).await.ok(),
            None => None,
        };
        let connected = info.is_some();
        let info = match info {
            Some(info) => Some(info),
            None => self.last_info(&target).await?,
        };
        Ok(WorkerEntry { target, name, connected, info })
    }

    pub async fn last_info(&self, target: &WorkerTarget) -> Result<Option<WorkerInfo>> {
        match target {
            WorkerTarget::Local => Ok(self.local.last_info()),
            WorkerTarget::Peer(id) => {
                let key = info_key(id);
                self.with_store(move |s| s.db.value(&key)).await
            }
            WorkerTarget::Pool => Ok(None),
        }
    }

    /// Asks a connected worker about itself and remembers the answer.
    pub async fn refresh_info(
        &self,
        target: &WorkerTarget,
        worker: &Arc<dyn WorkerEndpoint>,
    ) -> Result<WorkerInfo> {
        let info = timeout(INFO_TIMEOUT, worker.info(SELF)).await.unwrap_or_else(|_| {
            Err(Error::new(ErrorCode::Timeout, Stage::Preflight, "The worker did not answer in time."))
        })?;
        match target {
            WorkerTarget::Local => *lock(&self.local.info) = Some(info.clone()),
            WorkerTarget::Peer(id) => {
                let (key, copy) = (info_key(id), info.clone());
                self.with_store(move |s| s.db.set_value(&key, &copy)).await?;
            }
            WorkerTarget::Pool => {}
        }
        Ok(info)
    }

    /// Finds the worker a request names. Without a name, a single candidate
    /// takes it, and with several the pool does.
    pub async fn resolve_worker(&self, name: Option<&str>) -> Result<WorkerTarget> {
        match name {
            Some(LOCAL) => Ok(WorkerTarget::Local),
            Some(ANY) => Ok(WorkerTarget::Pool),
            Some(name) => {
                let peers = self.with_store(|s| s.db.peers()).await?;
                find_peer(&peers, name).map(|p| WorkerTarget::Peer(p.id.clone()))
            }
            None => match &self.pool_members().await?[..] {
                [] => Err(Error::new(
                    ErrorCode::RendererUnavailable,
                    Stage::Preflight,
                    "There is no worker yet. Add a rendering computer to the network, or set up a renderer on \
                     this one.",
                )
                .retryable(false)),
                [one] => Ok(one.clone()),
                _ => Ok(WorkerTarget::Pool),
            },
        }
    }

    /// Every worker that may take pool jobs: this machine if it can render,
    /// and every trusted device with the worker role.
    pub async fn pool_members(&self) -> Result<Vec<WorkerTarget>> {
        let peers = self.with_store(|s| s.db.peers()).await?;
        let renders_here = self.local.last_info().is_some_and(|i| !i.renderers.is_empty());
        let mut members = Vec::from_iter(renders_here.then_some(WorkerTarget::Local));
        let remote = peers.into_iter().filter(|p| !p.revoked && p.roles.worker);
        members.extend(remote.map(|p| WorkerTarget::Peer(p.id)));
        Ok(members)
    }

    /// How a request names `target`.
    pub async fn worker_name(&self, target: &WorkerTarget) -> String {
        match target {
            WorkerTarget::Local => LOCAL.into(),
            WorkerTarget::Pool => ANY.into(),
            WorkerTarget::Peer(id) => {
                let peer = id.clone();
                let found = self.with_store(move |s| s.db.peer(&peer)).await;
                found.map_or_else(|_| id.to_string(), |p| p.name)
            }
        }
    }
}

fn info_key(id: &PeerId) -> String {
    format!("service.worker_info.{id}")
}

fn find_peer<'a>(peers: &'a [PeerRecord], name: &str) -> Result<&'a PeerRecord> {
    let revoked = || {
        Error::new(
            ErrorCode::PeerRevoked,
            Stage::Preflight,
            "This device is no longer trusted. Pair it again to use it.",
        )
    };
    if let Some(peer) = peers.iter().find(|p| p.id.as_str() == name) {
        return if peer.revoked { Err(revoked()) } else { Ok(peer) };
    }
    let named: Vec<_> = peers.iter().filter(|p| p.name.eq_ignore_ascii_case(name)).collect();
    let trusted: Vec<_> = named.iter().filter(|p| !p.revoked).collect();
    match trusted[..] {
        [peer] => Ok(peer),
        [] if named.is_empty() => Err(Error::not_found(format!("Worker '{name}'")).at(Stage::Preflight)),
        [] => Err(revoked()),
        _ => Err(Error::invalid(format!("Several devices are called '{name}'. Use the device ID instead."))),
    }
}

/// `program` may be a link to the one that was installed with the bridge.
fn find_bridge(program: &Path) -> PathBuf {
    let beside = |program: &Path| {
        let dir = program.parent().unwrap_or(Path::new(""));
        [dir.join("../Resources").join(BRIDGE), dir.join(BRIDGE)]
    };
    // Not from `std`, because Java cannot read the paths it returns on Windows.
    let installed = dunce::canonicalize(program).ok();
    let mut places = beside(program).into_iter().chain(installed.iter().flat_map(|p| beside(p)));
    places.find(|path| path.is_file()).unwrap_or_else(|| program.with_file_name(BRIDGE))
}

/// What a worker cannot do for this shot, judged by its last description.
pub(crate) fn capability_errors(info: &WorkerInfo, manifest: &ShotManifest) -> Vec<Error> {
    let error = |code, message: String| Error::new(code, Stage::Preflight, message);
    let mut errors = Vec::new();
    let Some(renderer) = info.renderers.iter().find(|r| r.id == manifest.renderer) else {
        let names: Vec<_> = info.renderers.iter().map(|r| r.id.as_str()).collect();
        let message = "The worker does not have this renderer. Set it up there or choose another worker.";
        return vec![
            error(ErrorCode::RendererUnavailable, message.into())
                .versions(&manifest.renderer, names.join(", "))
                .retryable(false),
        ];
    };
    if !renderer.available {
        errors.extend(renderer.problems.clone());
        if errors.is_empty() {
            let message = "The worker's renderer is not available. Check its setup on the worker.";
            errors.push(error(ErrorCode::RendererUnavailable, message.into()));
        }
    }
    let settings = &manifest.settings;
    if settings.width > renderer.max_width || settings.height > renderer.max_height {
        errors.push(
            error(ErrorCode::UnsupportedSetting, "The picture is too large for the worker.".into()).versions(
                format!("{}x{}", settings.width, settings.height),
                format!("{}x{}", renderer.max_width, renderer.max_height),
            ),
        );
    }
    if let Some(encoder) = &settings.encoder
        && !renderer.encoders.is_empty()
        && !renderer.encoders.contains(encoder)
    {
        errors.push(
            error(ErrorCode::UnsupportedSetting, "The worker does not have this encoder.".into())
                .versions(encoder, renderer.encoders.join(", ")),
        );
    }
    if let Some(codec) = settings.codec
        && !renderer.encoders.is_empty()
        && !renderer.encoders.iter().any(|e| codec.is_written_by(e))
    {
        let message = format!("The worker has no encoder for {}.", codec.name());
        errors.push(
            error(ErrorCode::UnsupportedSetting, message)
                .versions(codec.name(), renderer.encoders.join(", ")),
        );
    }
    for (name, extension) in manifest.extensions.iter().filter(|(_, e)| e.required) {
        let newest = renderer.extensions.get(name).copied().unwrap_or(0);
        if extension.version > newest {
            let message = format!("The worker does not support the required extension '{name}'.");
            errors.push(
                error(ErrorCode::UnsupportedExtension, message)
                    .versions(extension.version.to_string(), newest.to_string()),
            );
        }
    }
    errors
}

/// Optional extensions that the worker will leave out.
pub(crate) fn ignored_extensions(info: &WorkerInfo, manifest: &ShotManifest) -> Vec<String> {
    let Some(renderer) = info.renderers.iter().find(|r| r.id == manifest.renderer) else {
        return Vec::new();
    };
    let ignored = manifest
        .extensions
        .iter()
        .filter(|(name, e)| !e.required && e.version > renderer.extensions.get(*name).copied().unwrap_or(0));
    ignored
        .map(|(name, _)| {
            format!("The worker does not support the optional extension '{name}' and will ignore it.")
        })
        .collect()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn the_bridge_is_found_through_a_link_to_the_program() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        for dir in ["App/Helpers", "App/Resources", "bin"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        let (program, bridge) = (root.join("App/Helpers/frameport"), root.join("App/Resources").join(BRIDGE));
        std::fs::write(&program, "").unwrap();
        std::fs::write(&bridge, "").unwrap();
        let (link, second) = (root.join("bin/frameport"), root.join("bin/fp"));
        std::os::unix::fs::symlink("../App/Helpers/frameport", &link).unwrap();
        std::os::unix::fs::symlink("frameport", &second).unwrap();
        for started in [&program, &link, &second] {
            assert_eq!(find_bridge(started).canonicalize().ok().as_ref(), Some(&bridge), "{started:?}");
        }
        // One next to the link was put there on purpose.
        std::fs::write(root.join("bin").join(BRIDGE), "").unwrap();
        assert_eq!(find_bridge(&link), root.join("bin").join(BRIDGE));
    }
}
