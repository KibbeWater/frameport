//! Watching. No command here asks for a state again and again.

use crate::harness::*;
use frameport_core::Timestamp;
use serde_json::{Value, json};

#[tokio::test]
async fn each_finished_shot_of_a_running_batch_can_be_used_at_once() {
    let device = Device::renderer().await;
    let shots = [shot("a"), shot("b"), slow("c", 3000)];
    let submitted = device.submit(&batch("scene", &shots)).await;
    let id = text(&submitted["batch_id"]);
    let jobs: Vec<_> = (0..3).map(|n| text(&submitted["jobs"][n]["id"])).collect();
    let mut watch = device.spawn(&["watch", "--batch", &id, "--terminal-only", "--jsonl"]);
    for (job, name) in jobs.iter().zip(["a", "b"]) {
        let event = watch.event().await;
        assert_eq!((&event["type"], &event["job_id"]), (&json!("job.completed"), &json!(job)));
        let video = device.path(&text(&event["artifacts"]["video"]));
        assert!(video.ends_with(format!("renders/{name}.mp4")) && video.is_file());
    }
    // The third shot is still being rendered, so nothing else was printed.
    device.json(&["jobs", "cancel", &jobs[2]]).await;
    let out = watch.finish().await;
    let events = out.lines();
    assert_eq!((out.code, events.len()), (10, 2));
    assert_eq!((&events[0]["type"], &events[0]["job_id"]), (&json!("job.cancelled"), &json!(jobs[2])));
    let summary = &events[1]["summary"];
    assert_eq!((&events[1]["type"], &summary["total"]), (&json!("batch.finished"), &json!(3)));
    assert_eq!((&summary["completed"], &summary["cancelled"]), (&json!(jobs[..2]), &json!([jobs[2]])));
}

#[tokio::test]
async fn a_mixed_batch_has_its_own_exit_code_and_only_failures_are_retried() {
    let device = Device::renderer().await;
    let failing = simulated("bad", json!({"fail_first_attempts": 1}));
    let submitted = device.submit(&batch("scene", &[shot("good"), failing])).await;
    let id = text(&submitted["batch_id"]);
    let watched = device.run(&["watch", "--batch", &id, "--terminal-only", "--jsonl"]).await;
    let waited = device.run(&["jobs", "wait", "--batch", &id, "--json"]).await;
    assert_eq!((watched.code, waited.code), (10, 10));
    assert_eq!(watched.lines().last(), Some(&waited.json()));
    let good = &submitted["jobs"][0]["id"];
    assert_eq!(waited.json()["summary"]["completed"], json!([good]));

    let cursor = text(&waited.json()["cursor"]);
    let retried = device.json(&["batches", "retry-failed", &id]).await;
    assert_eq!((retried.as_array().unwrap().len(), &retried[0]["attempt"]), (1, &json!(2)));
    let args = ["watch", "--batch", &id, "--after", &cursor, "--terminal-only", "--jsonl"];
    let events = device.run(&args).await.ok().lines();
    assert_eq!(outcomes(&events), [(text(&retried[0]["id"]), "job.completed".into())]);
    assert_eq!(events[1]["summary"]["completed"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn a_late_subscriber_gets_every_outcome_immediately() {
    let device = Device::renderer().await;
    let submitted = device.submit(&batch("scene", &[shot("a"), shot("b")])).await;
    let id = text(&submitted["batch_id"]);
    let live = device.run(&["watch", "--batch", &id, "--terminal-only", "--jsonl"]).await.ok();
    // Also after the service was restarted.
    device.run(&["service", "stop"]).await.ok();
    device.until_running(false).await;
    let late = device.run(&["watch", "--batch", &id, "--terminal-only", "--jsonl"]).await.ok();
    assert_eq!(late.lines(), live.lines());
    let job = text(&submitted["jobs"][1]["id"]);
    let single = device.run(&["watch", &job, "--jsonl"]).await.ok();
    assert_eq!(single.lines(), late.lines()[1..2]);
}

#[tokio::test]
async fn a_watch_survives_a_dropped_stream_without_a_gap_or_a_repeat() {
    let device = Device::renderer().await;
    let mut relay = Relay::to(&device).await;
    device.write("batch.json", &batch("scene", &[slow("a", 1), slow("b", 1)]));
    let submit = ["submit", "batch.json", "--worker", "local", "--output", "./renders", "--json"];
    let submitted = relay.run(&device, &submit).await.ok().json();
    let id = text(&submitted["batch_id"]);
    let start = text(&submitted["cursor"]);
    let args = ["watch", "--batch", &id, "--after", &start, "--jsonl"];
    let mut watch = Running::new(relay.through(device.command(&args)));
    let mut seen = vec![watch.event().await];
    relay.cut().await;
    // Events happen while nobody listens.
    let first = text(&submitted["jobs"][0]["id"]);
    device.json(&["jobs", "wait", &first]).await;
    relay.restore();
    let out = watch.finish().await.ok();
    assert!(out.stderr.contains("Reconnected"), "{}", out.stderr);
    seen.extend(out.lines());

    let undisturbed = device.run(&args).await.ok().lines();
    assert_eq!(seen, undisturbed);
    // One submission, and after that nothing but the stream and its resumption.
    assert_eq!(relay.methods(), ["submit_batch", "watch", "watch"]);
    // Further events may have arrived right before the cut.
    let resumed = &relay.requests()[2]["params"]["after"];
    assert!(seen.iter().any(|e| e["cursor"] == *resumed), "{resumed} is not one of {seen:?}");
}

#[tokio::test]
async fn a_new_process_resumes_after_the_last_handled_event() {
    let device = Device::renderer().await;
    let submitted = device.submit(&batch("scene", &[shot("a"), shot("b"), slow("c", 1)])).await;
    let id = text(&submitted["batch_id"]);
    let mut first = device.spawn(&["watch", "--batch", &id, "--terminal-only", "--jsonl"]);
    let handled = first.event().await;
    first.kill().await;
    let cursor = text(&handled["cursor"]);
    let args = ["watch", "--batch", &id, "--after", &cursor, "--terminal-only", "--jsonl"];
    let rest = device.run(&args).await.ok().lines();
    let all = device.run(&["watch", "--batch", &id, "--terminal-only", "--jsonl"]).await.ok().lines();
    assert_eq!(handled, all[0]);
    assert_eq!(rest, all[1..]);
    assert_eq!(all.len(), 4);

    // Nothing is left after the last event, and the exit code still tells the result.
    let cursor = text(&all[3]["cursor"]);
    let args = ["watch", "--batch", &id, "--after", &cursor, "--terminal-only", "--jsonl"];
    assert_eq!(device.run(&args).await.ok().stdout, "");
}

#[tokio::test]
async fn an_expired_cursor_is_an_error_and_a_fresh_watch_works() {
    let device = Device::renderer().await;
    let job = device.submit_shot(&shot("old")).await;
    let event = device.json(&["jobs", "wait", &job]).await;
    device.run(&["service", "stop"]).await.ok();
    device.until_running(false).await;
    // What the service does by itself after 30 days.
    let store = frameport_store::Store::open(&device.data()).unwrap();
    let tomorrow = Timestamp::now().unix_millis().unwrap() + 24 * 60 * 60 * 1000;
    store.db.prune_events(&Timestamp::from_unix_millis(tomorrow)).unwrap();
    drop(store);

    let out = device.run(&["watch", &job, "--after", "evt_1", "--jsonl"]).await;
    assert_eq!((out.code, out.stdout.as_str()), (11, ""));
    let error: Value = serde_json::from_str(out.stderr.trim()).unwrap();
    assert_eq!(error["error"]["code"], "CURSOR_EXPIRED");
    let fresh = device.run(&["watch", &job, "--jsonl"]).await.ok().lines();
    assert_eq!((fresh.len(), &fresh[0]["artifacts"]), (1, &event["artifacts"]));
}

#[tokio::test]
async fn a_watcher_that_leaves_does_not_stop_the_render() {
    let device = Device::renderer().await;
    let job = device.submit_shot(&slow("take", 2)).await;
    let mut closed = device.spawn(&["watch", &job, "--progress", "--jsonl"]);
    let mut killed = device.spawn(&["watch", &job, "--progress", "--jsonl"]);
    closed.line().await;
    killed.line().await;
    closed.close_stdout();
    killed.kill().await;
    #[cfg(unix)]
    {
        let mut interrupted = device.spawn(&["watch", &job, "--progress", "--jsonl"]);
        interrupted.line().await;
        let id = rustix::process::Pid::from_raw(interrupted.id()).unwrap();
        rustix::process::kill_process(id, rustix::process::Signal::INT).unwrap();
        assert_ne!(interrupted.finish().await.code, 0);
    }
    let timed_out = device.run(&["watch", &job, "--timeout", "1", "--jsonl"]).await;
    assert_eq!(timed_out.code, 6);
    assert_eq!(closed.finish().await.code, 11);

    let done = device.json(&["jobs", "wait", &job]).await;
    assert_eq!((&done["type"], &done["attempt"]), (&json!("job.completed"), &json!(1)));
}

#[tokio::test]
async fn progress_is_opt_in() {
    let device = Device::renderer().await;
    let submitted = device.submit(&slow("take", 2)).await;
    let (job, start) = (text(&submitted["jobs"][0]["id"]), text(&submitted["cursor"]));
    let args = ["watch", &job, "--after", &start, "--jsonl"];
    let progress = [&args[..], &["--progress"]].concat();
    let (quiet, verbose) = tokio::join!(device.run(&args), device.run(&progress));
    let (quiet, verbose) = (quiet.ok().lines(), verbose.ok().lines());
    let (reports, states): (Vec<_>, Vec<_>) = verbose.into_iter().partition(|e| e["type"] == "job.progress");
    assert_eq!(states, quiet);
    assert!(reports.iter().any(|e| e["progress"]["frames_total"] == 20), "{reports:?}");
    // Rate limited: two seconds of rendering at two reports per second.
    assert!(reports.len() < 12, "{}", reports.len());
}
