//! Submitting, finding and controlling shots with separate processes.

use crate::harness::*;
use frameport_ipc::{InstanceLock, Server};
use serde_json::{Value, json};
use std::{path::Path, process::Stdio, time::Duration};
use tokio::io::AsyncWriteExt;

#[tokio::test]
async fn a_shot_is_submitted_left_alone_and_found_again() {
    let device = Device::renderer().await;
    device.write("shot.json", &shot("intro-v1"));
    let report = device.json(&["validate", "shot.json", "--worker", "local", "--output", "./renders"]).await;
    assert_eq!((&report["valid"], &report["expected_frames"]), (&json!(true), &json!(20)));
    let submit = ["submit", "shot.json", "--worker", "local", "--output", "./renders"];
    let submitted = device.json(&submit).await;
    assert_eq!((&submitted["existing"], &submitted["jobs"][0]["attempt"]), (&json!(false), &json!(1)));

    // From here on only the external ID is known.
    let found = device.json(&["jobs", "list", "--external-id", "intro-v1"]).await;
    assert_eq!(found.as_array().unwrap().len(), 1);
    let job = text(&found[0]["id"]);
    let event = device.json(&["jobs", "wait", &job, "--timeout", "60"]).await;
    assert_eq!(event["type"], "job.completed");
    assert_eq!(Path::new(&text(&event["artifacts"]["video"])), Path::new("renders/intro-v1.mp4"));

    // The paths work from the caller's directory, and the files are complete.
    let report = read_json(&device.path(&text(&event["artifacts"]["report"])));
    let video = std::fs::read(device.path(&text(&event["artifacts"]["video"]))).unwrap();
    assert_eq!(report["media"]["passed"], true);
    assert_eq!(report["media"]["info"]["digest"], frameport_core::Digest::of(&video).to_string());
    assert_eq!(report["media"]["info"]["frames"], 20);
    assert_eq!(device.delivered(), three("intro-v1"));

    let copied = device.json(&["jobs", "fetch", &job, "--output", "./copy"]).await;
    assert_eq!(Path::new(&text(&copied["video"])), Path::new("copy/intro-v1.mp4"));
    assert_eq!(std::fs::read(device.path("copy/intro-v1.mp4")).unwrap(), video);
}

#[tokio::test]
async fn a_repeated_submission_never_renders_twice() {
    let device = Device::renderer().await;
    device.write("shot.json", &shot("intro"));
    let submit = ["submit", "shot.json", "--worker", "local", "--output", "./renders", "--json"];
    // Two agents at the same time, then one that lost its notes.
    let (a, b) = tokio::join!(device.run(&submit), device.run(&submit));
    let (a, b) = (a.ok().json(), b.ok().json());
    assert_ne!(a["existing"], b["existing"]);
    let job = text(&a["jobs"][0]["id"]);
    device.json(&["jobs", "wait", &job]).await;
    let again = device.json(&submit[..submit.len() - 1]).await;
    for reply in [&b, &again] {
        assert_eq!(reply["jobs"][0]["id"], *job);
    }
    assert_eq!((&again["existing"], &again["jobs"][0]["attempt"]), (&json!(true), &json!(1)));
    assert_eq!(device.json(&["jobs", "list"]).await.as_array().unwrap().len(), 1);

    // The same ID with other content is a conflict, not a new take.
    let mut changed = shot("intro");
    changed["settings"]["end_tick"] = json!(30);
    device.write("shot.json", &changed);
    let refused = device.run(&submit).await;
    assert_eq!((refused.code, &refused.json()["error"]["code"]), (13, &json!("EXTERNAL_ID_CONFLICT")));

    // A new ID may not replace the file of an earlier take.
    changed["external_id"] = json!("intro-v2");
    device.write("shot.json", &changed);
    let refused = device.run(&submit).await;
    assert_eq!((refused.code, &refused.json()["error"]["code"]), (13, &json!("DESTINATION_EXISTS")));
}

#[tokio::test]
async fn a_cancelled_shot_stops_and_leaves_no_files() {
    let device = Device::renderer().await;
    let job = device.submit_shot(&slow("endless", 3000)).await;
    device.reaches(&job, "rendering").await;
    let wait = device.spawn(&["jobs", "wait", &job, "--json"]);
    device.json(&["jobs", "cancel", &job]).await;
    let out = wait.finish().await;
    let event = out.json();
    assert_eq!((out.code, &event["type"]), (7, &json!("job.cancelled")));
    assert_eq!(event["error"]["code"], "CANCELLED");
    assert!(device.delivered().is_empty());
    // Asking again is harmless.
    assert_eq!(device.json(&["jobs", "cancel", &job]).await["state"], "cancelled");
}

#[tokio::test]
async fn a_failed_shot_can_be_retried_without_a_new_submission() {
    let device = Device::renderer().await;
    let job = device.submit_shot(&simulated("take", json!({"fail_first_attempts": 1}))).await;
    let failed = device.run(&["jobs", "wait", &job, "--json"]).await;
    assert_eq!((failed.code, &failed.json()["error"]["code"]), (9, &json!("RENDER_FAILED")));
    assert!(device.delivered().is_empty());

    let retried = device.json(&["jobs", "retry", &job]).await;
    assert_eq!((&retried["id"], &retried["attempt"]), (&json!(job), &json!(2)));
    let done = device.json(&["jobs", "wait", &job]).await;
    assert_eq!((&done["type"], &done["attempt"]), (&json!("job.completed"), &json!(2)));
    assert_eq!(device.delivered(), three("take"));
    let logs = device.json(&["jobs", "logs", &job]).await;
    let attempts: Vec<_> = logs.as_array().unwrap().iter().map(|l| l["attempt"].clone()).collect();
    assert_eq!(attempts, [1, 2]);
    // A finished take is never repeated.
    assert_eq!(device.run(&["jobs", "retry", &job]).await.code, 3);
}

#[tokio::test]
async fn an_invalid_shot_is_refused_with_every_reason() {
    let device = Device::renderer().await;
    let mut manifest = shot("bad");
    manifest["settings"]["width"] = json!(65);
    manifest["settings"]["end_tick"] = json!(0);
    device.write("shot.json", &manifest);
    let out = device.run(&["validate", "shot.json", "--json"]).await;
    assert_eq!((out.code, out.json()["errors"].as_array().unwrap().len()), (3, 2));
    let out = device.run(&["submit", "shot.json", "--output", "./renders", "--json"]).await;
    assert_eq!((out.code, &out.json()["error"]["code"]), (3, &json!("INVALID_MANIFEST")));

    let mut manifest = shot("other");
    manifest["profile"] = json!("missing");
    device.write("shot.json", &manifest);
    let out = device.run(&["submit", "shot.json", "--output", "./renders", "--json"]).await;
    assert_eq!((out.code, &out.json()["error"]["code"]), (14, &json!("NOT_FOUND")));
    assert_eq!(device.json(&["jobs", "list"]).await, json!([]));
}

#[tokio::test]
async fn a_paused_queue_keeps_its_shots() {
    let device = Device::renderer().await;
    device.json(&["queue", "pause"]).await;
    let job = device.submit_shot(&shot("later")).await;
    let status = device.json(&["status"]).await;
    assert_eq!((&status["queue_paused"], &status["queued"]), (&json!(true), &json!(1)));
    let out = device.run(&["jobs", "wait", &job, "--timeout", "1", "--json"]).await;
    assert_eq!((out.code, &out.json()["error"]["code"]), (6, &json!("TIMEOUT")));
    device.json(&["queue", "resume"]).await;
    device.json(&["jobs", "wait", &job]).await;
    assert_eq!(device.delivered(), three("later"));
}

#[tokio::test]
async fn commands_share_one_service_and_can_stop_it() {
    let device = Device::blank();
    assert_eq!(device.json(&["service", "status"]).await["running"], false);
    // They all find no service and race to start one.
    let race = futures::future::join_all((0..6).map(|_| device.json(&["status"]))).await;
    assert!(race.iter().all(|s| s["state"] == "offline"), "{race:?}");
    let second = device.run(&["service", "run", "--json"]).await;
    assert_eq!((second.code, &second.json()["error"]["code"]), (3, &json!("INVALID_STATE")));

    device.set("discovery", "false").await;
    device.set("simulated_renderer", "true").await;
    device.save_profile().await;
    let job = device.submit_shot(&slow("last", 1)).await;
    device.reaches(&job, "rendering").await;
    // The default lets the active shot finish.
    assert_eq!(device.json(&["service", "stop"]).await["stopping"], true);
    device.until_running(false).await;
    assert_eq!(device.delivered(), three("last"));
}

/// A stopping service can take a connection and close it without an answer.
#[tokio::test]
async fn a_service_that_closes_meanwhile_is_not_running() {
    for command in ["status", "stop"] {
        let device = Device::blank();
        let lock = InstanceLock::acquire(&device.layout()).await.unwrap();
        let server = Server::bind(&lock).unwrap();
        let args = ["service", command];
        let asked = device.json(&args);
        tokio::pin!(asked);
        let early = tokio::time::timeout(Duration::from_secs(1), &mut asked).await;
        assert!(early.is_err(), "nobody answers yet");
        drop(server);
        let state = asked.await;
        assert_eq!((&state["running"], &state["stopping"]), (&json!(false), &json!(false)), "{command}");
    }
}

#[tokio::test]
async fn an_mcp_client_uses_the_same_queue() {
    let device = Device::renderer().await;
    device.write("shot.json", &shot("intro"));
    let mut command = device.command(&["mcp"]);
    command.stdin(Stdio::piped());
    let (mut server, mut stdin) = Running::with_stdin(command);
    let mut request = async |id: u64, method: &str, params: Value| {
        let message = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        stdin.write_all(format!("{message}\n").as_bytes()).await.unwrap();
        server.event().await["result"].clone()
    };
    let client = json!({"name": "test", "version": "1"});
    request(
        1,
        "initialize",
        json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": client}),
    )
    .await;
    let submit = json!({"manifest_path": "shot.json", "worker": "local", "output_directory": "./renders"});
    let submitted = request(2, "tools/call", json!({"name": "submit", "arguments": submit})).await;
    let job = text(&submitted["structuredContent"]["jobs"][0]["id"]);
    let wait = json!({"name": "wait_for_job", "arguments": {"job_id": job}});
    let waited = request(3, "tools/call", wait).await;
    assert_eq!(waited["structuredContent"]["outcome"], "completed");
    assert_eq!(device.json(&["jobs", "get", &job]).await["state"], "completed");
    assert_eq!(device.delivered(), three("intro"));
}

/// The switch that keeps tests out of the keychain must not weaken a real build.
#[cfg(not(debug_assertions))]
#[tokio::test]
async fn release_builds_refuse_the_test_identity() {
    let device = Device::blank();
    let identity = device.path("identity");
    for args in [&["status", "--json"][..], &["service", "run", "--json"]] {
        let mut command = device.command(args);
        command.env(TEST_IDENTITY, &identity);
        let out = finish(command).await;
        assert_eq!((out.code, &out.json()["error"]["code"]), (3, &json!("INVALID_INPUT")));
    }
    assert!(!identity.exists() && !device.data().exists());
}
