//! The launch check after an update, with the real program in an app bundle.

use crate::harness::*;
use frameport_ipc::InstanceLock;
use frameport_store::Store;
use serde_json::json;
use std::{fs, os::unix::fs::MetadataExt, path::Path};

const PROGRAM: &str = "Contents/Helpers/frameport";

fn write_app(app: &Path, name: &str) {
    fs::create_dir_all(app.join("Contents/Helpers")).unwrap();
    fs::copy(FRAMEPORT, app.join(PROGRAM)).unwrap();
    fs::write(app.join("name"), name).unwrap();
}

/// One command, and the service it starts goes through both failed starts and
/// the rollback before it answers.
#[tokio::test]
async fn a_command_gets_the_previous_version_when_the_new_one_does_not_work() {
    let device = Device::blank();
    device.set("discovery", "false").await;
    device.set("device_name", "Desk").await;
    device.run(&["service", "stop", "--now"]).await.ok();
    device.until_running(false).await;

    // What the updater leaves behind when it exits.
    let folder = fs::canonicalize(device.project()).unwrap().join("Applications");
    let (app, workspace) = (folder.join("Frameport.app"), folder.join(".frameport-update"));
    write_app(&app, "new");
    write_app(&workspace.join("Frameport.app"), "old");
    let updates = device.data().join("updates");
    let backup = updates.join("rollback/state");
    fs::create_dir_all(&backup).unwrap();
    // The service answers no more, but may still be closing its files.
    let closed = InstanceLock::acquire(&device.layout()).await.unwrap();
    Store::open(&device.data()).unwrap().db.backup_to(&backup.join("state.sqlite")).unwrap();
    drop(closed);
    let new_bundle = fs::metadata(&app).unwrap().ino();
    let record = json!({
        "from": "0.0.1", "to": env!("CARGO_PKG_VERSION"), "install_path": app,
        "method": {"kind": "swap", "workspace": workspace, "new_bundle": new_bundle},
        "phase": "installing", "attempts": 0
    });
    fs::write(updates.join("install.json"), record.to_string()).unwrap();
    fs::write(device.layout().state_db(), "a failed migration").unwrap();

    let mut command = device.program(app.join(PROGRAM));
    command.args(["settings", "get", "--json"]);
    let output = finish(command).await;
    let logs = fs::read_dir(device.data().join("logs")).unwrap();
    let logs: String = logs.map(|f| fs::read_to_string(f.unwrap().path()).unwrap_or_default()).collect();
    assert_eq!(output.code, 0, "{}\n{logs}", output.stderr);
    let settings = output.json();
    assert_eq!(settings["device_name"], "Desk");
    assert_eq!(fs::read_to_string(app.join("name")).unwrap(), "old");
    assert!(!updates.join("install.json").exists() && !workspace.exists());
    device.run(&["service", "stop", "--now"]).await.ok();
}

/// Replacing the app in the Finder leaves the old service running.
#[tokio::test]
async fn a_service_hands_over_to_a_version_that_was_installed_by_hand() {
    let device = Device::blank();
    device.set("discovery", "false").await;
    device.run(&["service", "stop", "--now"]).await.ok();
    device.until_running(false).await;

    let app = fs::canonicalize(device.project()).unwrap().join("Frameport.app");
    write_app(&app, "old");
    let mut command = device.program(app.join(PROGRAM));
    command.args(["settings", "get"]);
    finish(command).await.ok();
    let starts = || {
        let logs = fs::read_dir(device.data().join("logs")).unwrap();
        let text: String = logs.map(|f| fs::read_to_string(f.unwrap().path()).unwrap_or_default()).collect();
        text.matches("the service is ready").count()
    };
    let before = starts();

    fs::remove_dir_all(&app).unwrap();
    write_app(&app, "new");
    for _ in 0..200 {
        if starts() > before {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(starts(), before + 1);
    device.until_running(true).await;
    device.run(&["service", "stop", "--now"]).await.ok();
    device.until_running(false).await;
}
