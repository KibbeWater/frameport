//! Real processes with real data directories. Nothing outlives a test.

use frameport_core::{
    Result,
    api::{Request, WatchRequest, WatchSnapshot},
};
use frameport_ipc::{Client, HOME_ENV, Handler, InstanceLock, Layout, Server, WatchEvents};
use futures::StreamExt;
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};
use tempfile::TempDir;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, BufReader, Lines},
    process::{Child, ChildStdin, ChildStdout, Command},
    task::JoinHandle,
    time::timeout,
};

/// Only reached when something hangs.
const LIMIT: Duration = Duration::from_secs(60);
/// Set for debug builds only. Keeps the device key out of the real keychain and the
/// service off the network.
pub const TEST_IDENTITY: &str = "FRAMEPORT_TEST_ONLY_IDENTITY_FILE";

pub const FRAMEPORT: &str = env!("CARGO_BIN_EXE_frameport");

pub fn examples() -> PathBuf {
    std::fs::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples")).unwrap()
}

pub struct Output {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl Output {
    /// Stdout has to be exactly one JSON value on one line.
    #[track_caller]
    pub fn json(&self) -> Value {
        assert_eq!(self.stdout.lines().count(), 1, "stdout: {}\nstderr: {}", self.stdout, self.stderr);
        serde_json::from_str(&self.stdout).unwrap()
    }

    #[track_caller]
    pub fn lines(&self) -> Vec<Value> {
        self.stdout.lines().map(|l| serde_json::from_str(l).unwrap()).collect()
    }

    #[track_caller]
    pub fn ok(self) -> Self {
        assert_eq!(self.code, 0, "stdout: {}\nstderr: {}", self.stdout, self.stderr);
        self
    }
}

pub async fn finish(mut command: Command) -> Output {
    let output = timeout(LIMIT, command.output()).await.expect("the command hangs").unwrap();
    Output {
        code: output.status.code().unwrap_or(-1),
        stdout: String::from_utf8(output.stdout).unwrap(),
        stderr: String::from_utf8(output.stderr).unwrap(),
    }
}

/// Kills everything that still works for one device.
///
/// Commands start the service in a session of its own, so it would survive the
/// test. The shell waits on a pipe that closes with this value or with the
/// test process, even if that one is killed. Then it ends whoever holds the
/// service lock or runs in the project directory.
#[cfg(unix)]
struct Reaper(std::process::Child);

#[cfg(unix)]
impl Reaper {
    fn new(dir: &Path) -> Self {
        let script = r#"trap '' INT TERM HUP; cat
            pids=$(lsof -t "$1/data/run/service.lock" "$1/project" 2>&-)
            [ -z "$pids" ] || kill -9 $pids"#;
        let mut command = std::process::Command::new("/bin/sh");
        command.args(["-c", script, "reaper"]).arg(dir);
        let command = command.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null());
        Self(command.env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin").spawn().unwrap())
    }
}

#[cfg(unix)]
impl Drop for Reaper {
    fn drop(&mut self) {
        self.0.stdin.take();
        let _ = self.0.wait();
    }
}

/// Windows has no equivalent of `lsof`, so this asks the service to stop.
#[cfg(windows)]
struct Reaper(PathBuf);

#[cfg(windows)]
impl Reaper {
    fn new(dir: &Path) -> Self {
        Self(dir.join("data"))
    }
}

#[cfg(windows)]
impl Drop for Reaper {
    fn drop(&mut self) {
        let run = |args: &[&str]| {
            let mut command = std::process::Command::new(FRAMEPORT);
            command.args(args).env(HOME_ENV, &self.0).stdin(Stdio::null()).output()
        };
        let _ = run(&["service", "stop", "--now"]);
        for _ in 0..100 {
            let status = run(&["service", "status"]);
            if !status.is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("\"running\":true")) {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

/// One device: its data directory and a project directory to work in.
pub struct Device {
    // Dropped in this order: the directory goes when nothing uses it.
    _reaper: Reaper,
    dir: TempDir,
}

impl Device {
    /// Nothing is running or configured yet.
    pub fn blank() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("project");
        std::fs::create_dir_all(project.join("assets")).unwrap();
        for asset in ["assets/replay.zip", "assets/camera.json"] {
            std::fs::copy(examples().join(asset), project.join(asset)).unwrap();
        }
        Self { _reaper: Reaper::new(dir.path()), dir }
    }

    /// Renders with the simulated renderer. Runs the service in the background.
    pub async fn renderer() -> Self {
        let device = Self::blank();
        device.set("discovery", "false").await;
        device.set("simulated_renderer", "true").await;
        device.save_profile().await;
        device
    }

    pub async fn save_profile(&self) {
        let mut profile = read_json(&examples().join("profile.json"));
        profile["name"] = json!("cinematic");
        self.write("profile.json", &profile);
        self.run(&["profiles", "save", "profile.json"]).await.ok();
    }

    pub async fn set(&self, key: &str, value: &str) {
        self.run(&["settings", "set", key, value]).await.ok();
    }

    pub fn data(&self) -> PathBuf {
        self.dir.path().join("data")
    }
    pub fn layout(&self) -> Layout {
        Layout::at(self.data()).unwrap()
    }
    pub fn project(&self) -> PathBuf {
        self.dir.path().join("project")
    }
    pub fn path(&self, name: &str) -> PathBuf {
        self.project().join(name)
    }

    pub fn write(&self, name: &str, value: &Value) {
        std::fs::write(self.path(name), value.to_string()).unwrap();
    }

    /// Names in the output directory, sorted.
    pub fn delivered(&self) -> Vec<String> {
        let Ok(entries) = std::fs::read_dir(self.path("renders")) else { return Vec::new() };
        let mut names: Vec<_> = entries.map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        names.sort();
        names
    }

    pub fn program(&self, program: impl AsRef<std::ffi::OsStr>) -> Command {
        self.program_at(program, &self.data())
    }

    fn program_at(&self, program: impl AsRef<std::ffi::OsStr>, data: &Path) -> Command {
        let mut command = Command::new(program);
        command.current_dir(self.project()).env(HOME_ENV, data).stdin(Stdio::null()).kill_on_drop(true);
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        if cfg!(debug_assertions) {
            command.env(TEST_IDENTITY, self.dir.path().join("identity"));
        }
        command
    }

    pub fn command(&self, args: &[&str]) -> Command {
        let mut command = self.program(FRAMEPORT);
        // Without ffmpeg the results do not depend on the machine.
        command.args(args).env("PATH", "");
        command
    }

    pub async fn run(&self, args: &[&str]) -> Output {
        finish(self.command(args)).await
    }

    #[track_caller]
    pub fn json(&self, args: &[&str]) -> impl Future<Output = Value> {
        let caller = std::panic::Location::caller();
        let command = self.command(&[args, &["--json"]].concat());
        async move {
            let out = finish(command).await;
            assert_eq!(out.code, 0, "{caller}\nstdout: {}\nstderr: {}", out.stdout, out.stderr);
            out.json()
        }
    }

    pub fn spawn(&self, args: &[&str]) -> Running {
        Running::new(self.command(args))
    }

    /// Runs the service as a child, so that a test can kill it on any system.
    pub async fn serve(&self) -> Child {
        self.run(&["service", "stop", "--now"]).await.ok();
        self.until_running(false).await;
        let service = self.command(&["service", "run"]).spawn().unwrap();
        self.until_running(true).await;
        service
    }

    pub async fn until_running(&self, wanted: bool) {
        let state = async {
            while self.json(&["service", "status"]).await["running"] != wanted {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            // It stops answering before it has closed its files.
            while !wanted && InstanceLock::acquire(&self.layout()).await.is_err() {}
        };
        timeout(LIMIT, state).await.expect("the service does not change its state");
    }

    /// Submits a manifest and returns the job IDs.
    pub async fn submit(&self, manifest: &Value) -> Value {
        let name = format!("{}.manifest.json", manifest["external_id"].as_str().unwrap());
        self.write(&name, manifest);
        self.json(&["submit", &name, "--worker", "local", "--output", "./renders"]).await
    }

    pub async fn submit_shot(&self, manifest: &Value) -> String {
        text(&self.submit(manifest).await["jobs"][0]["id"])
    }

    /// Watches until the job shows this state.
    pub async fn reaches(&self, job: &str, state: &str) {
        let now = self.json(&["jobs", "get", job]).await;
        if now["state"] != state {
            let mut watch = self.spawn(&["watch", job, "--after", &text(&now["cursor"]), "--jsonl"]);
            while watch.event().await["state"] != state {}
        }
    }
}

pub struct Running {
    child: Child,
    stdout: Option<Lines<BufReader<ChildStdout>>>,
}

impl Running {
    pub fn new(mut command: Command) -> Self {
        let mut child = command.spawn().unwrap();
        let stdout = child.stdout.take().map(|out| BufReader::new(out).lines());
        Self { child, stdout }
    }

    pub fn with_stdin(command: Command) -> (Self, ChildStdin) {
        let mut running = Self::new(command);
        let stdin = running.child.stdin.take().unwrap();
        (running, stdin)
    }

    #[cfg(unix)]
    pub fn id(&self) -> i32 {
        self.child.id().unwrap() as i32
    }

    pub async fn line(&mut self) -> String {
        let line = self.stdout.as_mut().unwrap().next_line();
        timeout(LIMIT, line).await.expect("no line arrived").unwrap().expect("the command ended")
    }

    pub async fn event(&mut self) -> Value {
        serde_json::from_str(&self.line().await).unwrap()
    }

    pub fn close_stdout(&mut self) {
        self.stdout = None;
    }

    pub async fn kill(mut self) {
        self.child.kill().await.unwrap();
    }

    /// The rest of the output.
    pub async fn finish(mut self) -> Output {
        let (mut stdout, mut stderr) = (String::new(), String::new());
        let mut err = self.child.stderr.take().unwrap();
        let rest = async {
            if let Some(lines) = &mut self.stdout {
                while let Some(line) = lines.next_line().await.unwrap() {
                    stdout.push_str(&line);
                    stdout.push('\n');
                }
            }
            err.read_to_string(&mut stderr).await.unwrap();
            self.child.wait().await.unwrap()
        };
        let status = timeout(LIMIT, rest).await.expect("the command hangs");
        Output { code: status.code().unwrap_or(-1), stdout, stderr }
    }
}

/// Stands between commands and a device's service. It records every request
/// and can cut all connections.
pub struct Relay {
    data: TempDir,
    lock: InstanceLock,
    handler: Arc<Forward>,
    server: JoinHandle<()>,
}

struct Forward {
    service: Layout,
    requests: Mutex<Vec<Value>>,
}

impl Forward {
    fn record(&self, request: &Request) {
        self.requests.lock().unwrap().push(serde_json::to_value(request).unwrap());
    }
}

#[async_trait::async_trait]
impl Handler for Forward {
    async fn call(&self, request: Request) -> Result<Value> {
        self.record(&request);
        Client::connect(&self.service).await?.call(request).await
    }

    async fn watch(&self, request: WatchRequest) -> Result<(WatchSnapshot, WatchEvents)> {
        self.record(&Request::Watch(request.clone()));
        let (snapshot, events) = Client::connect(&self.service).await?.watch(request).await?;
        Ok((snapshot, events.boxed()))
    }
}

impl Relay {
    pub async fn to(device: &Device) -> Self {
        let data = tempfile::tempdir().unwrap();
        let lock = InstanceLock::acquire(&Layout::at(data.path()).unwrap()).await.unwrap();
        let handler = Arc::new(Forward { service: device.layout(), requests: Mutex::default() });
        let server = Self::serve(&lock, &handler);
        Self { data, lock, handler, server }
    }

    fn serve(lock: &InstanceLock, handler: &Arc<Forward>) -> JoinHandle<()> {
        let server = Server::bind(lock).unwrap();
        tokio::spawn(server.run(handler.clone(), std::future::pending()))
    }

    /// Drops every connection without a word. New ones are refused.
    pub async fn cut(&mut self) {
        self.server.abort();
        let _ = (&mut self.server).await;
    }

    pub fn restore(&mut self) {
        self.server = Self::serve(&self.lock, &self.handler);
    }

    /// Points a command of `device` at this relay.
    pub fn through(&self, mut command: Command) -> Command {
        command.env(HOME_ENV, self.data.path());
        command
    }

    pub async fn run(&self, device: &Device, args: &[&str]) -> Output {
        finish(self.through(device.command(args))).await
    }

    pub fn requests(&self) -> Vec<Value> {
        self.handler.requests.lock().unwrap().clone()
    }

    pub fn methods(&self) -> Vec<String> {
        self.requests().iter().map(|r| text(&r["method"])).collect()
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.server.abort();
    }
}

#[track_caller]
pub fn text(value: &Value) -> String {
    value.as_str().unwrap_or_else(|| panic!("not a string: {value}")).to_owned()
}

#[track_caller]
pub fn read_json(path: &Path) -> Value {
    let bytes = std::fs::read(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    serde_json::from_slice(&bytes).unwrap()
}

/// A small shot. `name` is its external ID and its file name.
pub fn shot(name: &str) -> Value {
    json!({
        "schema_version": 1, "external_id": name, "renderer": "frameport.simulated", "profile": "cinematic",
        "inputs": {"replay": "assets/replay.zip", "editor_state": "assets/camera.json"},
        "settings": {"width": 64, "height": 128, "fps": 20, "start_tick": 0, "end_tick": 20, "audio": true},
        "output": {"filename": format!("{name}.mp4"), "format": "mp4"}
    })
}

/// A shot that makes the simulated renderer slow or lets it fail.
pub fn simulated(name: &str, data: Value) -> Value {
    let mut manifest = shot(name);
    manifest["extensions"] = json!({"frameport.simulation": {"version": 1, "required": true, "data": data}});
    manifest
}

/// Takes about `seconds` to render.
pub fn slow(name: &str, seconds: u64) -> Value {
    simulated(name, json!({"delay_ms_per_frame": seconds * 1000 / 20}))
}

pub fn batch(id: &str, shots: &[Value]) -> Value {
    json!({"schema_version": 1, "external_id": id, "shots": shots})
}

pub fn three(stem: &str) -> Vec<String> {
    ["json", "log", "mp4"].map(|e| format!("{stem}.{e}")).to_vec()
}

/// Terminal events by job: `(job_id, type)`.
pub fn outcomes(events: &[Value]) -> Vec<(String, String)> {
    let jobs = events.iter().filter(|e| e.get("job_id").is_some());
    let jobs = jobs.filter(|e| e["type"] != "job.state" && e["type"] != "job.progress");
    jobs.map(|e| (text(&e["job_id"]), text(&e["type"]))).collect()
}
