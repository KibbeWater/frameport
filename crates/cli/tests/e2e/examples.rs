//! Runs everything in `examples/` as it is documented there.

use crate::harness::*;

/// A project directory with a copy of the examples, set up as in the README.
async fn example_project() -> Device {
    let device = Device::blank();
    for entry in std::fs::read_dir(examples()).unwrap() {
        let path = entry.unwrap().path();
        if path.is_file() {
            std::fs::copy(&path, device.path(path.file_name().unwrap().to_str().unwrap())).unwrap();
        }
    }
    device.set("discovery", "false").await;
    let readme = std::fs::read_to_string(examples().join("README.md")).unwrap();
    for line in ["frameport settings set simulated_renderer true", "frameport profiles save profile.json"] {
        assert!(readme.contains(line), "the README does not say: {line}");
        let args: Vec<_> = line.split(' ').skip(1).collect();
        device.run(&args).await.ok();
    }
    device
}

#[tokio::test]
async fn the_manifests_render_as_they_are() {
    let device = example_project().await;
    for (file, shots) in [("shot.json", 1), ("batch.json", 3)] {
        let report = device.json(&["validate", file, "--worker", "local"]).await;
        assert_eq!(report["valid"], true, "{file}: {report}");
        let submitted = device.json(&["submit", file, "--worker", "local", "--output", "./renders"]).await;
        assert_eq!(submitted["jobs"].as_array().unwrap().len(), shots);
        for job in submitted["jobs"].as_array().unwrap() {
            device.json(&["jobs", "wait", &text(&job["id"])]).await;
        }
    }
    assert_eq!(device.delivered().len(), 4 * 3);
}

#[tokio::test]
async fn the_fixtures_can_be_generated_again() {
    let device = Device::blank();
    std::fs::copy(examples().join("make_fixtures.py"), device.path("make_fixtures.py")).unwrap();
    std::fs::remove_dir_all(device.path("assets")).unwrap();
    let python = if cfg!(windows) { "python" } else { "python3" };
    let mut command = device.program(python);
    command.args(["-I", "make_fixtures.py"]);
    finish(command).await.ok();
    for asset in ["assets/replay.zip", "assets/camera.json"] {
        let committed = std::fs::read(examples().join(asset)).unwrap();
        assert!(std::fs::read(device.path(asset)).unwrap() == committed, "{asset} differs");
    }
}

/// The scripts need a POSIX shell and jq.
#[cfg(unix)]
mod scripts {
    use super::*;
    use serde_json::json;
    use std::path::Path;
    use tokio::process::Command;

    fn script(device: &Device, line: &str) -> Command {
        let mut words = line.split(' ');
        let mut command = device.program(device.path(words.next().unwrap()));
        let bin = Path::new(FRAMEPORT).parent().unwrap();
        let path = std::env::var_os("PATH").unwrap_or_default();
        let dirs = std::iter::once(bin.to_owned()).chain(std::env::split_paths(&path));
        command.args(words).env("PATH", std::env::join_paths(dirs).unwrap());
        command
    }

    #[tokio::test]
    async fn the_shell_example_prints_usable_files() {
        let device = example_project().await;
        let relay = Relay::to(&device).await;
        let run = "./render.sh shot.json ./renders";
        let first = finish(relay.through(script(&device, run))).await.ok();
        assert_eq!(first.stdout, "renders/shot-001-v1.mp4\nrenders/shot-001-v1.json\n");
        assert_eq!(relay.methods(), ["validate", "submit", "watch"]);
        // Safe to repeat.
        let second = finish(script(&device, run)).await.ok();
        assert_eq!((first.stdout, first.stderr), (second.stdout, second.stderr));

        // Failures keep the exit code and say why.
        device.write("failing.json", &{
            let mut shot = simulated("failing", json!({"fail_at_stage": "render"}));
            shot["profile"] = json!("example");
            shot
        });
        let out = finish(script(&device, "./render.sh failing.json ./renders")).await;
        assert_eq!((out.code, out.stdout.as_str()), (9, ""));
        assert!(out.stderr.contains("RENDER_FAILED: Simulated failure."), "{}", out.stderr);
        device.write("failing.json", &shot("unknown-profile"));
        let out = finish(script(&device, "./render.sh failing.json ./renders")).await;
        assert_eq!((out.code, out.stdout.as_str()), (1, ""));
        assert!(out.stderr.contains("NOT_FOUND"), "{}", out.stderr);
    }

    #[tokio::test]
    async fn the_agent_example_leaves_and_comes_back() {
        let device = example_project().await;
        let relay = Relay::to(&device).await;
        let run = async |line: &str| finish(relay.through(script(&device, line))).await;
        // It returns although nothing can be rendered yet.
        device.json(&["queue", "pause"]).await;
        let submitted = run("./agent.sh submit batch.json ./renders").await.ok();
        assert_eq!(submitted.stdout.lines().count(), 3);
        assert_eq!(run("./agent.sh submit batch.json ./renders").await.ok().stdout, submitted.stdout);
        device.json(&["queue", "resume"]).await;
        let collected = run("./agent.sh collect").await.ok();
        let videos: Vec<_> = (1..=3).map(|n| format!("ready renders/sequence-00{n}-v1.mp4")).collect();
        // A video can be returned while the next shot renders, so the order may vary.
        let mut lines: Vec<_> = collected.stdout.lines().map(str::to_owned).collect();
        assert_eq!(lines.pop().as_deref(), Some("finished 3 of 3"), "{}", collected.stdout);
        lines.sort();
        assert_eq!(lines, videos);
        // Every shot was handled already.
        assert_eq!(run("./agent.sh collect").await.ok().stdout, "");
        assert_eq!(relay.methods(), ["submit_batch", "submit_batch", "watch", "watch"]);

        // Another agent without notes.
        let found = run("./agent.sh find example-sequence-shot-002-v1").await.ok();
        assert!(found.stdout.ends_with(" completed renders/sequence-002-v1.mp4\n"), "{}", found.stdout);
    }

    #[tokio::test]
    async fn the_agent_example_starts_over_when_its_cursor_expired() {
        let device = example_project().await;
        finish(script(&device, "./agent.sh submit batch.json ./renders")).await.ok();
        // Newer than the journal, which is refused like a cursor that is too old.
        std::fs::write(device.path(".frameport-agent/cursor"), "evt_100000").unwrap();
        let collected = finish(script(&device, "./agent.sh collect")).await.ok();
        assert!(collected.stdout.ends_with("finished 3 of 3\n"), "{}", collected.stdout);
        assert_eq!(collected.stdout.lines().count(), 4);
    }
}
