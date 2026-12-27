//! Installation, launch check and rollback with fake programs.

use crate::support::*;
use async_trait::async_trait;
use frameport_core::{ErrorCode, Result, api::UpdateChannel::Stable};
use frameport_update::{
    Activity, Applied, ApplyOutcome, CheckOutcome, Hold, IdleGate, IdlePermit, InstallPlan, LaunchState,
    Recovery, StateBackup, Updater,
};
use semver::Version;
use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::Ordering,
    time::Duration,
};

struct Gate(Activity);

#[async_trait]
impl IdleGate for Gate {
    async fn try_idle(&self) -> Result<std::result::Result<IdlePermit, Activity>> {
        Ok(if self.0 == Activity::default() { Ok(Box::new(())) } else { Err(self.0) })
    }
}

/// Copies `state.sqlite` out of the data directory.
struct Database(PathBuf);

#[async_trait]
impl StateBackup for Database {
    async fn back_up(&self, into: &Path) -> Result<()> {
        fs::copy(self.0.join("state.sqlite"), into.join("state.sqlite"))?;
        Ok(())
    }
}

const IDLE: Gate = Gate(Activity { renders: 0, transfers: 0, pending_deliveries: 0 });

fn v(version: &str) -> Version {
    version.parse().unwrap()
}

fn read(path: impl AsRef<Path>) -> String {
    fs::read_to_string(path).unwrap()
}

async fn plan(updater: &Updater) -> InstallPlan {
    match updater.check(Stable).await.unwrap() {
        CheckOutcome::Available { release, .. } => updater.prepare(&release, &|_, _| {}).await.unwrap(),
        other => panic!("{other:?}"),
    }
}

fn applied(outcome: ApplyOutcome) -> Applied {
    match outcome {
        ApplyOutcome::Applied(applied) => applied,
        ApplyOutcome::Busy(activity) => panic!("busy: {activity:?}"),
    }
}

/// What the service of `version` finds when it starts from the installation.
fn start(client: &Client, version: &str) -> LaunchState {
    let installed = client.config.install_path.as_ref().unwrap();
    let program = if client.config.os == "macos" { "Contents/MacOS/frameport" } else { "frameport.exe" };
    Recovery::new(client.config.data_dir.clone()).on_start(&v(version), &installed.join(program)).unwrap()
}

/// The new version migrated the database before it failed.
fn migrate(home: &Path) {
    fs::write(home.join("state.sqlite"), "new state").unwrap();
    fs::write(home.join("state.sqlite-wal"), "new journal").unwrap();
}

fn assert_no_leftovers(home: &Path) {
    let updates = home.join("updates");
    assert!(!updates.join("install.json").exists());
    assert!(!updates.join("rollback").exists());
}

#[cfg(target_os = "macos")]
mod bundle {
    use super::*;
    use std::process::Command;

    /// Publishes `Frameport.app` 1.1.0 and installs 1.0.0.
    async fn setup() -> (TestRepo, Client) {
        let repo = TestRepo::new().await;
        let server = Server::start(repo.dir.path().join("www")).await;
        let build = tempfile::tempdir().unwrap();
        write_app(&build.path().join("Frameport.app"), "new program");
        let archive = build.path().join("update.zip");
        let ok = Command::new("/usr/bin/ditto")
            .args(["-c", "-k", "--keepParent"])
            .args([build.path().join("Frameport.app"), archive.clone()])
            .status()
            .unwrap();
        assert!(ok.success());
        let mut e = entry("1.1.0");
        e.name = "Frameport-1.1.0-macos-arm64.zip".into();
        e.content = fs::read(archive).unwrap();
        (e.os, e.arch) = ("macos", "aarch64");
        repo.publish(1, &[e]).await;

        let mut client = Client::new(&repo, &server);
        let app = client.config.install_path.unwrap().join("Frameport.app");
        write_app(&app, "old program");
        client.config.install_path = Some(app);
        (client.config.os, client.config.arch) = ("macos".into(), "aarch64".into());
        (repo, client)
    }

    fn write_app(app: &Path, content: &str) {
        let programs = app.join("Contents/MacOS");
        fs::create_dir_all(&programs).unwrap();
        fs::write(programs.join("frameport"), content).unwrap();
        std::os::unix::fs::symlink("frameport", programs.join("link")).unwrap();
    }

    fn program(client: &Client) -> String {
        read(client.config.install_path.as_ref().unwrap().join("Contents/MacOS/link"))
    }

    fn folder(client: &Client) -> PathBuf {
        client.config.install_path.as_ref().unwrap().parent().unwrap().into()
    }

    fn workspace(client: &Client) -> PathBuf {
        folder(client).join(".frameport-update")
    }

    async fn install(client: &Client) {
        let updater = client.updater();
        let plan = plan(&updater).await;
        let database = Database(client.config.data_dir.clone());
        let applied = applied(updater.apply(&plan, &IDLE, &database).await.unwrap());
        assert_eq!(applied.relaunch, client.config.install_path);
        assert_eq!(program(client), "new program");
    }

    #[tokio::test]
    async fn swaps_the_bundle_and_confirms() {
        let (_repo, client) = setup().await;
        let home = &client.config.data_dir;
        install(&client).await;
        let recovery = Recovery::new(home.clone());
        assert_eq!(start(&client, "1.1.0"), LaunchState::Trial { from: v("1.0.0"), attempt: 1 });
        let file = client.config.install_path.as_ref().unwrap().join("Contents/MacOS/frameport");
        assert!(recovery.is_unconfirmed(&file).unwrap());
        recovery.confirm().unwrap();
        assert!(!recovery.is_unconfirmed(&file).unwrap());
        assert_eq!(program(&client), "new program");
        assert_no_leftovers(home);
        assert!(!workspace(&client).exists());
        assert_eq!(start(&client, "1.1.0"), LaunchState::Normal);
    }

    #[tokio::test]
    async fn failed_launches_restore_program_and_state() {
        let (_repo, client) = setup().await;
        let home = &client.config.data_dir;
        install(&client).await;
        for attempt in 1..=2 {
            let state = start(&client, "1.1.0");
            assert_eq!(state, LaunchState::Trial { from: v("1.0.0"), attempt });
            migrate(home);
        }
        assert_eq!(
            start(&client, "1.1.0"),
            LaunchState::Restored {
                failed: v("1.1.0"),
                restored: v("1.0.0"),
                relaunch: client.config.install_path.clone().unwrap()
            }
        );
        assert_eq!(program(&client), "old program");
        assert_eq!(read(home.join("state.sqlite")), "old state");
        assert!(!home.join("state.sqlite-wal").exists());
        assert_no_leftovers(home);
        assert_eq!(start(&client, "1.0.0"), LaunchState::Normal);

        // The broken release does not install itself again.
        let CheckOutcome::Available { hold, .. } = client.updater().check(Stable).await.unwrap() else {
            panic!("the release is still offered")
        };
        assert_eq!(hold, Some(Hold::FailedLaunch));
    }

    #[tokio::test]
    async fn interrupted_restore_finishes_on_the_next_start() {
        let (_repo, client) = setup().await;
        let home = &client.config.data_dir;
        install(&client).await;
        migrate(home);
        let recovery = Recovery::new(home.clone());

        // Without the state backup the restore stops after the bundle swap.
        let backup = home.join("updates/rollback/state");
        let aside = home.join("aside");
        fs::rename(&backup, &aside).unwrap();
        recovery.restore().unwrap_err();
        assert_eq!(program(&client), "old program");
        fs::rename(&aside, &backup).unwrap();

        let state = start(&client, "1.0.0");
        assert!(matches!(state, LaunchState::Restored { .. }), "{state:?}");
        assert_eq!(program(&client), "old program", "not swapped a second time");
        assert_eq!(read(home.join("state.sqlite")), "old state");
        assert_no_leftovers(home);
    }

    #[tokio::test]
    async fn active_work_blocks_installation() {
        let (_repo, client) = setup().await;
        let updater = client.updater();
        let plan = plan(&updater).await;
        let database = Database(client.config.data_dir.clone());
        for activity in [
            Activity { renders: 1, ..Default::default() },
            Activity { transfers: 1, ..Default::default() },
            Activity { pending_deliveries: 1, ..Default::default() },
        ] {
            match updater.apply(&plan, &Gate(activity), &database).await.unwrap() {
                ApplyOutcome::Busy(reported) => assert_eq!(reported, activity),
                ApplyOutcome::Applied(_) => panic!("installed during {activity:?}"),
            }
            assert_eq!(program(&client), "old program");
            assert_no_leftovers(&client.config.data_dir);
        }
        applied(updater.apply(&plan, &IDLE, &database).await.unwrap());
        assert_eq!(program(&client), "new program");
    }

    #[tokio::test]
    async fn a_bad_platform_signature_changes_nothing() {
        let (_repo, client) = setup().await;
        let updater = client.updater();
        let CheckOutcome::Available { release, .. } = updater.check(Stable).await.unwrap() else { panic!() };
        let plan = updater.prepare(&release, &|_, _| {}).await.unwrap();

        client.verifier.refuse.store(true, Ordering::SeqCst);
        let e = updater.prepare(&release, &|_, _| {}).await.unwrap_err();
        assert_eq!(e.code, ErrorCode::UpdateRejected);
        // Changed between preparation and installation.
        let database = Database(client.config.data_dir.clone());
        let e = updater.apply(&plan, &IDLE, &database).await.err().unwrap();
        assert_eq!(e.code, ErrorCode::UpdateRejected);
        assert_eq!(program(&client), "old program");
        assert_no_leftovers(&client.config.data_dir);
        assert!(!workspace(&client).exists());
    }

    #[tokio::test]
    async fn a_read_only_program_folder_is_explained() {
        use std::os::unix::fs::PermissionsExt;
        let (_repo, client) = setup().await;
        let updater = client.updater();
        let plan = plan(&updater).await;
        let folder = folder(&client);
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o555)).unwrap();
        let result = updater.apply(&plan, &IDLE, &Database(client.config.data_dir.clone())).await;
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(result.err().unwrap().code, ErrorCode::PermissionDenied);
        assert_eq!(program(&client), "old program");
        assert_no_leftovers(&client.config.data_dir);
    }

    #[tokio::test]
    async fn a_copy_from_another_place_leaves_the_update_alone() {
        let (_repo, client) = setup().await;
        let home = &client.config.data_dir;
        install(&client).await;
        let recovery = Recovery::new(home.clone());
        let elsewhere = home.join("frameport");
        fs::write(&elsewhere, "development build").unwrap();
        for _ in 0..5 {
            assert_eq!(recovery.on_start(&v("1.1.0"), &elsewhere).unwrap(), LaunchState::Normal);
        }
        assert!(!recovery.is_unconfirmed(&elsewhere).unwrap());
        assert_eq!(start(&client, "1.1.0"), LaunchState::Trial { from: v("1.0.0"), attempt: 1 });
    }

    #[tokio::test]
    async fn a_failed_version_that_works_on_the_next_try_is_no_longer_marked() {
        let (_repo, client) = setup().await;
        let recovery = Recovery::new(client.config.data_dir.clone());
        install(&client).await;
        recovery.restore().unwrap();
        assert!(recovery.has_failed(&v("1.1.0")).unwrap());
        install(&client).await;
        start(&client, "1.1.0");
        recovery.confirm().unwrap();
        assert!(!recovery.has_failed(&v("1.1.0")).unwrap());
    }

    #[tokio::test]
    async fn a_second_update_waits_for_the_launch_check() {
        let (_repo, client) = setup().await;
        install(&client).await;
        let updater = client.updater();
        let plan = plan(&updater).await;
        let database = Database(client.config.data_dir.clone());
        let e = updater.apply(&plan, &IDLE, &database).await.err().unwrap();
        assert_eq!(e.code, ErrorCode::InvalidState);
    }
}

/// The Windows path, with a shell script in place of the installer.
mod installer {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    async fn setup() -> (TestRepo, Client) {
        let repo = TestRepo::new().await;
        let server = Server::start(repo.dir.path().join("www")).await;
        let mut client = Client::new(&repo, &server);
        let program = client.config.install_path.clone().unwrap();
        fs::write(program.join("removed.dll"), "old library").unwrap();
        let mut e = entry("1.1.0");
        e.content = b"#!/bin/sh\nset -e\nprintf 'new program' > \"$1/frameport.exe\"\n\
            printf 'new library' > \"$1/added.dll\"\nrm \"$1/removed.dll\"\ntouch \"$1/done\"\n"
            .to_vec();
        repo.publish(1, &[e]).await;
        client.config.installer_args = vec![program.to_str().unwrap().into()];
        (repo, client)
    }

    fn make_executable(home: &Path) {
        let folder = fs::read_dir(home.join("updates/downloads")).unwrap().next().unwrap().unwrap().path();
        let file = folder.join("Frameport-1.1.0-setup.exe");
        fs::set_permissions(file, fs::Permissions::from_mode(0o755)).unwrap();
    }

    async fn install(client: &Client) {
        let updater = client.updater();
        let plan = plan(&updater).await;
        make_executable(&client.config.data_dir);
        let database = Database(client.config.data_dir.clone());
        let applied = applied(updater.apply(&plan, &IDLE, &database).await.unwrap());
        assert_eq!(applied.relaunch, None);
        let done = client.config.install_path.as_ref().unwrap().join("done");
        tokio::time::timeout(Duration::from_secs(20), async {
            while !done.exists() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
    }

    fn assert_old_program(client: &Client) {
        let program = client.config.install_path.as_ref().unwrap();
        assert_eq!(read(program.join("frameport.exe")), "old program");
        assert_eq!(read(program.join("removed.dll")), "old library");
        assert_eq!(fs::read_dir(program).unwrap().count(), 2, "files of the new version are gone");
    }

    #[tokio::test]
    async fn failed_launches_restore_program_and_state() {
        let (_repo, client) = setup().await;
        let home = &client.config.data_dir;
        install(&client).await;
        for attempt in 1..=2 {
            let state = start(&client, "1.1.0");
            assert_eq!(state, LaunchState::Trial { from: v("1.0.0"), attempt });
            migrate(home);
        }
        let state = start(&client, "1.1.0");
        assert!(matches!(state, LaunchState::Restored { .. }), "{state:?}");
        assert_old_program(&client);
        assert_eq!(read(home.join("state.sqlite")), "old state");
        assert_no_leftovers(home);
    }

    #[tokio::test]
    async fn a_half_finished_installer_is_undone() {
        let (_repo, client) = setup().await;
        install(&client).await;
        let state = start(&client, "1.0.0");
        assert_eq!(state, LaunchState::NotInstalled { version: v("1.1.0") });
        assert_old_program(&client);
        assert_no_leftovers(&client.config.data_dir);
    }

    #[tokio::test]
    async fn a_manual_install_of_a_third_version_wins() {
        let (_repo, client) = setup().await;
        install(&client).await;
        let state = start(&client, "1.2.0");
        assert_eq!(state, LaunchState::NotInstalled { version: v("1.1.0") });
        assert_eq!(read(client.config.install_path.unwrap().join("frameport.exe")), "new program");
    }

    #[tokio::test]
    async fn a_file_changed_after_preparation_is_not_run() {
        let (_repo, client) = setup().await;
        let updater = client.updater();
        let plan = plan(&updater).await;
        let home = &client.config.data_dir;
        make_executable(home);
        let folder = fs::read_dir(home.join("updates/downloads")).unwrap().next().unwrap().unwrap().path();
        fs::write(folder.join("Frameport-1.1.0-setup.exe"), "#!/bin/sh\nexit 0\n").unwrap();
        let e = updater.apply(&plan, &IDLE, &Database(home.clone())).await.err().unwrap();
        assert_eq!(e.code, ErrorCode::UpdateRejected);
        assert_eq!(read(client.config.install_path.unwrap().join("frameport.exe")), "old program");
        assert_no_leftovers(home);
    }

    #[tokio::test]
    async fn an_installer_that_cannot_start_changes_nothing() {
        let (_repo, client) = setup().await;
        let updater = client.updater();
        // Without execute permission the script cannot start.
        let plan = plan(&updater).await;
        let e = updater.apply(&plan, &IDLE, &Database(client.config.data_dir.clone())).await.err().unwrap();
        assert_eq!(e.code, ErrorCode::PermissionDenied);
        assert_old_program(&client);
        assert_no_leftovers(&client.config.data_dir);
    }
}

#[tokio::test]
async fn development_builds_check_but_never_install() {
    let repo = TestRepo::new().await;
    let server = Server::start(repo.dir.path().join("www")).await;
    repo.publish(1, &[entry("1.1.0")]).await;
    let mut client = Client::new(&repo, &server);
    client.config.install_path = None;
    let updater = client.updater();
    let CheckOutcome::Available { release, .. } = updater.check(Stable).await.unwrap() else { panic!() };
    let e = updater.prepare(&release, &|_, _| {}).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidState);
    assert!(server.payload_requests().is_empty());
}
