//! What the commands really print matches the published schemas.

use crate::harness::*;
use serde_json::Value;
use std::path::Path;

#[track_caller]
fn assert_matches(schema: &str, value: &Value) {
    let file =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../schemas").join(format!("{schema}.schema.json"));
    let validator = jsonschema::validator_for(&read_json(&file)).unwrap();
    let errors: Vec<_> =
        validator.iter_errors(value).map(|e| format!("{} at {}", e, e.instance_path())).collect();
    assert!(errors.is_empty(), "{schema}: {errors:#?}\n{value:#}");
}

#[tokio::test]
async fn real_output_matches_the_schemas_and_names_no_local_path() {
    let device = Device::renderer().await;
    let shots = [shot("good"), simulated("bad", serde_json::json!({"fail_at_stage": "render"}))];
    let submitted = device.submit(&batch("scene", &shots)).await;
    assert_matches("results/submit_batch", &submitted);
    let id = text(&submitted["batch_id"]);
    let watch = device.run(&["watch", "--batch", &id, "--progress", "--jsonl"]).await;
    let mut printed = watch.stdout.clone();
    for event in watch.lines() {
        assert_matches("event", &event);
    }
    let job = text(&submitted["jobs"][0]["id"]);
    for (schema, args) in [
        ("results/status", &["status"][..]),
        ("results/workers.list", &["workers", "list"]),
        ("capabilities", &["capabilities"]),
        ("results/profiles.list", &["profiles", "list"]),
        ("results/profiles.diff", &["profiles", "diff", "cinematic", "--worker", "local"]),
        ("job", &["jobs", "get", &job]),
        ("results/jobs.list", &["jobs", "list"]),
        ("results/jobs.logs", &["jobs", "logs", &job]),
        ("results/devices.list", &["devices", "list"]),
        ("results/approvals.list", &["approvals", "list"]),
        ("results/cache.info", &["cache", "info"]),
        ("results/settings.get", &["settings", "get"]),
        ("results/support.preview", &["support", "preview"]),
    ] {
        let value = device.json(args).await;
        assert_matches(schema, &value);
        printed.push_str(&value.to_string());
    }
    let report = read_json(&device.path("renders/good.json"));
    assert_matches("report", &report);
    printed.push_str(&report.to_string());
    printed.push_str(&std::fs::read_to_string(device.path("renders/good.log")).unwrap());

    let missing = device.run(&["jobs", "get", "job_none", "--json"]).await;
    assert_matches("error", &missing.json()["error"]);

    let dir = device.project();
    let dir = dir.parent().unwrap().file_name().unwrap().to_str().unwrap();
    assert!(!printed.contains(dir), "a local path was printed: {printed}");
}
