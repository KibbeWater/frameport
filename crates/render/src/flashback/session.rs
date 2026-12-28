//! One running game and the bridge connection into it.

use super::{
    REPLACE_BRIDGE,
    card::{Card, Reach, Stage as Progressed},
};
use crate::{
    job::{cancelled, cancelled_error, emit},
    process::{LaunchSpec, ProcessTree},
    protocol::{
        BridgeMessage, BridgeTimings, ConnectionFile, FailureCode, Hello, HostMessage, JobKey, LogLevel,
        MAX_LINE, Phase, RejectCode, StartJob,
    },
};
use frameport_core::{
    BRIDGE_VERSION, Error, ErrorCode, Result, Stage,
    job::{Applied, Progress},
    scene::SceneReport,
    traits::RenderEvent,
};
use futures::StreamExt;
use rand::Rng;
use std::{
    io::Write,
    net::Ipv4Addr,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};
use tokio::{
    io::AsyncWriteExt,
    net::{
        TcpListener, TcpStream,
        tcp::{OwnedReadHalf, OwnedWriteHalf},
    },
    sync::{mpsc, watch},
    task::JoinSet,
    time::{Instant, interval_at, sleep_until, timeout},
};
use tokio_util::codec::{FramedRead, LinesCodec};

/// Limits from docs/bridge-protocol.md.
#[derive(Clone, Copy, Debug)]
pub struct Timeouts {
    pub startup: Duration,
    pub hello: Duration,
    pub accept: Duration,
    pub progress: Duration,
    pub cancel: Duration,
    pub shutdown: Duration,
    pub ping: Duration,
    pub silence: Duration,
    /// Between two measurements during an export.
    pub sample: Duration,
}

impl Default for Timeouts {
    fn default() -> Self {
        Self {
            startup: Duration::from_secs(300),
            hello: Duration::from_secs(10),
            accept: Duration::from_secs(10),
            progress: Duration::from_secs(300),
            cancel: Duration::from_secs(15),
            shutdown: Duration::from_secs(15),
            ping: Duration::from_secs(15),
            silence: Duration::from_secs(60),
            sample: Duration::from_secs(1),
        }
    }
}

/// Unauthenticated connections handled at once.
const MAX_PENDING: usize = 16;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Sends game output to whichever job is running.
#[derive(Clone, Default)]
pub struct LogSink(Arc<Mutex<Option<mpsc::Sender<RenderEvent>>>>);

impl LogSink {
    pub fn attach(&self, events: Option<mpsc::Sender<RenderEvent>>) {
        *lock(&self.0) = events;
    }

    async fn line(&self, line: String) {
        let events = lock(&self.0).clone();
        if let Some(events) = events {
            // A consumer that stopped reading must not block the game's stdout.
            let _ = events.send_timeout(RenderEvent::Log(line), Duration::from_secs(1)).await;
        }
    }
}

struct Active {
    key: JobKey,
    messages: mpsc::UnboundedSender<BridgeMessage>,
}

struct Shared {
    log: LogSink,
    active: Mutex<Option<Active>>,
    last_message: Mutex<Instant>,
}

pub struct Session {
    process: ProcessTree,
    writer: OwnedWriteHalf,
    shared: Arc<Shared>,
    closed: watch::Receiver<bool>,
    pub log: LogSink,
    pub hello: Hello,
}

/// A successful ending as the bridge reported it.
#[derive(Debug)]
pub struct Completion {
    pub encoder: String,
    pub output_bytes: u64,
    pub frames: u64,
    pub substitutions: Vec<String>,
    pub timings: BridgeTimings,
    pub applied: Option<Applied>,
    pub scene: Option<SceneReport>,
}

/// How a job ended, and whether the client can take another one.
pub struct Ending {
    pub result: Result<Completion>,
    pub client_usable: bool,
}

/// The listening socket and connection file for one launch.
pub struct Rendezvous {
    listener: TcpListener,
    token: String,
    file: PathBuf,
}

impl Rendezvous {
    pub async fn open(runtime_dir: &Path) -> Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let mut secret = [0u8; 32];
        rand::rng().fill(&mut secret);
        let token: String = secret.iter().map(|b| format!("{b:02x}")).collect();
        let port = listener.local_addr()?.port();
        let file = runtime_dir.join(format!("bridge-{port}.json"));
        let content = serde_json::to_vec(&ConnectionFile {
            bridge_version: BRIDGE_VERSION,
            host: Ipv4Addr::LOCALHOST.to_string(),
            port,
            token: token.clone(),
        })
        .map_err(|e| Error::internal(e.to_string()))?;
        // A crash may have left a file behind for the same port.
        let _ = std::fs::remove_file(&file);
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        // From here on the file is removed when `self` is dropped.
        let rendezvous = Self { listener, token, file };
        options.open(&rendezvous.file)?.write_all(&content)?;
        Ok(rendezvous)
    }

    pub fn connection_file(&self) -> &Path {
        &self.file
    }

    /// Waits for the one connection that knows the token.
    async fn accept(&self, hello_timeout: Duration) -> Result<(Connection, Hello)> {
        let mut pending = JoinSet::new();
        loop {
            tokio::select! {
                socket = self.listener.accept(), if pending.len() < MAX_PENDING => {
                    if let Ok((socket, _)) = socket {
                        pending.spawn(timeout(hello_timeout, read_hello(socket, self.token.clone())));
                    }
                }
                Some(done) = pending.join_next() => match done {
                    Ok(Ok(Some(authenticated))) => return check_version(authenticated).await,
                    _ => tracing::warn!("rejected an unauthenticated bridge connection"),
                }
            }
        }
    }
}

impl Drop for Rendezvous {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.file);
    }
}

struct Connection {
    lines: FramedRead<OwnedReadHalf, LinesCodec>,
    writer: OwnedWriteHalf,
}

/// `None` unless the first line carries the right token. A hello that has the
/// token but is otherwise malformed is returned as an error to report.
async fn read_hello(
    socket: TcpStream,
    token: String,
) -> Option<(Connection, Result<Hello, serde_json::Value>)> {
    let _ = socket.set_nodelay(true);
    let (reader, writer) = socket.into_split();
    let mut lines = FramedRead::new(reader, LinesCodec::new_with_max_length(MAX_LINE));
    let line = lines.next().await?.ok()?;
    let value: serde_json::Value = serde_json::from_str(&line).ok()?;
    if value["type"] != "hello" || !same_secret(value["token"].as_str()?, &token) {
        return None;
    }
    let hello = serde_json::from_value(value.clone()).map_err(|_| value);
    Some((Connection { lines, writer }, hello))
}

/// Takes the same time wherever the first difference is.
fn same_secret(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0, |acc, (x, y)| acc | (x ^ y)) == 0
}

async fn check_version(
    (mut connection, hello): (Connection, Result<Hello, serde_json::Value>),
) -> Result<(Connection, Hello)> {
    let version = match &hello {
        Ok(hello) => Some(u64::from(hello.bridge_version)),
        Err(raw) => raw["bridge_version"].as_u64(),
    };
    let (code, message) = match hello {
        Ok(hello) if hello.bridge_version == BRIDGE_VERSION => {
            write(&mut connection.writer, &HostMessage::Welcome { bridge_version: BRIDGE_VERSION })
                .await
                .map_err(|_| crashed(Stage::Prepare, "The bridge connection was lost."))?;
            return Ok((connection, hello));
        }
        Err(_) if version == Some(u64::from(BRIDGE_VERSION)) => {
            (RejectCode::InvalidHello, "The bridge sent an incomplete hello.")
        }
        _ => (RejectCode::VersionMismatch, "The bridge mod does not match this Frameport version."),
    };
    let reject = HostMessage::Reject { code, message: message.into() };
    let _ = write(&mut connection.writer, &reject).await;
    Err(Error::new(ErrorCode::ProtocolMismatch, Stage::Prepare, format!("{message} {REPLACE_BRIDGE}"))
        .versions(BRIDGE_VERSION.to_string(), version.map_or("unknown".into(), |v| v.to_string())))
}

async fn write(writer: &mut OwnedWriteHalf, message: &HostMessage) -> std::io::Result<()> {
    let mut line = serde_json::to_vec(message)?;
    line.push(b'\n');
    // A frozen game stops reading. Its full socket buffer must not hang us.
    timeout(Duration::from_secs(5), writer.write_all(&line))
        .await
        .unwrap_or_else(|_| Err(std::io::ErrorKind::TimedOut.into()))
}

async fn ended(closed: &mut watch::Receiver<bool>) {
    let _ = closed.wait_for(|c| *c).await;
}

fn crashed(stage: Stage, message: impl Into<String>) -> Error {
    Error::new(ErrorCode::RendererCrashed, stage, message)
}

impl Session {
    /// Starts the game and waits until the bridge is ready. Dropping the
    /// future kills the game.
    pub async fn start(
        spec: &LaunchSpec,
        rendezvous: Rendezvous,
        log: LogSink,
        timeouts: &Timeouts,
        cancel: &mut watch::Receiver<bool>,
    ) -> Result<Self> {
        let sink = log.clone();
        let process = ProcessTree::spawn(spec, move |line| {
            let sink = sink.clone();
            async move { sink.line(line).await }
        })
        .map_err(|e| {
            Error::new(
                ErrorCode::RendererUnavailable,
                Stage::Prepare,
                format!("Minecraft could not be started: {}.", e.kind()),
            )
        })?;
        let (connection, hello) = tokio::select! {
            connected = rendezvous.accept(timeouts.hello) => connected?,
            status = process.exited() => {
                return Err(crashed(
                    Stage::Prepare,
                    format!("Minecraft stopped while starting ({status}). See the job log."),
                ));
            }
            () = cancelled(cancel) => return Err(cancelled_error()),
            () = tokio::time::sleep(timeouts.startup) => {
                return Err(Error::new(
                    ErrorCode::Timeout,
                    Stage::Prepare,
                    "Minecraft did not become ready in time. See the job log.",
                ));
            }
        };
        let shared = Arc::new(Shared {
            log: log.clone(),
            active: Mutex::new(None),
            last_message: Mutex::new(Instant::now()),
        });
        let (closing, closed) = watch::channel(false);
        tokio::spawn(read_messages(connection.lines, shared.clone(), closing));
        Ok(Self { process, writer: connection.writer, shared, closed, log, hello })
    }

    /// The game's process.
    pub fn id(&self) -> Option<u32> {
        self.process.id()
    }

    pub fn is_alive(&self) -> bool {
        self.process.is_running() && !*self.closed.borrow()
    }

    /// Runs one job to its end. Only messages for this attempt count. A job
    /// that starts with `hold` goes on once it has the `card`.
    pub async fn run(
        &mut self,
        start: StartJob,
        card: &mut Card<'_>,
        progressed: &Progressed,
        events: &mpsc::Sender<RenderEvent>,
        cancel: &mut watch::Receiver<bool>,
        timeouts: &Timeouts,
    ) -> Ending {
        let (tx, mut messages) = mpsc::unbounded_channel();
        let key = start.key.clone();
        *lock(&self.shared.active) = Some(Active { key: key.clone(), messages: tx });
        let ending = self.drive(start, &key, &mut messages, card, progressed, events, cancel, timeouts).await;
        *lock(&self.shared.active) = None;
        ending
    }

    #[allow(clippy::too_many_arguments)]
    async fn drive(
        &mut self,
        start: StartJob,
        key: &JobKey,
        messages: &mut mpsc::UnboundedReceiver<BridgeMessage>,
        card: &mut Card<'_>,
        progressed: &Progressed,
        events: &mpsc::Sender<RenderEvent>,
        cancel: &mut watch::Receiver<bool>,
        timeouts: &Timeouts,
    ) -> Ending {
        let lost = |error| Ending { result: Err(error), client_usable: false };
        let mut holding = start.hold;
        if !holding {
            progressed.set(Reach::Turn);
        }
        if write(&mut self.writer, &HostMessage::Start(Box::new(start))).await.is_err() {
            return lost(crashed(Stage::Render, "The bridge connection was lost."));
        }
        let mut deadline = Instant::now() + timeouts.accept;
        let mut ping = interval_at(Instant::now() + timeouts.ping, timeouts.ping);
        let mut seq = 0;
        let mut accepted = false;
        let mut cancelling = false;
        let mut meter = Meter::default();
        let mut closed = self.closed.clone();
        *lock(&self.shared.last_message) = Instant::now();
        loop {
            tokio::select! {
                biased;
                Some(message) = messages.recv() => match message {
                    BridgeMessage::Accepted(_) if !accepted => {
                        accepted = true;
                        if !cancelling {
                            deadline = Instant::now() + timeouts.progress;
                        }
                    }
                    BridgeMessage::Progress { phase, frames_done, frames_total, .. } => {
                        if cancelling {
                            continue;
                        }
                        accepted = true;
                        deadline = Instant::now() + timeouts.progress;
                        if phase == Phase::Rendering {
                            progressed.set(Reach::Exporting);
                        }
                        for event in meter.update(phase, frames_done, frames_total) {
                            emit(events, event).await;
                        }
                    }
                    BridgeMessage::Held(_) => {
                        let line = "The shot is loaded and waits for the one before it.";
                        emit(events, RenderEvent::Log(line.into())).await;
                    }
                    other => if let Some(ending) = ending(other, cancelling) {
                        return ending;
                    }
                },
                () = cancelled(cancel), if !cancelling => {
                    cancelling = true;
                    deadline = Instant::now() + timeouts.cancel;
                    // If this fails, the closed connection ends the loop.
                    let _ = write(&mut self.writer, &HostMessage::Cancel(key.clone())).await;
                }
                () = card.take(), if holding && !cancelling => {
                    holding = false;
                    progressed.set(Reach::Turn);
                    // As above.
                    let _ = write(&mut self.writer, &HostMessage::Proceed(key.clone())).await;
                }
                () = ended(&mut closed) => {
                    // The last messages may have arrived just before the end.
                    while let Ok(message) = messages.try_recv() {
                        if let Some(ending) = ending(message, cancelling) {
                            return Ending { client_usable: false, ..ending };
                        }
                    }
                    if cancelling {
                        return lost(cancelled_error());
                    }
                    let status = timeout(Duration::from_secs(5), self.process.exited()).await;
                    return lost(crashed(Stage::Render, match status {
                        Ok(status) => format!("Minecraft stopped during the render ({status}). See the job log."),
                        Err(_) => "Minecraft closed the bridge connection during the render.".into(),
                    }));
                }
                _ = ping.tick() => {
                    if lock(&self.shared.last_message).elapsed() > timeouts.silence {
                        return lost(if cancelling { cancelled_error() } else {
                            Error::new(ErrorCode::Timeout, Stage::Render, "Minecraft stopped responding.")
                        });
                    }
                    seq += 1;
                    let _ = write(&mut self.writer, &HostMessage::Ping { seq }).await;
                }
                () = sleep_until(deadline) => {
                    return lost(if cancelling { cancelled_error() } else {
                        Error::new(ErrorCode::Timeout, Stage::Render, if accepted {
                            "The render made no progress for too long."
                        } else {
                            "The bridge did not accept the render in time."
                        })
                    });
                }
            }
        }
    }

    /// Asks the game to quit, then kills whatever is left.
    pub async fn stop(mut self, timeouts: &Timeouts) {
        let asked = self.is_alive() && write(&mut self.writer, &HostMessage::Shutdown).await.is_ok();
        self.process.stop(if asked { timeouts.shutdown } else { Duration::ZERO }).await;
    }

    /// Kills the process tree without asking.
    pub async fn kill(self) {
        self.process.stop(Duration::ZERO).await;
    }
}

/// The last word on a job, or `None` for messages that end nothing.
fn ending(message: BridgeMessage, cancelling: bool) -> Option<Ending> {
    let (result, client_usable) = match message {
        BridgeMessage::Completed {
            encoder,
            output_bytes,
            frames,
            substitutions,
            timings,
            applied,
            scene,
            ..
        } => (
            Ok(Completion {
                encoder,
                output_bytes,
                frames,
                substitutions: substitutions
                    .into_iter()
                    .map(|s| without_paths(s, "The renderer changed a setting. See the job log."))
                    .collect(),
                timings: timings.unwrap_or_default(),
                applied,
                scene: scene.map(|scene| SceneReport {
                    warnings: scene
                        .warnings
                        .into_iter()
                        .map(|w| without_paths(w, "The scene has a warning. See the job log."))
                        .collect(),
                    ..scene
                }),
            }),
            true,
        ),
        BridgeMessage::Failed { code, message, .. } => (Err(failure(code, message)), code.keeps_client()),
        BridgeMessage::Cancelled(_) if cancelling => (Err(cancelled_error()), true),
        BridgeMessage::Cancelled(_) => (
            Err(Error::new(
                ErrorCode::RenderFailed,
                Stage::Render,
                "The export was stopped inside the game.",
            )
            .retryable(true)),
            true,
        ),
        _ => return None,
    };
    // Losing a race against completion is still a cancellation.
    let result = if cancelling { Err(cancelled_error()) } else { result };
    Some(Ending { result, client_usable })
}

fn failure(code: FailureCode, message: String) -> Error {
    if message.contains(['/', '\\']) {
        tracing::debug!("the bridge's failure message was replaced because it may contain a path");
    }
    Error::new(code.error_code(), Stage::Render, without_paths(message, code.default_message()))
        .with_details(serde_json::json!({ "bridge_code": code }))
}

/// Errors and reports travel to other machines, so they must not hold paths.
fn without_paths(message: String, fallback: &str) -> String {
    let absolute = |word: &str| {
        let word = word.trim_start_matches(['"', '\'', '(', '[', '<', '`']);
        word.len() > 1 && word.starts_with('/') || word.contains('\\') || word.contains(":/")
    };
    if message.trim().is_empty() || message.split([' ', '\t', '\n', '=']).any(absolute) {
        fallback.into()
    } else {
        message
    }
}

/// Reads until the connection ends. Runs between jobs too.
async fn read_messages(
    mut lines: FramedRead<OwnedReadHalf, LinesCodec>,
    shared: Arc<Shared>,
    closing: watch::Sender<bool>,
) {
    while let Some(Ok(line)) = lines.next().await {
        *lock(&shared.last_message) = Instant::now();
        let message = match serde_json::from_str::<BridgeMessage>(&line) {
            Ok(message) => message,
            Err(_) => {
                shared.log.line("[bridge] Sent a message that could not be read.".into()).await;
                continue;
            }
        };
        if let BridgeMessage::Log { level, message } = message {
            let level = match level {
                LogLevel::Debug => "debug",
                LogLevel::Info => "info",
                LogLevel::Warn => "warn",
                LogLevel::Error => "error",
            };
            shared.log.line(format!("[bridge/{level}] {message}")).await;
            continue;
        }
        if let BridgeMessage::Failed { code, message, .. } = &message {
            shared.log.line(format!("[bridge/error] {code:?}: {message}")).await;
        }
        let Some(key) = message.key() else { continue };
        let active = lock(&shared.active);
        match active.as_ref() {
            Some(active) if active.key == *key => {
                let _ = active.messages.send(message);
            }
            _ => tracing::debug!(job = %key.job_id, attempt = key.attempt, "ignored a stale bridge message"),
        }
    }
    let _ = closing.send(true);
}

/// Turns bridge progress into events, with measured speed.
#[derive(Default)]
struct Meter {
    first: Option<(Instant, u64)>,
    last_done: u64,
}

impl Meter {
    fn update(&mut self, phase: Phase, done: Option<u64>, total: Option<u64>) -> Vec<RenderEvent> {
        let mut out = Vec::new();
        if !matches!(phase, Phase::Rendering | Phase::Finishing) {
            return out;
        }
        let now = Instant::now();
        let (since, first_frame) = *self.first.get_or_insert_with(|| {
            out.push(RenderEvent::Rendering);
            (now, done.unwrap_or(0))
        });
        let (Some(done), Some(total)) = (done, total) else { return out };
        if done < self.last_done || done > total {
            return out;
        }
        self.last_done = done;
        let elapsed = (now - since).as_secs_f64();
        let render_fps =
            (elapsed >= 1.0 && done > first_frame).then(|| (done - first_frame) as f64 / elapsed);
        out.push(RenderEvent::Progress(Progress {
            frames_done: Some(done),
            frames_total: Some(total),
            render_fps,
            eta_seconds: render_fps.map(|fps| (total - done) as f64 / fps),
            ..Progress::default()
        }));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_never_reach_errors() {
        for leaky in [
            "Cannot open /srv/a/replay.zip",
            "Cannot open \"/srv/a\"",
            r"Cannot open C:\a\b",
            "At file:///srv/a",
            "path=/srv/a",
            "",
        ] {
            assert_eq!(without_paths(leaky.into(), "fallback"), "fallback", "{leaky}");
        }
        assert_eq!(without_paths("Only 30 ticks / 2 frames".into(), "x"), "Only 30 ticks / 2 frames");
    }

    #[tokio::test(start_paused = true)]
    async fn speed_is_measured_and_bad_counts_are_ignored() {
        let mut meter = Meter::default();
        assert!(meter.update(Phase::Warmup, None, None).is_empty());
        let events = meter.update(Phase::Rendering, Some(0), Some(100));
        assert!(matches!(events[..], [RenderEvent::Rendering, RenderEvent::Progress(_)]));
        tokio::time::advance(Duration::from_secs(2)).await;
        let events = meter.update(Phase::Rendering, Some(20), Some(100));
        let [RenderEvent::Progress(p)] = &events[..] else { panic!("{events:?}") };
        assert_eq!((p.render_fps, p.eta_seconds), (Some(10.0), Some(8.0)));
        assert!(meter.update(Phase::Rendering, Some(10), Some(100)).is_empty());
        assert!(meter.update(Phase::Rendering, Some(101), Some(100)).is_empty());
    }
}
