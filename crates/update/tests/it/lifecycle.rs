//! Whole updates: the real updater, and the real service as the new version.
//! The program in each bundle is only its version number.

use crate::support::*;
use async_trait::async_trait;
use frameport_core::{
    Result,
    api::{Request, Settings, StopMode, UpdateChannel::Stable},
};
use frameport_ipc::{Client as Connection, InstanceLock, Layout};
use frameport_net::MemoryStore;
use frameport_service::{NotStarted, RunOptions, Service};
use frameport_update::{
    Activity, ApplyOutcome, CheckOutcome, Hold, IdleGate, IdlePermit, Recovery, StateBackup,
};
use std::{fs, path::Path, process::Command, sync::Arc};

const PROGRAM: &str = "Contents/Helpers/frameport";

/// One computer with Frameport 1.0.0 in its applications folder.
struct Computer {
    client: Client,
    layout: Layout,
    repo: TestRepo,
    metadata: u64,
}

/// Holds the lock of the stopped service, as the app does.
struct Stopped(Layout);

#[async_trait]
impl IdleGate for Stopped {
    async fn try_idle(&self) -> Result<std::result::Result<IdlePermit, Activity>> {
        Ok(Ok(Box::new(InstanceLock::acquire(&self.0).await?)))
    }
}

#[async_trait]
impl StateBackup for Stopped {
    async fn back_up(&self, into: &Path) -> Result<()> {
        fs::copy(self.0.state_db(), into.join("state.sqlite"))?;
        Ok(())
    }
}

fn write_app(app: &Path, version: &str) {
    let program = app.join(PROGRAM);
    fs::create_dir_all(program.parent().unwrap()).unwrap();
    fs::write(program, version).unwrap();
}

impl Computer {
    async fn new() -> Self {
        let repo = TestRepo::new().await;
        let server = Server::start(repo.dir.path().join("www")).await;
        let mut client = Client::new(&repo, &server);
        fs::remove_file(client.config.data_dir.join("state.sqlite")).unwrap();
        let app = client.config.install_path.unwrap().join("Frameport.app");
        write_app(&app, "1.0.0");
        client.config.install_path = Some(app);
        (client.config.os, client.config.arch) = ("macos".into(), "aarch64".into());
        let layout = Layout::at(&client.config.data_dir).unwrap();
        Self { client, layout, repo, metadata: 0 }
    }

    fn app(&self) -> &Path {
        self.client.config.install_path.as_deref().unwrap()
    }

    fn installed(&self) -> String {
        fs::read_to_string(self.app().join(PROGRAM)).unwrap()
    }

    /// Runs whatever is installed until it works, like the system would.
    /// Returns the versions that ran.
    async fn launch(&self) -> (Vec<String>, Service) {
        let mut ran = Vec::new();
        loop {
            assert!(ran.len() < 5, "it never settles: {ran:?}");
            ran.push(self.installed());
            let options = RunOptions {
                secrets: Some(Arc::new(MemoryStore::default())),
                program: Some(self.app().join(PROGRAM)),
                version: self.installed().parse().unwrap(),
                ..RunOptions::default()
            };
            match Service::start(self.layout.clone(), options).await {
                Ok(service) => return (ran, service),
                Err(NotStarted::StartAgain) => {}
                Err(NotStarted::Failed(e)) => panic!("{ran:?}: {e:?}"),
            }
        }
    }

    /// What the app does from the check to its own exit.
    async fn update(&mut self, version: &'static str) {
        self.offer(version).await;
        self.client.config.current_version = self.installed().parse().unwrap();
        let updater = self.client.updater();
        let CheckOutcome::Available { release, .. } = updater.check(Stable).await.unwrap() else { panic!() };
        let plan = updater.prepare(&release, &|_, _| {}).await.unwrap();
        let stopped = Stopped(self.layout.clone());
        match updater.apply(&plan, &stopped, &stopped).await.unwrap() {
            ApplyOutcome::Applied(applied) => assert_eq!(applied.relaunch.as_deref(), Some(self.app())),
            ApplyOutcome::Busy(activity) => panic!("busy: {activity:?}"),
        }
        assert_eq!(self.installed(), version);
    }

    async fn offer(&mut self, version: &'static str) {
        let build = tempfile::tempdir().unwrap();
        write_app(&build.path().join("Frameport.app"), version);
        let archive = build.path().join("update.zip");
        let mut ditto = Command::new("/usr/bin/ditto");
        ditto.args(["-c", "-k", "--keepParent"]).arg(build.path().join("Frameport.app")).arg(&archive);
        assert!(ditto.status().unwrap().success());
        let mut e = entry(version);
        e.name = format!("Frameport-{version}-macos-arm64.zip");
        e.content = fs::read(archive).unwrap();
        (e.os, e.arch) = ("macos", "aarch64");
        self.metadata += 1;
        self.repo.publish(self.metadata, &[e]).await;
    }

    async fn call<T: serde::de::DeserializeOwned>(&self, request: Request) -> T {
        Connection::connect(&self.layout).await.unwrap().call(request).await.unwrap()
    }

    /// Nothing is left of the update.
    fn assert_settled(&self) {
        let updates = self.layout.home().join("updates");
        assert!(!updates.join("install.json").exists() && !updates.join("rollback").exists());
        assert!(!self.app().with_file_name(".frameport-update").exists());
    }
}

fn named(name: &str) -> Settings {
    Settings { device_name: name.into(), discovery: false, ..Settings::default() }
}

#[tokio::test]
async fn two_updates_in_a_row_are_confirmed_by_the_service() {
    let mut computer = Computer::new().await;
    let (_, service) = computer.launch().await;
    let _: Settings = computer.call(Request::SettingsSet(Box::new(named("Desk")))).await;
    service.stop(StopMode::Drain).await;

    for version in ["1.1.0", "1.2.0"] {
        computer.update(version).await;
        let (ran, service) = computer.launch().await;
        assert_eq!(ran, [version]);
        // Settled before the first client gets an answer.
        computer.assert_settled();
        let settings: Settings = computer.call(Request::SettingsGet).await;
        assert_eq!(settings.device_name, "Desk");
        service.stop(StopMode::Drain).await;
    }
}

#[tokio::test]
async fn a_version_that_never_becomes_healthy_is_rolled_back_with_its_state() {
    let mut computer = Computer::new().await;
    let (_, service) = computer.launch().await;
    let _: Settings = computer.call(Request::SettingsSet(Box::new(named("Desk")))).await;
    service.stop(StopMode::Drain).await;

    computer.update("1.1.0").await;
    // Its migration goes wrong.
    fs::write(computer.layout.state_db(), "not a database").unwrap();
    let (ran, service) = computer.launch().await;
    assert_eq!(ran, ["1.1.0", "1.1.0", "1.1.0", "1.0.0"]);
    computer.assert_settled();
    let settings: Settings = computer.call(Request::SettingsGet).await;
    assert_eq!(settings.device_name, "Desk");
    service.stop(StopMode::Drain).await;
    assert!(Recovery::new(computer.layout.home().into()).has_failed(&"1.1.0".parse().unwrap()).unwrap());

    // The bad release waits for the user, and the fixed one installs.
    computer.client.config.current_version = "1.0.0".parse().unwrap();
    let offered = computer.client.updater().check(Stable).await.unwrap();
    assert!(matches!(offered, CheckOutcome::Available { hold: Some(Hold::FailedLaunch), .. }), "{offered:?}");
    computer.update("1.1.1").await;
    let (ran, service) = computer.launch().await;
    assert_eq!(ran, ["1.1.1"]);
    computer.assert_settled();
    service.stop(StopMode::Drain).await;
}

#[tokio::test]
async fn without_an_update_a_start_reads_and_writes_nothing_about_it() {
    let computer = Computer::new().await;
    let (ran, service) = computer.launch().await;
    assert_eq!(ran, ["1.0.0"]);
    assert!(!computer.layout.home().join("updates").exists());
    service.stop(StopMode::Drain).await;
}
