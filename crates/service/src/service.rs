use crate::{
    attempts::OpenAttempts,
    blocking,
    delivery::{self, Deliveries},
    handler::Api,
    launch, lock,
    peers::Network,
    progress::ProgressBoard,
    scheduler::{self, Backoff},
    transfer::CutUploads,
    workers::LocalWorker,
};
use frameport_core::{
    Error, Result, Timestamp,
    api::{Settings, StopMode},
    traits::MediaVerifier,
};
use frameport_ipc::{InstanceLock, Layout, Server};
use frameport_media::Mp4Verifier;
use frameport_net::{NodeConfig, SecretStore};
use frameport_store::Store;
use frameport_update::Recovery;
use frameport_worker::Quotas;
use semver::Version;
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{
    sync::watch,
    task::{AbortHandle, JoinHandle, JoinSet},
    time::MissedTickBehavior,
};
use tokio_util::sync::CancellationToken;

/// Events older than this are dropped. Outcomes are kept with the jobs.
const KEEP_EVENTS_MS: i64 = 30 * 24 * 60 * 60 * 1000;
const KEEP_PARTIAL: Duration = Duration::from_secs(7 * 24 * 60 * 60);
const MAINTENANCE: Duration = Duration::from_secs(60);
const PRUNE_EVERY: u32 = 60;

/// Parts that a host program or a test can replace.
#[derive(Clone)]
pub struct RunOptions {
    /// Keeps the device key. The system's credential store if not set.
    pub secrets: Option<Arc<dyn SecretStore>>,
    /// Checks finished videos. Set it in tests, so that no other program runs.
    pub verifier: Arc<dyn MediaVerifier>,
    /// The bridge mod for Flashback. Looked up next to this program if not set.
    pub bridge_jar: Option<PathBuf>,
    /// Transport limits. A `listen_port` in the settings replaces its port.
    pub network: NodeConfig,
    pub quotas: Quotas,
    /// Before a failed shot is tried again. Doubles with every attempt.
    pub retry_delay: Duration,
    /// How often this device swaps lists of devices with the other members.
    pub members_every: Duration,
    /// This program and its version, to check and undo an update of it.
    pub program: Option<PathBuf>,
    pub version: Version,
}

impl Default for RunOptions {
    fn default() -> Self {
        Self {
            secrets: None,
            verifier: Arc::new(Mp4Verifier::new(None)),
            bridge_jar: None,
            network: NodeConfig::default(),
            quotas: Quotas::default(),
            retry_delay: Duration::from_secs(5),
            members_every: Duration::from_secs(20),
            program: std::env::current_exe().ok(),
            version: env!("CARGO_PKG_VERSION").parse().expect("the package version is valid"),
        }
    }
}

/// How many shots this controller works on, and whether it may start more.
#[derive(Default)]
struct Work {
    active: usize,
    closed: bool,
}

/// State shared by every task of one service.
pub(crate) struct Inner {
    pub layout: Layout,
    pub store: Store,
    pub options: RunOptions,
    pub settings: watch::Sender<Settings>,
    pub local: LocalWorker,
    pub network: Network,
    pub progress: Arc<ProgressBoard>,
    pub open_attempts: OpenAttempts,
    pub deliveries: Deliveries,
    pub backoff: Backoff,
    pub cut_uploads: CutUploads,
    /// Keeps the checks of one submission and its record together.
    pub submitting: tokio::sync::Mutex<()>,
    /// Goes up when the queue, a connection or a request changed.
    wake: watch::Sender<u64>,
    pub stop: watch::Sender<Option<StopMode>>,
    /// Another version waits to take over.
    hand_over: AtomicBool,
    work: watch::Sender<Work>,
    problems: Mutex<BTreeMap<&'static str, Error>>,
    tasks: Mutex<JoinSet<()>>,
    #[cfg(test)]
    pub crash: CrashPoint,
    // Last, so the directory is free only when everything else is closed.
    _lock: InstanceLock,
}

/// Holds a job at one step until the service is crashed.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct CrashPoint {
    pub at: Mutex<Option<delivery::Step>>,
    pub reached: tokio::sync::Notify,
    /// Lets the service go on from there instead.
    pub resume: tokio::sync::Notify,
}

impl Inner {
    pub fn settings(&self) -> Settings {
        self.settings.borrow().clone()
    }

    /// Runs blocking work on the store.
    pub async fn with_store<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Store) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let store = self.store.clone();
        blocking(move || work(&store)).await
    }

    /// Makes every lane look at the queue again.
    pub fn poke(&self) {
        self.wake.send_modify(|n| *n += 1);
    }

    pub fn wakes(&self) -> watch::Receiver<u64> {
        self.wake.subscribe()
    }

    pub fn spawn(&self, task: impl Future<Output = ()> + Send + 'static) -> AbortHandle {
        let mut tasks = lock(&self.tasks);
        while tasks.try_join_next().is_some() {}
        tasks.spawn(task)
    }

    /// Shown in `status` until it is cleared.
    pub fn set_problem(&self, part: &'static str, problem: Option<Error>) {
        let mut problems = lock(&self.problems);
        match problem {
            Some(error) => {
                if problems.get(part) != Some(&error) {
                    tracing::warn!(part, code = ?error.code, "{error}");
                }
                problems.insert(part, error);
            }
            None => drop(problems.remove(part)),
        }
    }

    pub fn has_problem(&self, part: &str) -> bool {
        lock(&self.problems).contains_key(part)
    }

    pub fn problems(&self) -> Vec<Error> {
        lock(&self.problems).values().cloned().collect()
    }

    /// `None` once the service is stopping.
    pub fn begin_work(self: &Arc<Self>) -> Option<WorkGuard> {
        let begun = self.work.send_if_modified(|w| {
            w.active += usize::from(!w.closed);
            !w.closed
        });
        begun.then(|| WorkGuard(self.clone()))
    }

    pub fn request_stop(&self, mode: StopMode) {
        // Whoever stops the service while it hands over does not want a new one.
        self.hand_over.store(false, Ordering::Relaxed);
        self.stop_with(mode);
    }

    fn stop_with(&self, mode: StopMode) {
        self.stop.send_if_modified(|stop| {
            // A drain can be cut short, but not the other way around.
            let stronger = *stop != Some(StopMode::Now) && *stop != Some(mode);
            if stronger {
                *stop = Some(mode);
            }
            stronger
        });
        self.poke();
    }

    /// Shrinks the object store to its limit.
    pub async fn enforce_cache_limit(&self) {
        let limit = self.settings.borrow().cache_limit_bytes;
        let evicted = self
            .with_store(move |store| match store.objects.info()?.bytes > limit {
                true => store.objects.evict(limit).map(drop),
                false => Ok(()),
            })
            .await;
        if let Err(e) = evicted {
            tracing::warn!(code = ?e.code, "the cache could not be cleaned: {e}");
        }
    }

    async fn prune(&self) {
        let pruned = self.with_store(|store| {
            let before = Timestamp::now().unix_millis().unwrap_or(0) - KEEP_EVENTS_MS;
            store.db.prune_events(&Timestamp::from_unix_millis(before))?;
            store.objects.prune_staging(KEEP_PARTIAL)
        });
        if let Err(e) = pruned.await {
            tracing::warn!(code = ?e.code, "old data could not be removed: {e}");
        }
        self.enforce_cache_limit().await;
    }
}

pub(crate) struct WorkGuard(Arc<Inner>);

impl Drop for WorkGuard {
    fn drop(&mut self) {
        self.0.work.send_modify(|w| w.active -= 1);
    }
}

async fn maintain(inner: Arc<Inner>) {
    let mut ticks = tokio::time::interval(MAINTENANCE);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut count = 0;
    loop {
        ticks.tick().await;
        if count % PRUNE_EVERY == 0 {
            inner.prune().await;
        } else if inner.has_problem(Network::PROBLEM) {
            // The port may be free now, or the credential store unlocked.
            inner.apply_network(false).await;
        }
        count += 1;
    }
}

/// Work for other computers has no jobs here, so nothing else announces it.
async fn announce_hosted(inner: Arc<Inner>) {
    let (mut work, mut events) = (inner.store.db.worker_seq_updates(), inner.store.db.cursor_updates());
    let mut announced = 0;
    loop {
        work.borrow_and_update();
        // Includes connections, which decide whether a result is on its way.
        events.borrow_and_update();
        match inner.hosted().await {
            Ok(hosted) if hosted != announced => {
                let written = inner.with_store(move |s| s.db.hosted_changed(hosted)).await;
                if let Err(e) = written {
                    tracing::warn!(code = ?e.code, "a change for other computers was not announced: {e}");
                }
                announced = hosted;
            }
            Ok(_) => {}
            Err(e) => tracing::warn!(code = ?e.code, "the work for other computers is unknown: {e}"),
        }
        tokio::select! {
            changed = work.changed() => if changed.is_err() { return },
            changed = events.changed() => if changed.is_err() { return },
        }
    }
}

/// Asks a service to stop.
#[derive(Clone)]
pub struct Stopper(Arc<Inner>);

impl Stopper {
    pub fn request(&self, mode: StopMode) {
        self.0.request_stop(mode);
    }

    /// Stops after the active shots, and `wait` then asks for a new start.
    pub fn hand_over(&self) {
        self.0.hand_over.store(true, Ordering::Relaxed);
        self.0.stop_with(StopMode::Drain);
    }
}

/// Why a start did not lead to a running service.
#[derive(Debug)]
pub enum NotStarted {
    /// Run the program at the same place again, in a new process. After a
    /// failed update that is the previous version, or one more try.
    StartAgain,
    Failed(Error),
}

impl From<Error> for NotStarted {
    fn from(error: Error) -> Self {
        Self::Failed(error)
    }
}

/// A running service with its local API endpoint.
///
/// Dropping it ends every task like a crash would. The next start recovers.
pub struct Service {
    inner: Arc<Inner>,
    server: Option<JoinHandle<()>>,
    close_server: CancellationToken,
}

impl Service {
    /// Recovers what an earlier run left behind and starts to work. Clients
    /// can connect once this returns.
    ///
    /// The first starts after an update are a trial, see `docs/updates.md`.
    pub async fn start(home: Layout, options: RunOptions) -> Result<Self, NotStarted> {
        let instance = InstanceLock::acquire(&home).await?;
        // The database still belongs to the version that comes back here.
        let trial = launch::check(&home, &options).await?;
        let on_trial = trial.is_some();
        Self::open(instance, home, options, trial).await.map_err(|error| {
            if !on_trial {
                return NotStarted::Failed(error);
            }
            tracing::error!(code = ?error.code, "the new version did not start: {error}");
            NotStarted::StartAgain
        })
    }

    async fn open(
        instance: InstanceLock,
        home: Layout,
        options: RunOptions,
        trial: Option<Recovery>,
    ) -> Result<Self> {
        let path = home.home().to_owned();
        let (store, settings) = blocking(move || {
            let store = Store::open(&path)?;
            let settings = store.db.settings()?;
            Ok((store, settings))
        })
        .await?;
        let inner = Arc::new(Inner {
            layout: home,
            store,
            options,
            settings: watch::Sender::new(settings),
            local: LocalWorker::default(),
            network: Network::default(),
            progress: Arc::default(),
            open_attempts: OpenAttempts::default(),
            deliveries: Deliveries::default(),
            backoff: Backoff::default(),
            cut_uploads: CutUploads::default(),
            submitting: tokio::sync::Mutex::default(),
            wake: watch::Sender::new(0),
            stop: watch::Sender::new(None),
            hand_over: AtomicBool::new(false),
            work: watch::Sender::new(Work::default()),
            problems: Mutex::default(),
            tasks: Mutex::default(),
            #[cfg(test)]
            crash: CrashPoint::default(),
            _lock: instance.clone(),
        });
        let mut service = Self { inner, server: None, close_server: CancellationToken::new() };
        match service.begin(&instance, trial).await {
            Ok(()) => Ok(service),
            Err(error) => {
                service.abandon().await;
                Err(error)
            }
        }
    }

    async fn begin(&mut self, instance: &InstanceLock, trial: Option<Recovery>) -> Result<()> {
        let inner = &self.inner;
        delivery::recover(inner).await?;
        inner.apply_local_worker().await;
        let server = Server::bind(instance)?;
        if let Some(recovery) = trial {
            // Everything works. From here on there is new state that a
            // rollback would lose: renders start and clients get answers.
            blocking(move || recovery.confirm()).await?;
            tracing::info!("the new version works");
        }
        scheduler::start_lanes(inner).await?;
        let close = self.close_server.clone().cancelled_owned();
        self.server = Some(tokio::spawn(server.run(Arc::new(Api(inner.clone())), close)));
        // The credential store may ask the user first, so nothing waits for it.
        let network = inner.clone();
        inner.spawn(async move { network.apply_network(false).await });
        inner.spawn(announce_hosted(inner.clone()));
        inner.spawn(maintain(inner.clone()));
        Ok(())
    }

    pub fn stopper(&self) -> Stopper {
        Stopper(self.inner.clone())
    }

    /// Returns once a stop was requested and everything is closed.
    pub async fn wait(mut self) -> bool {
        let inner = self.inner.clone();
        let mut stop = inner.stop.subscribe();
        // The sender lives in `inner`, so waiting cannot fail.
        let _ = stop.wait_for(Option::is_some).await;
        let drained = async {
            inner.work.send_modify(|w| w.closed = true);
            // Clients stay connected and can watch the last shot finish.
            let _ = inner.work.subscribe().wait_for(|w| w.active == 0).await;
            inner.local.stop(StopMode::Drain).await;
        };
        tokio::select! {
            biased;
            _ = stop.wait_for(|s| *s == Some(StopMode::Now)) => {}
            () = drained => {}
        }
        self.close_server.cancel();
        if let Some(server) = self.server.take() {
            let _ = server.await;
        }
        self.end_tasks().await;
        inner.local.stop(StopMode::Now).await;
        inner.network.close().await;
        inner.hand_over.load(Ordering::Relaxed)
    }

    pub async fn stop(self, mode: StopMode) {
        self.inner.request_stop(mode);
        self.wait().await;
    }

    async fn end_tasks(&self) {
        let mut tasks = std::mem::take(&mut *lock(&self.inner.tasks));
        tasks.shutdown().await;
    }

    #[cfg(test)]
    pub(crate) fn inner(&self) -> &Arc<Inner> {
        &self.inner
    }

    /// Ends like a killed process, but waits until the files are closed.
    pub(crate) async fn abandon(mut self) {
        if let Some(server) = self.server.take() {
            server.abort();
            let _ = server.await;
        }
        self.end_tasks().await;
        self.inner.network.close().await;
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        if let Some(server) = &self.server {
            server.abort();
        }
        lock(&self.inner.tasks).abort_all();
    }
}
