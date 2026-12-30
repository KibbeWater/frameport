//! Runs the real binary against a scripted service.

mod support;

use frameport_core::{
    Cursor, Digest, Error, ErrorCode, Stage,
    api::{Request, Settings, Submitted, WatchRequest},
    job::JobState,
    profile::{AssetRef, ContentSource, PackContent, ShaderSelection},
};
use frameport_ipc::testing::job;
use frameport_profiles::{Starter, starter};
use serde_json::{Value, json};
use support::*;

/// Fails if the client asked for state instead of listening for events.
fn assert_only_watched(service: &Service, watches: usize) {
    let requests = service.fake.requests();
    assert!(requests.iter().all(|r| matches!(r, Request::Watch(_))), "{requests:?}");
    assert_eq!(requests.len(), watches);
}

fn watch_requests(service: &Service) -> Vec<WatchRequest> {
    let requests = service.fake.requests().into_iter();
    requests.filter_map(|r| if let Request::Watch(w) = r { Some(w) } else { None }).collect()
}

#[tokio::test]
async fn a_live_watch_prints_exactly_the_events() {
    let service = Service::start().await;
    service.fake.put_job(job("job_a", JobState::Queued));
    let mut watch = service.spawn(&["watch", "job_a", "--jsonl"]);
    service.watches(1).await;
    let rendering = service.fake.push(state("job_a", None, JobState::Rendering));
    // Each line arrives while the watch is still running.
    assert_eq!(watch.line().await, serde_json::to_string(&rendering).unwrap());
    let done = service.fake.push(completed("job_a", None));
    assert_eq!(watch.line().await, serde_json::to_string(&done).unwrap());
    let out = watch.finish().await;
    assert_eq!((out.code, out.stdout.as_str(), out.stderr.as_str()), (0, "", ""));
    assert_only_watched(&service, 1);
}

#[tokio::test]
async fn a_late_subscriber_gets_the_outcome_at_once() {
    let service = Service::start().await;
    for (id, end, code) in [
        ("job_a", completed("job_a", None), 0),
        ("job_b", failed("job_b", None), 9),
        ("job_c", cancelled("job_c", None), 7),
    ] {
        service.fake.put_job(job(id, JobState::Rendering));
        let event = service.fake.push(end);
        let expected = serde_json::to_value(&event).unwrap();
        let out = service.run(&["watch", id, "--jsonl"]).await;
        assert_eq!((out.code, out.json()), (code, expected.clone()));
        let out = service.run(&["jobs", "wait", id, "--timeout", "600", "--json"]).await;
        assert_eq!((out.code, out.json()), (code, expected));
        // The event was already handled, but the outcome still counts.
        let after = event.cursor.to_string();
        let out = service.run(&["watch", id, "--after", &after, "--jsonl"]).await;
        assert_eq!((out.code, out.stdout.as_str()), (code, ""));
    }
    assert_only_watched(&service, 9);
}

#[tokio::test]
async fn a_dropped_stream_resumes_without_gaps_or_repeats() {
    let service = Service::start().await;
    service.fake.put_job(job("job_a", JobState::Queued));
    let mut watch = service.spawn(&["watch", "job_a", "--jsonl"]);
    service.watches(1).await;
    let mut expected = vec![service.fake.push(state("job_a", None, JobState::Preparing))];
    let mut seen = vec![watch.line().await];
    service.fake.break_watches();
    expected.push(service.fake.push(state("job_a", None, JobState::Rendering)));
    seen.push(watch.line().await);

    // The whole service goes away and comes back.
    let service = service.restart().await;
    expected.push(service.fake.push(completed("job_a", None)));
    let out = watch.finish().await;
    seen.extend(out.stdout.lines().map(str::to_owned));
    let expected: Vec<String> = expected.iter().map(|e| serde_json::to_string(e).unwrap()).collect();
    assert_eq!((out.code, seen), (0, expected));
    assert!(out.stderr.contains("Reconnecting"), "{}", out.stderr);
    let after: Vec<Option<Cursor>> = watch_requests(&service).iter().map(|w| w.after).collect();
    assert_eq!(after, [None, Some(Cursor(1)), Some(Cursor(2))]);
    assert_only_watched(&service, 3);
}

#[tokio::test]
async fn an_expired_cursor_is_reported_and_not_skipped() {
    let service = Service::start().await;
    service.fake.put_job(job("job_a", JobState::Rendering));
    service.fake.expire_before(Cursor(5));
    let out = service.run(&["watch", "job_a", "--after", "evt_1", "--jsonl"]).await;
    assert_eq!((out.code, out.stdout.as_str()), (11, ""));
    let error: Value = serde_json::from_str(&out.stderr).unwrap();
    assert_eq!(error["error"]["code"], "CURSOR_EXPIRED");
    assert_only_watched(&service, 1);
}

#[tokio::test]
async fn a_batch_delivers_each_shot_and_then_its_summary() {
    let service = Service::start().await;
    for id in ["job_a", "job_b"] {
        let mut job = job(id, JobState::Queued);
        job.batch_id = Some("batch_a".into());
        service.fake.put_job(job);
    }
    let batch = Some("batch_a");
    let first = service.fake.push(completed("job_a", batch));
    let args = ["watch", "--batch", "batch_a", "--terminal-only", "--jsonl"];
    let mut watch = service.spawn(&args);
    // Finished before the watch started.
    assert_eq!(watch.line().await, serde_json::to_string(&first).unwrap());
    service.fake.push(state("job_b", batch, JobState::Rendering));
    let second = service.fake.push(failed("job_b", batch));
    assert_eq!(watch.line().await, serde_json::to_string(&second).unwrap());
    let summary = service.fake.push(summary("batch_a", &["job_a"], &["job_b"]));
    let out = watch.finish().await;
    assert_eq!((out.code, out.json()), (10, serde_json::to_value(&summary).unwrap()));

    let wait = service.run(&["jobs", "wait", "--batch", "batch_a", "--json"]).await;
    assert_eq!((wait.code, wait.json()["type"].as_str()), (10, Some("batch.finished")));

    let after = first.cursor.to_string();
    let resumed = service.run(&[&args[..], &["--after", &after]].concat()).await;
    assert_eq!((resumed.code, resumed.stdout.lines().count()), (10, 2));
    assert_only_watched(&service, 3);
}

#[tokio::test]
async fn a_timeout_only_detaches() {
    let service = Service::start().await;
    service.fake.put_job(job("job_a", JobState::Queued));
    let seen = service.fake.push(state("job_a", None, JobState::Rendering));
    let after = Cursor(seen.cursor.0 - 1).to_string();
    let args = ["watch", "job_a", "--after", &after, "--timeout", "1", "--jsonl"];
    let (watch, wait) =
        tokio::join!(service.run(&args), service.run(&["jobs", "wait", "job_a", "--timeout", "1", "--json"]));
    let error: Value = serde_json::from_str(&watch.stderr).unwrap();
    assert_eq!((watch.code, &error["error"]["details"]["cursor"]), (6, &json!(seen.cursor)));
    assert_eq!((wait.code, wait.json()["error"]["code"].as_str()), (6, Some("TIMEOUT")));
    assert_only_watched(&service, 2);
}

#[tokio::test]
async fn a_closed_pipe_only_detaches() {
    let service = Service::start().await;
    service.fake.put_job(job("job_a", JobState::Queued));
    let mut watch = service.spawn(&["watch", "job_a", "--jsonl"]);
    service.watches(1).await;
    watch.close_stdout();
    // On macOS, a program that another test starts at this moment can inherit
    // the pipe and keep it open for a while. So one event may not be enough.
    let events = async {
        loop {
            service.fake.push(state("job_a", None, JobState::Rendering));
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    };
    let out = tokio::select! {
        out = watch.finish() => out,
        () = events => unreachable!(),
    };
    assert_eq!((out.code, out.stderr.as_str()), (11, ""));
    assert_only_watched(&service, 1);
}

#[cfg(unix)]
#[tokio::test]
async fn an_interrupt_only_detaches() {
    let service = Service::start().await;
    service.fake.put_job(job("job_a", JobState::Rendering));
    let watch = service.spawn(&["watch", "job_a", "--jsonl"]);
    service.watches(1).await;
    let pid = watch.id().to_string();
    assert!(std::process::Command::new("kill").args(["-INT", &pid]).status().unwrap().success());
    assert_ne!(watch.finish().await.code, 0);
    // Nothing was cancelled, and a new watch gets the result.
    service.fake.push(completed("job_a", None));
    assert_eq!(service.run(&["watch", "job_a", "--jsonl"]).await.code, 0);
    assert_only_watched(&service, 2);
}

#[tokio::test]
async fn progress_is_opt_in() {
    let service = Service::start().await;
    service.fake.put_job(job("job_a", JobState::Rendering));
    let quiet = service.spawn(&["watch", "job_a", "--jsonl"]);
    let mut verbose = service.spawn(&["watch", "job_a", "--progress", "--jsonl"]);
    service.watches(2).await;
    service.fake.push(progress("job_a", 12));
    let line: Value = serde_json::from_str(&verbose.line().await).unwrap();
    assert_eq!((&line["type"], &line["progress"]["frames_done"]), (&json!("job.progress"), &json!(12)));
    service.fake.push(completed("job_a", None));
    assert_eq!(quiet.finish().await.stdout.lines().count(), 1);
    assert_eq!(verbose.finish().await.code, 0);
}

#[tokio::test]
async fn submit_detects_shots_and_batches() {
    let service = Service::start().await;
    let submitted = Submitted {
        batch_id: None,
        jobs: vec![job("job_a", JobState::Queued)],
        existing: false,
        warnings: Vec::new(),
        cursor: Cursor(1),
    };
    service.fake.respond("submit", Ok(&submitted));
    service.fake.respond("submit_batch", Ok(&submitted));
    let project = service.home.path().join("project");
    write_shot(&project, "shot.json", "a");
    let shots = json!([shot("a"), shot("b")]);
    let batch = json!({"schema_version": 1, "external_id": "all", "shots": shots});
    std::fs::write(project.join("batch.json"), batch.to_string()).unwrap();

    let common = ["--worker", "desktop", "--output", "./renders", "--json"];
    let run = async |file| {
        let mut command = service.command(&[&["submit", file][..], &common].concat());
        command.current_dir(&project);
        finish(command).await
    };
    let out = run("shot.json").await;
    assert_eq!((out.code, out.json()), (0, serde_json::to_value(&submitted).unwrap()));
    assert_eq!(run("batch.json").await.code, 0);

    let project = project.canonicalize().unwrap();
    let same = |path: &str| std::path::Path::new(path).parent().unwrap().canonicalize().unwrap() == project;
    match &service.fake.requests()[..] {
        [Request::Submit(one), Request::SubmitBatch(all)] => {
            assert_eq!((one.manifest.external_id.as_str(), one.worker.as_deref()), ("a", Some("desktop")));
            assert_eq!(std::path::Path::new(&one.base_dir).canonicalize().unwrap(), project);
            let output = one.output_dir.as_deref().unwrap();
            assert!(std::path::Path::new(output).is_absolute() && same(output), "{output}");
            assert_eq!(one.output_label.as_deref(), Some("./renders"));
            assert_eq!((all.manifest.shots.len(), all.output_label.as_deref()), (2, Some("./renders")));
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn errors_are_structured_and_choose_the_exit_code() {
    let service = Service::start().await;
    let dir = service.home.path().join("project");
    write_shot(&dir, "shot.json", "a");
    let file = dir.join("shot.json").to_str().unwrap().to_owned();
    for (code, exit) in [
        (ErrorCode::ExternalIdConflict, 13),
        (ErrorCode::AuthorizationRequired, 4),
        (ErrorCode::WorkerUnavailable, 5),
        (ErrorCode::ProfileMismatch, 8),
    ] {
        let error = Error::new(code, Stage::Preflight, "Scripted.").versions("2", "1");
        service.fake.respond_once("submit", Err::<(), _>(error.clone()));
        let out = service.run(&["submit", &file, "--output", "renders", "--json"]).await;
        assert_eq!((out.code, out.json()), (exit, json!({ "error": error })));
        assert!(out.stderr.contains("Scripted."));
    }
    let out = service.run(&["jobs", "get", "job_x"]).await;
    assert_eq!((out.code, out.stdout.as_str()), (14, ""));
    assert!(out.stderr.contains("NOT_FOUND"));
}

#[tokio::test]
async fn usage_errors_are_structured_too() {
    let home = Home::new();
    for args in [
        &["jobs", "get", "--json"][..],
        &["watch", "job_a", "--json"],
        &["nonsense", "--json"],
        &["watch", "job_a", "--batch", "batch_a", "--json"],
        &["--json"],
    ] {
        let out = home.run(args).await;
        assert_eq!((out.code, out.json()["error"]["code"].as_str()), (2, Some("INVALID_INPUT")), "{args:?}");
    }
    let out = home.run(&["watch", "job_a", "--after", "7", "--jsonl"]).await;
    let error: Value = serde_json::from_str(&out.stderr).unwrap();
    assert_eq!(
        (out.code, out.stdout.as_str(), error["error"]["code"].as_str()),
        (2, "", Some("INVALID_INPUT"))
    );
    assert!(!home.data().exists());
}

#[tokio::test]
async fn validation_works_without_the_service() {
    let home = Home::new();
    let dir = home.path().join("project");
    write_shot(&dir, "shot.json", "a");
    let file = dir.join("shot.json");
    let file = file.to_str().unwrap();
    let out = home.run(&["validate", file, "--json"]).await;
    let report = out.json();
    assert_eq!((out.code, &report["valid"], &report["expected_frames"]), (0, &json!(true), &json!(15)));
    assert!(!report["unverified"].as_array().unwrap().is_empty());

    std::fs::remove_file(dir.join("replay.zip")).unwrap();
    // A worker cannot help with an input that is missing here.
    let args = ["validate", file, "--worker", "desktop", "--json"];
    let out = home.run(&args).await;
    assert_eq!((out.code, out.json()["errors"][0]["code"].as_str()), (3, Some("INPUT_MISSING")));

    std::fs::write(dir.join("shot.json"), r#"{"schema_version": 9}"#).unwrap();
    let out = home.run(&args).await;
    assert_eq!((out.code, out.json()["errors"][0]["code"].as_str()), (3, Some("UNSUPPORTED_VERSION")));
    assert!(!home.data().exists(), "nothing may start the service");
}

#[tokio::test]
async fn validation_with_a_worker_asks_the_service() {
    let service = Service::start().await;
    let dir = service.home.path().join("project");
    write_shot(&dir, "shot.json", "a");
    let file = dir.join("shot.json");
    let file = file.to_str().unwrap();
    let error = Error::new(ErrorCode::ProfileMismatch, Stage::Preflight, "Update the worker.");
    let report = json!({"valid": false, "errors": [error], "warnings": [], "unverified": []});
    service.fake.respond("validate", Ok(&report));
    let args = ["validate", file, "--worker", "desktop", "--json"];
    let out = service.run(&args).await;
    assert_eq!((out.code, out.json()), (8, report));
}

#[tokio::test]
async fn service_status_and_stop_never_start_it() {
    let home = Home::new();
    for command in ["status", "stop"] {
        let out = home.run(&["service", command, "--json"]).await;
        assert_eq!((out.code, &out.json()["running"]), (0, &json!(false)));
    }
    assert!(!home.data().exists());

    let service = Service::start().await;
    service.fake.respond("service.stop", Ok(json!({})));
    let out = service.run(&["service", "stop", "--now", "--json"]).await;
    assert_eq!((out.code, &out.json()["stopping"]), (0, &json!(true)));
    let requests = serde_json::to_value(service.fake.requests()).unwrap();
    assert_eq!(requests[1], json!({"method": "service.stop", "params": {"mode": "now"}}));
}

#[tokio::test]
async fn read_then_write_commands_send_the_whole_document() {
    let service = Service::start().await;
    let settings = Settings::default();
    service.fake.respond("settings.get", Ok(&settings));
    service.fake.respond("settings.set", Ok(&settings));
    assert_eq!(service.run(&["settings", "set", "roles.worker", "true", "--json"]).await.code, 0);
    let out = service.run(&["settings", "get", "max_retries", "--json"]).await;
    assert_eq!(out.stdout, "2\n");

    let device = json!({
        "id": "peer_a", "name": "desktop", "paired_at": "2026-01-01T00:00:00.000Z", "last_seen": null,
        "addresses": [], "permissions": {"submit_renders": "allow", "install_mods": "ask"},
        "revoked": false, "connected": true, "roles": {"controller": false, "worker": true}
    });
    service.fake.respond("devices.list", Ok([&device]));
    service.fake.respond("devices.set_permissions", Ok(&device));
    let args = ["devices", "permissions", "desktop", "--deny", "install_mods", "--json"];
    assert_eq!(service.run(&args).await.code, 0);

    let missing = Error::not_found("Profile 'fast'");
    service.fake.respond("profiles.get", Err::<(), _>(missing));
    service.fake.respond("profiles.save", Err::<(), _>(Error::invalid("Scripted.")));
    let args = ["profiles", "create", "fast", "--preset", "preview", "--json"];
    assert_eq!(service.run(&args).await.code, 3);

    let requests = serde_json::to_value(service.fake.requests()).unwrap();
    let sent = |method: &str| {
        let found = requests.as_array().unwrap().iter().find(|r| r["method"] == method);
        found.unwrap()["params"].clone()
    };
    let mut expected = serde_json::to_value(&settings).unwrap();
    expected["roles"]["worker"] = json!(true);
    assert_eq!(sent("settings.set"), expected);
    let permissions = json!({"submit_renders": "allow", "install_mods": "deny"});
    assert_eq!(sent("devices.set_permissions"), json!({"peer_id": "peer_a", "permissions": permissions}));
    let spec = &sent("profiles.save")["spec"];
    assert_eq!((&spec["name"], &spec["export"]["width"]), (&json!("fast"), &json!(540)));
}

#[tokio::test]
async fn a_sync_that_needs_approval_does_not_look_successful() {
    let service = Service::start().await;
    let digest = format!("b3:{}", "0".repeat(64));
    let need = json!({"permission": "install_mods", "digest": digest, "label": "Example", "version": "1", "source": {"kind": "local", "label": "x"}});
    let report = json!({
        "ready": false, "missing": [], "transfer_bytes": 0, "approvals": [need], "problems": [],
        "substitutions": [], "free_bytes": 1, "required_bytes": 0, "restart": "none"
    });
    service.fake.respond("profiles.sync", Ok(&report));
    service.fake.respond("profiles.diff", Ok(&report));
    let run =
        async |verb| service.run(&["profiles", verb, "cinematic", "--worker", "desktop", "--json"]).await;
    let (sync, diff) = (run("sync").await, run("diff").await);
    assert_eq!((sync.code, sync.json()), (4, report));
    assert_eq!(diff.code, 0);
}

#[tokio::test]
async fn shader_settings_replace_the_preset_and_options() {
    let service = Service::start().await;
    let mut spec = starter(Starter::Preview);
    let digest = Digest::of(b"x");
    let source = ContentSource::Local { label: "x".into() };
    let asset = AssetRef { digest, size: 1, filename: "Pack.zip".into(), source };
    spec.shader = Some(ShaderSelection {
        enabled: true,
        content: PackContent::Zip { asset },
        preset: Some("HIGH".into()),
        options: [("OLD".into(), "1".into())].into(),
    });
    let revision = json!({
        "profile_id": "prof_a", "number": 1, "digest": spec.digest(),
        "created_at": "2026-01-01T00:00:00.000Z", "spec": spec
    });
    let report = json!({
        "pack": "Pack.zip", "patched_by": null, "options": [], "presets": ["HIGH"], "warnings": [],
        "settings": {"values": {"BLOOM": "2"}, "unknown": ["GONE"]}
    });
    service.fake.respond("profiles.get", Ok(&revision));
    service.fake.respond("profiles.shader", Ok(&report));
    service.fake.respond("profiles.save", Ok(&revision));
    let out =
        service.run(&["profiles", "shader", "preview", "--settings", "Pack.txt", "--save", "--json"]).await;
    assert_eq!((out.code, out.json()), (0, report));

    let requests = service.fake.requests();
    let saved = requests.iter().find_map(|r| match r {
        Request::ProfilesSave { spec } => spec.shader.clone(),
        _ => None,
    });
    let saved = saved.unwrap();
    assert_eq!((saved.preset, saved.options), (None, [("BLOOM".to_owned(), "2".to_owned())].into()));
    let absolute = |r: &Request| matches!(r, Request::ProfilesShader { settings: Some(path), .. } if std::path::Path::new(path).is_absolute());
    assert!(requests.iter().any(absolute));
    // Nothing is saved without a file to take the values from.
    assert_eq!(service.run(&["profiles", "shader", "preview", "--save"]).await.code, 2);
}

#[tokio::test]
async fn skills_can_be_installed_edited_updated_and_removed() {
    let home = Home::new();
    let project = home.path().join("project");
    let skill = project.join(".agents/skills/frameport/SKILL.md");
    std::fs::create_dir_all(project.join(".agents/skills")).unwrap();
    std::fs::write(project.join(".agents/skills/other.md"), "other").unwrap();
    let run = async |args: &[&str]| {
        let mut command = home.command(&[&["skills"], args, &["--json"]].concat());
        command.current_dir(&project).env("HOME", home.path()).env("USERPROFILE", home.path());
        finish(command).await
    };
    assert_eq!(run(&["update"]).await.code, 14);
    let out = run(&["install", "--target", "both", "--scope", "project", "--dry-run"]).await;
    assert_eq!((out.code, &out.json()["dry_run"], skill.exists()), (0, &json!(true), false));

    let out = run(&["install", "--target", "both", "--scope", "project"]).await;
    assert_eq!(out.code, 0);
    assert_eq!(out.json()["installations"][1]["path"], ".claude/skills/frameport");
    let original = std::fs::read_to_string(&skill).unwrap();
    assert!(original.starts_with("---\nname: frameport\n"));
    assert_eq!(std::fs::read_to_string(project.join(".claude/skills/frameport/SKILL.md")).unwrap(), original);

    std::fs::write(&skill, "edited").unwrap();
    let states = |out: &Output| {
        let installations = out.json()["installations"].clone();
        [installations[0]["state"].clone(), installations[1]["state"].clone()]
    };
    assert_eq!(states(&run(&["status"]).await), ["edited", "current"]);
    assert_eq!(run(&["update"]).await.code, 0);
    assert_eq!(std::fs::read_to_string(&skill).unwrap(), "edited");

    assert_eq!(states(&run(&["uninstall"]).await), ["not_installed", "not_installed"]);
    assert_eq!(std::fs::read_to_string(&skill).unwrap(), "edited");
    assert!(!project.join(".claude/skills/frameport").exists());
    assert!(project.join(".agents/skills/other.md").exists());

    // Now the file is the user's, so the skill cannot be installed over it.
    assert_eq!(run(&["install", "--target", "codex"]).await.code, 13);
    assert_eq!(std::fs::read_to_string(&skill).unwrap(), "edited");
    assert_eq!(run(&["install", "--target", "codex", "--force"]).await.code, 0);
    assert_eq!(std::fs::read_to_string(&skill).unwrap(), original);

    assert_eq!(run(&["install", "--target", "claude", "--scope", "user"]).await.code, 0);
    assert!(home.path().join(".claude/skills/frameport/SKILL.md").exists());
    assert!(!home.data().exists());
}

#[tokio::test]
async fn the_description_needs_no_service() {
    let home = Home::new();
    let all = home.run(&["describe", "--json"]).await.json();
    let one = home.run(&["describe", "submit", "--json"]).await.json();
    assert_eq!(one["commands"].as_array().unwrap().len(), 1);
    assert_eq!(one["commands"][0]["input_schemas"], json!(["shot", "batch"]));
    assert_eq!(one["schemas"]["shot"], home.run(&["schema", "shot", "--json"]).await.json());
    assert!(all["commands"].as_array().unwrap().contains(&one["commands"][0]));
    let reference = home.run(&["describe", "--markdown"]).await.stdout;
    assert!(reference.contains("## `frameport jobs wait`"));
    assert!(!home.data().exists());
}

#[tokio::test]
async fn waiting_for_a_worker_ends_when_it_is_connected() {
    let service = Service::start().await;
    let entry = |id: &str, name: &str, connected: bool| json!({"target": {"peer": id}, "name": name, "connected": connected, "info": null});
    let workers = |connected| json!([entry("p1", "studio", true), entry("p2", "desktop", connected)]);
    service.fake.respond_once("workers.list", Ok(workers(false)));
    service.fake.respond_once("workers.list", Ok(workers(true)));
    service.fake.respond("workers.list", Ok(workers(false)));
    service.fake.respond("devices.connect", Ok(json!({})));
    let out = service.run(&["workers", "wait", "Desktop", "--json"]).await;
    assert_eq!((out.code, out.json()), (0, json!([entry("p2", "desktop", true)])));
    // The worker is asked to connect while it is not.
    let requests = serde_json::to_value(service.fake.requests()).unwrap();
    let methods: Vec<_> = requests.as_array().unwrap().iter().map(|r| r["method"].clone()).collect();
    assert_eq!(methods, [json!("workers.list"), json!("devices.connect"), json!("workers.list")]);
    assert_eq!(requests[1]["params"]["peer_id"], json!("p2"));

    let out = service.run(&["workers", "wait", "p1", "--json"]).await;
    assert_eq!((out.code, &out.json()[0]["name"]), (0, &json!("studio")));
    let out = service.run(&["workers", "wait", "desktop", "--timeout", "1", "--json"]).await;
    assert_eq!((out.code, &out.json()["error"]["code"]), (6, &json!("TIMEOUT")));
    let out = service.run(&["workers", "wait", "laptop", "--json"]).await;
    assert_eq!((out.code, &out.json()["error"]["code"]), (14, &json!("NOT_FOUND")));
}

#[tokio::test]
async fn packs_are_resolved_by_kind() {
    let service = Service::start().await;
    let source = json!({"kind": "modrinth", "project_id": "GLOW", "version_id": "glow1"});
    let digest = format!("b3:{}", "0".repeat(64));
    let asset = json!({"digest": digest, "size": 7, "filename": "glow.zip", "source": source});
    let content = json!({"kind": "zip", "asset": asset});
    let pack = json!({"kind": "pack", "content": content, "options": [], "presets": [], "warnings": []});
    service.fake.respond("catalog.resolve_pack", Ok(pack.clone()));
    service.fake.respond("catalog.resolve", Ok(json!([])));
    let resolve = ["catalog", "resolve", "GLOW", "--minecraft", "26.3", "--json"];
    let out = service.run(&[&resolve[..], &["--kind", "shader"]].concat()).await;
    assert_eq!((out.code, out.json()), (0, pack));
    let out = service.run(&resolve).await;
    assert_eq!((out.code, out.json()), (0, json!([])));
}

#[tokio::test]
async fn an_mcp_wait_that_timed_out_continues_without_repeats() {
    let service = Service::start().await;
    for id in ["job_a", "job_b"] {
        let mut member = job(id, JobState::Rendering);
        member.batch_id = Some("batch_1".into());
        service.fake.put_job(member);
    }
    let first = service.fake.push(completed("job_a", Some("batch_1")));
    let mut mcp = Mcp::start(&service).await;
    let wait = json!({"batch_id": "batch_1", "timeout_seconds": 1});
    let result = mcp.call("wait_for_job", wait.clone()).await["structuredContent"].clone();
    assert_eq!((&result["finished"], &result["events"][0]["job_id"]), (&json!(false), &json!("job_a")));
    assert_eq!(result["cursor"], first.cursor.to_string());

    let mut again = wait;
    again["after"] = result["cursor"].clone();
    let result = mcp.call("wait_for_job", again).await["structuredContent"].clone();
    assert_eq!((&result["events"], &result["cursor"]), (&json!([]), &json!(first.cursor.to_string())));
    assert_eq!(mcp.close().await.code, 0);
}

#[tokio::test]
async fn mcp_tools_share_the_same_service() {
    let service = Service::start().await;
    service.fake.put_job(job("job_a", JobState::Queued));
    let mut mcp = Mcp::start(&service).await;
    let tools = mcp.request("tools/list", json!({})).await["tools"].clone();
    let names: Vec<&str> = tools.as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
    for name in [
        "capabilities",
        "validate",
        "submit",
        "get_job",
        "list_jobs",
        "wait_for_job",
        "cancel_job",
        "retry_job",
        "job_logs",
    ] {
        assert!(names.contains(&name), "{names:?}");
    }
    assert!(tools.as_array().unwrap().iter().all(|t| t["outputSchema"]["type"] == "object"));

    let wait = json!({"job_id": "job_a", "timeout_seconds": 1});
    let result = mcp.call("wait_for_job", wait).await;
    assert_eq!(result["structuredContent"]["finished"], false);
    let event = service.fake.push(completed("job_a", None));
    let result = mcp.call("wait_for_job", json!({"job_id": "job_a"})).await;
    let expected = json!({"finished": true, "outcome": "completed", "events": [event], "cursor": null});
    let mut actual = result["structuredContent"].clone();
    actual["cursor"].take();
    assert_eq!(actual, expected);
    assert_only_watched(&service, 2);

    let result = mcp.call("get_job", json!({"job_id": "job_x"})).await;
    assert_eq!(
        (&result["isError"], &result["structuredContent"]["error"]["code"]),
        (&json!(true), &json!("NOT_FOUND"))
    );
    let result = mcp.call("list_jobs", json!({"external_id": "shot-job_a"})).await;
    assert_eq!(result["structuredContent"]["jobs"][0]["id"], "job_a");
    assert_eq!(mcp.close().await.code, 0);
}
