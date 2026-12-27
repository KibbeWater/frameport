//! Two devices on this machine. Only debug builds can keep the device key
//! outside the real keychain, so these tests do not run in release builds.
#![cfg(debug_assertions)]

use crate::harness::*;
use serde_json::{Value, json};
use std::path::Path;

struct Pair {
    laptop: Device,
    desktop: Device,
}

impl Pair {
    async fn new() -> Self {
        let laptop = Device::blank();
        let desktop = Device::blank();
        tokio::join!(
            async {
                laptop.set("discovery", "false").await;
                laptop.set("device_name", "laptop").await;
                laptop.save_profile().await;
            },
            async {
                desktop.set("discovery", "false").await;
                desktop.set("device_name", "desktop").await;
                desktop.set("simulated_renderer", "true").await;
                desktop.set("roles.controller", "false").await;
                desktop.set("roles.worker", "true").await;
            }
        );
        let session = desktop.json(&["devices", "pair", "--listen"]).await;
        let address = text(&session["addresses"][0]);
        assert!(address.starts_with("127.0.0.1:"), "tests stay on this machine: {address}");
        let code = text(&session["code"]);
        let device = laptop.json(&["devices", "pair", &address, "--code", &code]).await;
        assert_eq!(device["name"], "desktop");
        let pair = Self { laptop, desktop };
        pair.connects().await;
        pair
    }

    async fn connects(&self) {
        self.laptop.json(&["workers", "wait", "desktop", "--timeout", "30"]).await;
    }

    async fn worker(&self) -> Value {
        let workers = self.laptop.json(&["workers", "list"]).await;
        workers.as_array().unwrap().iter().find(|w| w["name"] == "desktop").unwrap().clone()
    }
}

#[tokio::test]
async fn the_documented_commands_render_on_the_paired_desktop() {
    let pair = Pair::new().await;
    let mut manifest = shot("sequence-01-shot-003-v2");
    manifest["settings"] =
        json!({"width": 1080, "height": 1920, "fps": 60, "start_tick": 40, "end_tick": 120, "audio": true});
    manifest["output"]["filename"] = json!("shot-003-v2.mp4");
    pair.laptop.write("shot.json", &manifest);

    let relay = Relay::to(&pair.laptop).await;
    let run = async |line: &str| {
        let args: Vec<&str> = line.split(' ').skip(1).collect();
        relay.run(&pair.laptop, &args).await.ok()
    };
    assert_eq!(run("frameport status --json").await.json()["state"], "ready");
    assert_eq!(run("frameport workers list --json").await.json()[1]["connected"], true);
    let capabilities = run("frameport capabilities --json").await.json();
    assert_eq!(capabilities["profiles"], json!(["cinematic"]));
    let diff = run("frameport profiles diff cinematic --worker desktop --json").await.json();
    assert_eq!(diff["problems"], json!([]));
    let synced = run("frameport profiles sync cinematic --worker desktop --json").await.json();
    assert_eq!(synced["ready"], true);
    let report = run("frameport validate shot.json --worker desktop --json").await.json();
    assert_eq!((&report["valid"], &report["expected_frames"]), (&json!(true), &json!(240)));
    assert!(report["transfer_bytes"].as_u64().unwrap() > 0);
    let submitted = run("frameport submit shot.json --worker desktop --output ./renders --json").await.json();
    let job = text(&submitted["jobs"][0]["id"]);
    assert_eq!(run(&format!("frameport jobs get {job} --json")).await.json()["id"], *job);
    let events = run(&format!("frameport watch {job} --jsonl")).await.lines();
    let done = events.last().unwrap();
    assert_eq!((&done["type"], &done["attempt"]), (&json!("job.completed"), &json!(1)));
    assert_eq!(Path::new(&text(&done["artifacts"]["video"])), Path::new("renders/shot-003-v2.mp4"));
    let logs = run(&format!("frameport jobs logs {job} --json")).await.json();
    assert!(text(&logs[0]["text"]).contains("Simulating 240 frames"));

    let expected = "status workers.list capabilities profiles.diff profiles.sync validate submit jobs.get \
                    watch jobs.logs";
    assert_eq!(relay.methods().join(" "), expected);

    // The desktop did the work, the laptop has the files.
    let get = pair.laptop.json(&["jobs", "get", &job]).await;
    assert!(get["worker"]["peer"].as_str().unwrap().starts_with("peer_"));
    assert_eq!(pair.laptop.delivered(), three("shot-003-v2"));
    assert!(pair.desktop.delivered().is_empty());
    let report = read_json(&pair.laptop.path("renders/shot-003-v2.json"));
    let video = std::fs::read(pair.laptop.path("renders/shot-003-v2.mp4")).unwrap();
    assert_eq!(report["media"]["info"]["digest"], frameport_core::Digest::of(&video).to_string());
    assert_eq!(report["media"]["info"]["height"], 1920);
    // An already sent input is not sent again.
    let mut next = shot("next");
    next["settings"] = manifest["settings"].clone();
    pair.laptop.write("next.json", &next);
    let report = pair.laptop.json(&["validate", "next.json", "--worker", "desktop"]).await;
    assert_eq!(report["transfer_bytes"], 0);
}

#[tokio::test]
async fn a_controller_killed_during_a_remote_render_still_gets_the_footage() {
    let pair = Pair::new().await;
    let mut service = pair.laptop.serve().await;
    pair.connects().await;
    pair.laptop.write("shot.json", &slow("take", 3));
    let submit = ["submit", "shot.json", "--worker", "desktop", "--output", "./renders"];
    let job = text(&pair.laptop.json(&submit).await["jobs"][0]["id"]);
    pair.laptop.reaches(&job, "rendering").await;
    service.kill().await.unwrap();
    // The device key survived too, or the desktop would refuse the laptop now.
    let done = pair.laptop.json(&["jobs", "wait", &job]).await;
    assert_eq!((&done["type"], &done["attempt"]), (&json!("job.completed"), &json!(1)));
    assert_eq!(pair.laptop.delivered(), three("take"));
}

#[tokio::test]
async fn a_revoked_controller_cannot_render_any_more() {
    let pair = Pair::new().await;
    pair.desktop.json(&["devices", "revoke", "laptop"]).await;
    for _ in 0..500 {
        if pair.worker().await["connected"] == false {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    pair.laptop.write("shot.json", &shot("take"));
    let submit = ["submit", "shot.json", "--worker", "desktop", "--output", "./renders"];
    let job = text(&pair.laptop.json(&submit).await["jobs"][0]["id"]);
    let out = pair.laptop.run(&["jobs", "wait", &job, "--timeout", "30", "--json"]).await;
    assert_eq!((out.code, &out.json()["error"]["code"]), (9, &json!("PEER_REVOKED")));
}

#[tokio::test]
async fn a_shot_waits_for_the_approval_of_the_desktops_user() {
    let pair = Pair::new().await;
    pair.desktop.json(&["devices", "permissions", "laptop", "--ask", "submit_renders"]).await;
    let submit = async |name: &str| {
        let file = format!("{name}.json");
        pair.laptop.write(&file, &shot(name));
        let submit = ["submit", &file, "--worker", "desktop", "--output", "./renders"];
        text(&pair.laptop.json(&submit).await["jobs"][0]["id"])
    };
    let refused = async |job: &str| {
        let out = pair.laptop.run(&["jobs", "wait", job, "--timeout", "30", "--json"]).await;
        assert_eq!((out.code, &out.json()["error"]["code"]), (9, &json!("AUTHORIZATION_REQUIRED")));
    };
    let decide = async |decision: &str| {
        let waiting = pair.desktop.json(&["approvals", "list"]).await;
        assert_eq!(waiting.as_array().unwrap().len(), 1, "{waiting}");
        pair.desktop.json(&["approvals", decision, &text(&waiting[0]["id"])]).await;
        assert_eq!(pair.desktop.json(&["approvals", "list"]).await, json!([]));
    };

    let job = submit("wanted").await;
    refused(&job).await;
    assert!(pair.laptop.delivered().is_empty());
    decide("approve").await;
    pair.laptop.json(&["jobs", "retry", &job]).await;
    let done = pair.laptop.json(&["jobs", "wait", &job, "--timeout", "30"]).await;
    assert_eq!(done["type"], "job.completed");
    assert_eq!(pair.laptop.delivered(), three("wanted"));

    let job = submit("unwanted").await;
    refused(&job).await;
    decide("deny").await;
    pair.laptop.json(&["jobs", "retry", &job]).await;
    let out = pair.laptop.run(&["jobs", "wait", &job, "--timeout", "30", "--json"]).await;
    assert_eq!(out.code, 9, "{}", out.stdout);
    assert_eq!(pair.laptop.delivered(), three("wanted"));
}
