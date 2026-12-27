//! The service dies without a chance to clean up.

use crate::harness::*;
use serde_json::json;

#[tokio::test]
async fn a_killed_service_recovers_its_render_and_its_watchers() {
    let device = Device::renderer().await;
    let mut service = device.serve().await;
    let submitted = device.submit(&batch("scene", &[slow("a", 2), shot("b")])).await;
    let id = text(&submitted["batch_id"]);
    let jobs = [text(&submitted["jobs"][0]["id"]), text(&submitted["jobs"][1]["id"])];
    let mut watch = device.spawn(&["watch", "--batch", &id, "--jsonl"]);
    let mut seen = Vec::new();
    while seen.last().is_none_or(|e: &serde_json::Value| e["state"] != "rendering") {
        seen.push(watch.event().await);
    }
    // SIGKILL, or TerminateProcess on Windows.
    service.kill().await.unwrap();
    assert!(device.delivered().is_empty());

    // The watcher only waits. The next command starts the service again.
    assert_eq!(device.json(&["service", "status"]).await["running"], false);
    device.json(&["status"]).await;
    let out = watch.finish().await.ok();
    assert!(out.stderr.contains("Reconnected"), "{}", out.stderr);
    seen.extend(out.lines());
    let mut cursors: Vec<_> = seen.iter().map(|e| text(&e["cursor"])).collect();
    let count = cursors.len();
    cursors.dedup();
    assert_eq!(cursors.len(), count, "events were repeated: {seen:?}");
    assert_eq!(seen.last().unwrap()["type"], "batch.finished");
    // The lost attempt waits a little before it is repeated, so the second shot may be first.
    let mut ended = outcomes(&seen);
    ended.sort();
    let mut expected = jobs.map(|job| (job, "job.completed".to_owned()));
    expected.sort();
    assert_eq!(ended, expected);
    assert_eq!(device.delivered(), [three("a"), three("b")].concat());

    // Nothing was submitted or delivered a second time.
    let listed = device.json(&["jobs", "list", "--batch", &id]).await;
    assert_eq!(listed.as_array().unwrap().len(), 2);
    let report = read_json(&device.path("renders/a.json"));
    let video = std::fs::read(device.path("renders/a.mp4")).unwrap();
    assert_eq!(report["media"]["info"]["digest"], frameport_core::Digest::of(&video).to_string());
}

#[tokio::test]
async fn queued_work_survives_a_kill_without_any_client() {
    let device = Device::renderer().await;
    let mut service = device.serve().await;
    device.json(&["queue", "pause"]).await;
    let submitted = device.submit(&batch("scene", &[shot("a"), shot("b")])).await;
    service.kill().await.unwrap();
    // The inputs were copied, so the originals are not needed any more.
    std::fs::remove_dir_all(device.path("assets")).unwrap();

    let status = device.json(&["status"]).await;
    assert_eq!((&status["queue_paused"], &status["queued"]), (&json!(true), &json!(2)));
    device.json(&["queue", "resume"]).await;
    device.json(&["jobs", "wait", "--batch", &text(&submitted["batch_id"])]).await;
    assert_eq!(device.delivered(), [three("a"), three("b")].concat());
}
