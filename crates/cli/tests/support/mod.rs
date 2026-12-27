use frameport_core::{
    Error, ErrorCode, Stage,
    api::Request,
    event::{BatchSummary, EventBody},
    job::{Artifacts, JobState, Progress},
};
use frameport_ipc::{HOME_ENV, InstanceLock, Layout, Server, testing::FakeHandler};
use serde_json::{Value, json};
use std::{path::Path, path::PathBuf, process::Stdio, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, Lines},
    process::{Child, ChildStdin, ChildStdout, Command},
    sync::oneshot,
    task::JoinHandle,
    time::timeout,
};

/// Only reached when something hangs.
const LIMIT: Duration = Duration::from_secs(20);

pub struct Output {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl Output {
    /// Stdout must be exactly one JSON value on one line.
    pub fn json(&self) -> Value {
        assert_eq!(self.stdout.lines().count(), 1, "stdout: {}\nstderr: {}", self.stdout, self.stderr);
        serde_json::from_str(&self.stdout).unwrap()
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

/// A private directory with a place for Frameport's data.
pub struct Home(tempfile::TempDir);

impl Home {
    pub fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }
    pub fn path(&self) -> &Path {
        self.0.path()
    }
    /// Does not exist until something uses the service.
    pub fn data(&self) -> PathBuf {
        self.path().join("data")
    }
    pub fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_frameport"));
        command.args(args).env(HOME_ENV, self.data()).stdin(Stdio::null()).kill_on_drop(true);
        command
    }
    pub async fn run(&self, args: &[&str]) -> Output {
        finish(self.command(args)).await
    }
}

/// A scripted service behind the real local endpoint.
pub struct Service {
    pub home: Home,
    pub fake: Arc<FakeHandler>,
    stop: oneshot::Sender<()>,
    server: JoinHandle<()>,
}

impl Service {
    pub async fn start() -> Self {
        Self::serve(Home::new(), FakeHandler::new()).await
    }

    async fn serve(home: Home, fake: Arc<FakeHandler>) -> Self {
        let layout = Layout::at(home.data()).unwrap();
        layout.create().unwrap();
        let lock = InstanceLock::acquire(&layout).await.unwrap();
        let server = Server::bind(&lock).unwrap();
        let (stop, stopped) = oneshot::channel::<()>();
        let handler = fake.clone();
        let server = tokio::spawn(async move { server.run(handler, async { drop(stopped.await) }).await });
        Self { home, fake, stop, server }
    }

    pub async fn restart(self) -> Self {
        self.stop.send(()).unwrap();
        self.server.await.unwrap();
        Self::serve(self.home, self.fake).await
    }

    pub fn command(&self, args: &[&str]) -> Command {
        self.home.command(args)
    }

    pub async fn run(&self, args: &[&str]) -> Output {
        self.home.run(args).await
    }

    pub fn spawn(&self, args: &[&str]) -> Running {
        let mut command = self.command(args);
        let mut child = command.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        let stdout = child.stdout.take().map(|out| BufReader::new(out).lines());
        Running { child, stdout }
    }

    /// Returns once this many watches were opened.
    pub async fn watches(&self, count: usize) {
        let opened = async {
            while self.fake.requests().iter().filter(|r| matches!(r, Request::Watch(_))).count() < count {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        };
        timeout(LIMIT, opened).await.expect("no watch was opened");
    }
}

pub struct Running {
    child: Child,
    stdout: Option<Lines<BufReader<ChildStdout>>>,
}

impl Running {
    #[cfg(unix)]
    pub fn id(&self) -> u32 {
        self.child.id().unwrap()
    }

    pub async fn line(&mut self) -> String {
        let line = self.stdout.as_mut().unwrap().next_line();
        timeout(LIMIT, line).await.expect("no line arrived").unwrap().expect("the command ended")
    }

    pub fn close_stdout(&mut self) {
        self.stdout = None;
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

/// A minimal MCP client.
pub struct Mcp {
    running: Running,
    stdin: ChildStdin,
    next_id: u64,
}

impl Mcp {
    pub async fn start(service: &Service) -> Self {
        let mut command = service.command(&["mcp"]);
        let command = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = command.spawn().unwrap();
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().map(|out| BufReader::new(out).lines());
        let mut mcp = Self { running: Running { child, stdout }, stdin, next_id: 0 };
        let client = json!({"name": "test", "version": "1"});
        let hello = json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": client});
        let server = mcp.request("initialize", hello).await;
        assert_eq!(server["serverInfo"]["name"], "frameport");
        mcp.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"})).await;
        mcp
    }

    async fn send(&mut self, message: Value) {
        self.stdin.write_all(format!("{message}\n").as_bytes()).await.unwrap();
    }

    pub async fn request(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        self.send(json!({"jsonrpc": "2.0", "id": self.next_id, "method": method, "params": params})).await;
        let mut reply: Value = serde_json::from_str(&self.running.line().await).unwrap();
        assert_eq!(reply["id"], self.next_id, "{reply}");
        assert!(reply.get("error").is_none(), "{reply}");
        reply["result"].take()
    }

    pub async fn call(&mut self, tool: &str, arguments: Value) -> Value {
        self.request("tools/call", json!({"name": tool, "arguments": arguments})).await
    }

    pub async fn close(self) -> Output {
        drop(self.stdin);
        self.running.finish().await
    }
}

pub fn state(job: &str, batch: Option<&str>, state: JobState) -> EventBody {
    EventBody::JobState { batch_id: batch.map(Into::into), job_id: job.into(), attempt: 1, state }
}

pub fn progress(job: &str, frames: u64) -> EventBody {
    let progress = Progress { frames_done: Some(frames), ..Progress::default() };
    let state = JobState::Rendering;
    EventBody::JobProgress { batch_id: None, job_id: job.into(), attempt: 1, state, progress }
}

pub fn completed(job: &str, batch: Option<&str>) -> EventBody {
    let artifacts = Artifacts {
        video: format!("renders/{job}.mp4"),
        report: format!("renders/{job}.json"),
        log: None,
        files: Vec::new(),
    };
    EventBody::JobCompleted { batch_id: batch.map(Into::into), job_id: job.into(), attempt: 1, artifacts }
}

pub fn failed(job: &str, batch: Option<&str>) -> EventBody {
    // Its own exit code would be 8. The watch reports a failed render.
    let error = Error::new(ErrorCode::ProfileMismatch, Stage::Preflight, "Scripted failure.");
    EventBody::JobFailed { batch_id: batch.map(Into::into), job_id: job.into(), attempt: 1, error }
}

pub fn cancelled(job: &str, batch: Option<&str>) -> EventBody {
    let error = Error::new(ErrorCode::Cancelled, Stage::Render, "Cancelled.");
    EventBody::JobCancelled { batch_id: batch.map(Into::into), job_id: job.into(), attempt: 1, error }
}

pub fn summary(batch: &str, completed: &[&str], failed: &[&str]) -> EventBody {
    let ids = |list: &[&str]| list.iter().map(|id| (*id).into()).collect();
    let summary = BatchSummary {
        total: (completed.len() + failed.len()) as u32,
        completed: ids(completed),
        failed: ids(failed),
        cancelled: Vec::new(),
    };
    EventBody::BatchFinished { batch_id: batch.into(), summary }
}

pub fn shot(id: &str) -> Value {
    json!({
        "schema_version": 1, "external_id": id, "renderer": "minecraft.flashback", "profile": "cinematic",
        "inputs": {"replay": "replay.zip", "editor_state": "camera.json"},
        "settings": {"width": 540, "height": 960, "fps": 15, "start_tick": 0, "end_tick": 20},
        "output": {"filename": format!("{id}.mp4"), "format": "mp4"}
    })
}

/// A manifest with synthetic inputs next to it.
pub fn write_shot(dir: &Path, file: &str, id: &str) {
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(dir.join("replay.zip"), b"PK\x03\x04synthetic").unwrap();
    std::fs::write(dir.join("camera.json"), "{}").unwrap();
    std::fs::write(dir.join(file), shot(id).to_string()).unwrap();
}
