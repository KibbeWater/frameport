//! Drives the updater for the Settings screen, next to active renders. Only
//! the last step stops the service, and only when nothing is running.

use crate::{
    backend::{Incoming, ServiceConnect},
    format,
    model::{Msg, Offer, UpdateState},
};
use async_trait::async_trait;
use frameport_core::{
    Error, ErrorCode, Result, Stage, Timestamp,
    api::{Request, Status, StopMode, UpdateChannel},
};
use frameport_ipc::{Client, InstanceLock, Layout};
use frameport_update::{
    Activity, ApplyOutcome, CheckOutcome, Config, Hold, IdleGate, IdlePermit, InstallPlan, Release,
    StateBackup, SystemVerifier, Updater,
};
use futures::channel::mpsc::UnboundedSender;
use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{
    fs, io,
    sync::Mutex,
    time::{Instant, sleep},
};

#[derive(Clone, Copy, Debug)]
pub enum UpdateCommand {
    Check(UpdateChannel),
    /// The daily check. Also downloads what it finds, unless it is held back.
    Automatic(UpdateChannel),
    /// Hold this version back for a week.
    Defer,
    Download,
    Install,
}

const WEEK_MS: i64 = 7 * 86_400_000;

pub struct Updates {
    updater: Updater,
    service: Arc<ServiceConnect>,
    held: Mutex<Held>,
}

#[derive(Default)]
struct Held {
    release: Option<(Release, Offer)>,
    plan: Option<InstallPlan>,
    /// Keeps the service stopped until this process ends.
    permit: Option<IdlePermit>,
}

impl Held {
    /// The offered release, if it is downloaded and checked.
    fn ready(&self) -> Option<&Offer> {
        let plan = self.plan.as_ref()?;
        self.release.as_ref().filter(|(r, _)| r.version == plan.release().version).map(|(_, offer)| offer)
    }
    fn waits_for_download(&self) -> bool {
        self.ready().is_none() && self.release.as_ref().is_some_and(|(_, offer)| offer.hold.is_none())
    }
}

/// False if updates are protected by Frameport's own keys alone.
pub fn checks_publisher() -> bool {
    SystemVerifier::embedded().checks_publisher()
}

impl Updates {
    pub fn new(service: Arc<ServiceConnect>) -> Result<Self> {
        let version = env!("CARGO_PKG_VERSION").parse().expect("the package version is valid");
        let app =
            std::env::current_exe().map_err(|_| Error::internal("The app could not find its own file."))?;
        let config = Config::embedded(service.layout().home().to_owned(), version, &app)?;
        let updater = Updater::new(config, Arc::new(SystemVerifier::embedded()))?;
        Ok(Self { updater, service, held: Mutex::default() })
    }

    pub async fn run(&self, command: UpdateCommand, to_ui: &UnboundedSender<Incoming>) {
        let send = |msg| drop(to_ui.unbounded_send(Incoming::Model(msg)));
        let mut held = self.held.lock().await;
        let done = match command {
            UpdateCommand::Check(channel) => self.check(channel, &mut held, &send).await,
            UpdateCommand::Automatic(channel) => match self.check(channel, &mut held, &send).await {
                Ok(()) if held.waits_for_download() => self.download(&mut held, &send).await,
                done => done,
            },
            UpdateCommand::Defer => self.defer(&mut held, &send).await,
            UpdateCommand::Download => self.download(&mut held, &send).await,
            UpdateCommand::Install => match self.install(&mut held, &send).await {
                Ok(relaunch) => {
                    let _ = to_ui.unbounded_send(Incoming::Restart(relaunch));
                    Ok(())
                }
                Err(e) => Err(e),
            },
        };
        if let Err(error) = done {
            send(Msg::UpdateFailed(error));
        }
    }

    async fn check(&self, channel: UpdateChannel, held: &mut Held, send: &impl Fn(Msg)) -> Result<()> {
        // A finished download can still be installed, whatever this check finds.
        if held.ready().is_none() {
            send(Msg::Update { state: UpdateState::Checking, last_check: None });
        }
        let state = match self.updater.check(channel).await? {
            CheckOutcome::NotConfigured => UpdateState::NotConfigured,
            CheckOutcome::Offline => held.ready().cloned().map_or(UpdateState::Offline, UpdateState::Ready),
            CheckOutcome::UpToDate => {
                *held = Held { permit: held.permit.take(), ..Held::default() };
                UpdateState::UpToDate
            }
            CheckOutcome::Available { release, hold } => {
                let offer = offer(&release, hold);
                held.release = Some((*release, offer.clone()));
                match held.ready() {
                    Some(_) => {
                        self.renew(held, send).await?;
                        UpdateState::Ready(offer)
                    }
                    None => UpdateState::Available(offer),
                }
            }
        };
        let last_check = self.updater.status().await?.last_check;
        send(Msg::Update { state, last_check });
        Ok(())
    }

    /// A plan expires with the signed information it was made from. Makes it
    /// again from the newest, with the download that is already there.
    async fn renew(&self, held: &mut Held, send: &impl Fn(Msg)) -> Result<()> {
        let Some((release, offer)) = &held.release else { return Ok(()) };
        if held.plan.as_ref().is_some_and(|p| p.release() == release) {
            return Ok(());
        }
        held.plan = None;
        match self.updater.prepare(release, &|_, _| {}).await {
            Ok(plan) => held.plan = Some(plan),
            Err(error) => {
                send(Msg::Update { state: UpdateState::Available(offer.clone()), last_check: None });
                return Err(error);
            }
        }
        Ok(())
    }

    async fn defer(&self, held: &mut Held, send: &impl Fn(Msg)) -> Result<()> {
        let (release, offer) = held.release.as_mut().ok_or_else(check_first)?;
        let until = Timestamp::from_unix_millis(format::now_ms() + WEEK_MS);
        self.updater.defer(release.version.clone(), until.clone()).await?;
        offer.hold = hold_text(Some(Hold::Deferred { until }));
        send(Msg::Update { state: UpdateState::Available(offer.clone()), last_check: None });
        Ok(())
    }

    async fn download(&self, held: &mut Held, send: &(impl Fn(Msg) + Sync)) -> Result<()> {
        let (release, offer) = held.release.clone().ok_or_else(check_first)?;
        let progress = |received| {
            send(Msg::Update {
                state: UpdateState::Downloading { offer: offer.clone(), received },
                last_check: None,
            });
        };
        progress(0);
        // One message per percent is enough for the bar.
        let shown = AtomicU64::new(0);
        let report = |received: u64, total: u64| {
            let percent = received * 100 / total.max(1);
            if shown.swap(percent, Ordering::Relaxed) != percent {
                progress(received);
            }
        };
        held.plan = Some(self.updater.prepare(&release, &report).await?);
        send(Msg::Update { state: UpdateState::Ready(offer), last_check: None });
        Ok(())
    }

    async fn install(&self, held: &mut Held, send: &impl Fn(Msg)) -> Result<Option<std::path::PathBuf>> {
        let plan = held.plan.as_ref().ok_or_else(check_first)?;
        let offer = held.release.as_ref().map(|(_, offer)| offer.clone()).ok_or_else(check_first)?;
        send(Msg::Update { state: UpdateState::Installing(offer), last_check: None });
        let gate = Gate { service: self.service.clone() };
        let backup = Backup { layout: self.service.layout().clone() };
        match self.updater.apply(plan, &gate, &backup).await? {
            ApplyOutcome::Busy(_) => Err(Error::new(
                ErrorCode::InvalidState,
                Stage::Queue,
                "A shot is being rendered. Install the update when it has finished.",
            )),
            ApplyOutcome::Applied(applied) => {
                held.permit = Some(applied.permit);
                Ok(applied.relaunch)
            }
        }
    }
}

fn check_first() -> Error {
    Error::new(ErrorCode::InvalidState, Stage::Request, "Check for updates first.")
}

fn offer(release: &Release, hold: Option<Hold>) -> Offer {
    Offer {
        version: release.version.to_string(),
        size: release.size,
        notes: release.release_notes_url.as_ref().map(ToString::to_string),
        hold: hold_text(hold),
    }
}

fn hold_text(hold: Option<Hold>) -> Option<String> {
    Some(match hold? {
        Hold::Deferred { until } => {
            let days = until.unix_millis().map_or(0, |at| (at - format::now_ms() + 86_399_999) / 86_400_000);
            format!("Deferred. Frameport reminds you in {}.", format::count(days as usize, "day", "days"))
        }
        Hold::FailedLaunch => {
            "This version did not start on this computer and was removed. You can try it again.".into()
        }
    })
}

/// Stops the service when it is idle and holds its lock.
struct Gate {
    service: Arc<ServiceConnect>,
}

struct Stopped {
    service: Arc<ServiceConnect>,
    _lock: Option<InstanceLock>,
}

impl Drop for Stopped {
    fn drop(&mut self) {
        self.service.allow_start(true);
    }
}

#[async_trait]
impl IdleGate for Gate {
    async fn try_idle(&self) -> Result<std::result::Result<IdlePermit, Activity>> {
        let client = match Client::connect(self.service.layout()).await {
            Ok(client) => Some(client),
            Err(e) if e.code == ErrorCode::ServiceUnavailable => None,
            Err(e) => return Err(e),
        };
        if let Some(client) = &client {
            let status = client.call::<Status>(Request::Status).await?;
            let active = status.active.len() as u32 + status.hosted;
            if active > 0 {
                return Ok(Err(Activity { renders: active, ..Activity::default() }));
            }
        }
        // Queued shots are kept and continue after the update.
        self.service.allow_start(false);
        let mut stopped = Stopped { service: self.service.clone(), _lock: None };
        if let Some(client) = client {
            client.call::<serde_json::Value>(Request::ServiceStop { mode: StopMode::Drain }).await?;
        }
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            match InstanceLock::acquire(self.service.layout()).await {
                Ok(lock) => {
                    stopped._lock = Some(lock);
                    return Ok(Ok(Box::new(stopped)));
                }
                Err(e) if e.code == ErrorCode::InvalidState && Instant::now() < deadline => {
                    sleep(Duration::from_millis(200)).await;
                }
                // A shot started in the meantime and is being finished.
                Err(e) if e.code == ErrorCode::InvalidState => {
                    return Ok(Err(Activity { renders: 1, ..Activity::default() }));
                }
                Err(e) => return Err(e),
            }
        }
    }
}

struct Backup {
    layout: Layout,
}

#[async_trait]
impl StateBackup for Backup {
    /// The service is stopped, so the database is one complete file unless it
    /// crashed before.
    async fn back_up(&self, into: &Path) -> Result<()> {
        let failed =
            |_| Error::internal("The state could not be backed up, so the update was not installed.");
        let database = self.layout.state_db();
        let name = database.file_name().expect("the database has a name");
        let mut log = name.to_owned();
        log.push("-wal");
        match fs::metadata(database.with_file_name(log)).await {
            Ok(meta) if meta.len() > 0 => {
                return Err(Error::new(
                    ErrorCode::InvalidState,
                    Stage::Publish,
                    "Frameport did not shut down cleanly last time. Restart it, then install the update.",
                ));
            }
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(failed(e)),
            _ => {}
        }
        match fs::copy(&database, into.join(name)).await {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(failed(e)),
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::unavailable;
    use crate::update_support as support;
    use frameport_core::job::JobState;
    use frameport_ipc::{
        Server,
        testing::{FakeHandler, job},
    };

    #[tokio::test]
    async fn the_gate_refuses_active_work_and_holds_the_lock_when_idle() {
        let dir = tempfile::tempdir().unwrap();
        let layout = Layout::at(dir.path()).unwrap();
        let service = Arc::new(ServiceConnect::new(layout.clone(), Err(unavailable("none"))));
        let gate = Gate { service: service.clone() };
        let handler = FakeHandler::new();
        handler.put_job(job("a", JobState::Rendering));
        handler.respond("service.stop", Ok(serde_json::json!({})));
        let server = Server::bind(&InstanceLock::acquire(&layout).await.unwrap()).unwrap();
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let running = tokio::spawn(server.run(handler.clone(), async { drop(stopped.await) }));

        let busy = gate.try_idle().await.unwrap().err().unwrap();
        assert_eq!(busy.renders, 1);
        assert!(service.may_start());

        // Nor is it idle while it renders for another computer.
        handler.put_job(job("a", JobState::Completed));
        let mut hosting: Status =
            Client::connect(&layout).await.unwrap().call(Request::Status).await.unwrap();
        hosting.hosted = 1;
        handler.respond_once("status", Ok(hosting));
        assert_eq!(gate.try_idle().await.unwrap().err().unwrap().renders, 1);
        assert!(!handler.requests().iter().any(|r| matches!(r, Request::ServiceStop { .. })));

        let watcher = handler.clone();
        tokio::spawn(async move {
            while !watcher.requests().iter().any(|r| matches!(r, Request::ServiceStop { .. })) {
                sleep(Duration::from_millis(5)).await;
            }
            stop.send(()).unwrap();
        });
        let permit = gate.try_idle().await.unwrap().ok().unwrap();
        running.await.unwrap();
        assert!(!service.may_start());
        assert!(InstanceLock::acquire(&layout).await.is_err());
        drop(permit);
        assert!(service.may_start());
        InstanceLock::acquire(&layout).await.unwrap();
    }

    /// Metadata lives for a week or two. The app can wait in the tray longer.
    #[tokio::test]
    async fn a_downloaded_update_is_renewed_with_the_signed_information() {
        let repo = support::TestRepo::new().await;
        let server = support::Server::start(repo.dir.path().join("www")).await;
        let client = support::Client::new(&repo, &server);
        let layout = Layout::at(&client.config.data_dir).unwrap();
        let service = Arc::new(ServiceConnect::new(layout, Err(unavailable("none"))));
        let updates = Updates { updater: client.updater(), service, held: Mutex::default() };
        let (to_ui, mut incoming) = futures::channel::mpsc::unbounded();
        let mut states = || {
            let messages = std::iter::from_fn(|| incoming.try_recv().ok());
            let states = messages.map(|message| match message {
                Incoming::Model(Msg::Update { state, .. }) => state,
                Incoming::Model(other) => panic!("{other:?}"),
                _ => panic!("nothing is installed here"),
            });
            states.collect::<Vec<_>>()
        };
        let until = |days: i32| jiff::Timestamp::now() + support::DAY * days;

        repo.publish_until(1, &[support::entry("1.1.0")], until(1)).await;
        updates.run(UpdateCommand::Automatic(UpdateChannel::Stable), &to_ui).await;
        assert!(matches!(states().last(), Some(UpdateState::Ready(_))));

        repo.publish_until(2, &[support::entry("1.1.0")], until(7)).await;
        for command in [UpdateCommand::Automatic, UpdateCommand::Check] {
            updates.run(command(UpdateChannel::Stable), &to_ui).await;
            // It never stops being ready, so it is not announced again.
            let states = states();
            assert!(matches!(&states[..], [UpdateState::Ready(_)]), "{states:?}");
            let held = updates.held.lock().await;
            let newest = &held.release.as_ref().unwrap().0;
            assert_eq!(held.plan.as_ref().unwrap().release(), newest);
        }
        assert_eq!(server.payload_requests().len(), 1);
    }

    #[tokio::test]
    async fn only_a_complete_database_is_backed_up() {
        let (home, into) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let backup = Backup { layout: Layout::at(home.path()).unwrap() };
        backup.back_up(into.path()).await.unwrap();
        std::fs::write(home.path().join("state.sqlite"), "data").unwrap();
        std::fs::write(home.path().join("state.sqlite-wal"), "").unwrap();
        backup.back_up(into.path()).await.unwrap();
        assert_eq!(std::fs::read(into.path().join("state.sqlite")).unwrap(), b"data");
        std::fs::write(home.path().join("state.sqlite-wal"), "more").unwrap();
        assert_eq!(backup.back_up(into.path()).await.unwrap_err().code, ErrorCode::InvalidState);
    }
}
