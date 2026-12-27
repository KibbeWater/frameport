use crate::{
    InstanceLock,
    frame::{FrameReader, ReadError, encode, too_long, write_frames},
    io_error,
    platform::Listener,
    protocol,
};
use async_trait::async_trait;
use frameport_core::{
    API_VERSION, Error, ErrorCode, Result, Stage,
    api::{Request, RequestFrame, ResponseBody, ResponseFrame, WatchRequest, WatchSnapshot, result_schemas},
    event::Event,
};
use futures::{FutureExt, StreamExt, stream::BoxStream};
use serde::Deserialize;
use serde_json::Value;
use std::{collections::HashMap, panic::AssertUnwindSafe, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    sync::mpsc,
    task::JoinSet,
};
use tokio_util::{sync::CancellationToken, task::AbortOnDropHandle};

pub(crate) const HEARTBEAT: Duration = Duration::from_secs(15);
/// How long running calls may take to finish after a shutdown request.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(10);
/// Calls and watches in progress on one connection.
const MAX_CONCURRENT: usize = 256;
/// Frames waiting for a slow client before its handlers are held back.
const OUTGOING_FRAMES: usize = 32;
/// Stops one watch without closing the connection. `id` is the watch's own.
pub(crate) const WATCH_CANCEL: &str = "watch.cancel";

pub type WatchEvents = BoxStream<'static, Result<Event>>;

/// What the service does with requests. The transport handles everything else.
#[async_trait]
pub trait Handler: Send + Sync + 'static {
    /// Never receives `Request::Watch`. Runs to completion even if the client
    /// disconnects.
    async fn call(&self, request: Request) -> Result<Value>;

    /// The stream is dropped when the client disconnects. It is not polled
    /// while the client is slow. Ending it tells the client the watch is done.
    async fn watch(&self, request: WatchRequest) -> Result<(WatchSnapshot, WatchEvents)>;
}

/// The bound local endpoint. Dropping it removes the socket.
pub struct Server {
    listener: Listener,
    // Declared after the listener: the socket goes before the lock does.
    _lock: InstanceLock,
}

impl Server {
    /// Clients can connect once this returns. Replaces a socket that a crashed
    /// service left behind, which is safe because `lock` is held.
    pub fn bind(lock: &InstanceLock) -> Result<Self> {
        let layout = lock.layout();
        // `endpoint` resolves links, so compare it with the resolved home.
        let home = std::fs::canonicalize(layout.home())
            .map_err(|e| io_error("The data directory could not be opened", &e))?;
        let listener = Listener::bind(&home, layout.endpoint())
            .map_err(|e| io_error("The local API endpoint could not be opened", &e))?;
        Ok(Self { listener, _lock: lock.clone() })
    }

    /// Serves until `shutdown` completes. Then it accepts nothing new, ends
    /// watches with a retryable `STREAM_ERROR` and lets running calls finish.
    pub async fn run(self, handler: Arc<dyn Handler>, shutdown: impl Future<Output = ()>) {
        let Self { mut listener, _lock } = self;
        let stopping = CancellationToken::new();
        let mut connections = JoinSet::new();
        tokio::pin!(shutdown);
        loop {
            tokio::select! {
                biased;
                () = &mut shutdown => break,
                Some(_) = connections.join_next() => {}
                accepted = listener.accept() => match accepted {
                    Ok(stream) => {
                        connections.spawn(serve_connection(stream, handler.clone(), stopping.clone()));
                    }
                    Err(e) => {
                        tracing::warn!(kind = %e.kind(), "could not accept a local API client");
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                }
            }
        }
        drop(listener);
        stopping.cancel();
        let finished = async { while connections.join_next().await.is_some() {} };
        if tokio::time::timeout(SHUTDOWN_GRACE, finished).await.is_err() {
            tracing::warn!("some local API calls were still running at shutdown");
            connections.shutdown().await;
        }
    }
}

/// Read before the full request, so a mismatch can still be answered.
#[derive(Deserialize)]
struct Header {
    api_version: u32,
    id: u64,
    method: String,
}

pub(crate) async fn serve_connection<S>(stream: S, handler: Arc<dyn Handler>, stopping: CancellationToken)
where
    S: AsyncRead + AsyncWrite + Send + 'static,
{
    let (read, write) = tokio::io::split(stream);
    let (out, frames) = mpsc::channel(OUTGOING_FRAMES);
    let mut writer = AbortOnDropHandle::new(tokio::spawn(write_frames(write, frames)));
    let mut writing = true;
    let mut connection = Connection {
        handler,
        out,
        stopping: stopping.clone(),
        closed: CancellationToken::new(),
        tasks: JoinSet::new(),
        watches: HashMap::new(),
    };
    let mut reader = FrameReader::new(read);
    loop {
        tokio::select! {
            biased;
            () = stopping.cancelled() => break,
            _ = &mut writer => {
                writing = false;
                break;
            }
            Some(finished) = connection.tasks.join_next() => {
                if let Ok(Some(id)) = finished {
                    connection.watches.remove(&id);
                }
            }
            line = reader.next() => {
                let fatal = match line {
                    Ok(Some(line)) => connection.dispatch(&line).await,
                    Ok(None) => break,
                    Err(ReadError::TooLong) => Err(too_long()),
                    Err(ReadError::Io(e)) => {
                        tracing::debug!(kind = %e.kind(), "local API connection failed");
                        break;
                    }
                };
                if let Err(error) = fatal {
                    // Zero, because the request's own id is unknown.
                    send(&connection.out, 0, ResponseBody::Error(error)).await;
                    break;
                }
            }
        }
    }
    let Connection { closed, mut tasks, out, .. } = connection;
    closed.cancel();
    drop(out);
    while tasks.join_next().await.is_some() {}
    if writing {
        let _ = writer.await;
    }
}

struct Connection {
    handler: Arc<dyn Handler>,
    out: mpsc::Sender<Vec<u8>>,
    stopping: CancellationToken,
    closed: CancellationToken,
    /// A finished watch returns its id.
    tasks: JoinSet<Option<u64>>,
    watches: HashMap<u64, CancellationToken>,
}

impl Connection {
    /// An error closes the connection.
    async fn dispatch(&mut self, line: &[u8]) -> Result<()> {
        let header: Header = serde_json::from_slice(line)
            .map_err(|_| protocol("Expected a JSON line with api_version, id and method."))?;
        let id = header.id;
        match self.start(header, line) {
            Ok(()) => {}
            Err(error) => {
                send(&self.out, id, ResponseBody::Error(error)).await;
            }
        }
        Ok(())
    }

    /// An error answers this request only.
    fn start(&mut self, header: Header, line: &[u8]) -> Result<()> {
        let Header { api_version, id, method } = header;
        if api_version != API_VERSION {
            let fix = if api_version > API_VERSION {
                "The running Frameport service is older than this client. Restart or update Frameport."
            } else {
                "This client is older than the running Frameport service. Update the client."
            };
            return Err(protocol(fix).versions(API_VERSION.to_string(), api_version.to_string()));
        }
        if method == WATCH_CANCEL {
            if let Some(watch) = self.watches.get(&id) {
                watch.cancel();
            }
            return Ok(());
        }
        if self.tasks.len() >= MAX_CONCURRENT {
            return Err(Error::new(
                ErrorCode::LimitExceeded,
                Stage::Request,
                "Too many requests are running on this connection. Wait for some to finish.",
            )
            .retryable(true));
        }
        let frame: RequestFrame = serde_json::from_slice(line).map_err(|_| bad_request(&method))?;
        let (handler, out) = (self.handler.clone(), self.out.clone());
        match frame.request {
            Request::Watch(request) => {
                if self.watches.contains_key(&id) {
                    return Err(Error::invalid("This id belongs to a watch that is still open."));
                }
                let cancel = self.closed.child_token();
                self.watches.insert(id, cancel.clone());
                self.tasks.spawn(run_watch(id, request, handler, out, cancel, self.stopping.clone()));
            }
            request => {
                self.tasks.spawn(async move {
                    let result = AssertUnwindSafe(handler.call(request)).catch_unwind().await;
                    let body = match result.unwrap_or_else(|_| Err(panicked())) {
                        Ok(value) => ResponseBody::Result(value),
                        Err(error) => ResponseBody::Error(error),
                    };
                    send(&out, id, body).await;
                    None
                });
            }
        }
        Ok(())
    }
}

/// The parser's own text can quote the caller's values, so it is left out.
fn bad_request(method: &str) -> Error {
    if result_schemas().iter().any(|(known, _)| *known == method) || method == "watch" {
        Error::invalid(format!("The parameters for `{method}` do not match its schema."))
    } else {
        Error::new(
            ErrorCode::UnsupportedVersion,
            Stage::Request,
            "The running Frameport service does not know this method. Update Frameport.",
        )
    }
}

fn panicked() -> Error {
    Error::internal("The service hit an unexpected problem with this request. Check its log.")
}

/// False when the client has gone.
async fn send(out: &mpsc::Sender<Vec<u8>>, id: u64, body: ResponseBody) -> bool {
    let line = encode(&ResponseFrame { id, body })
        .or_else(|error| encode(&ResponseFrame { id, body: ResponseBody::Error(error) }));
    match line {
        Ok(line) => out.send(line).await.is_ok(),
        Err(_) => false,
    }
}

async fn run_watch(
    id: u64,
    request: WatchRequest,
    handler: Arc<dyn Handler>,
    out: mpsc::Sender<Vec<u8>>,
    cancel: CancellationToken,
    stopping: CancellationToken,
) -> Option<u64> {
    let events = AssertUnwindSafe(forward_events(id, request, handler, &out)).catch_unwind();
    let last = tokio::select! {
        biased;
        () = stopping.cancelled() => ResponseBody::Error(Error::new(
            ErrorCode::StreamError,
            Stage::Stream,
            "The Frameport service is stopping. Resume from the last cursor.",
        )),
        () = cancel.cancelled() => ResponseBody::End,
        ended = events => match ended.unwrap_or_else(|_| Err(panicked())) {
            Ok(()) => ResponseBody::End,
            Err(error) => ResponseBody::Error(error),
        },
    };
    send(&out, id, last).await;
    Some(id)
}

async fn forward_events(
    id: u64,
    request: WatchRequest,
    handler: Arc<dyn Handler>,
    out: &mpsc::Sender<Vec<u8>>,
) -> Result<()> {
    let (snapshot, mut events) = handler.watch(request).await?;
    let mut next = Some(ResponseBody::Snapshot(snapshot));
    while let Some(body) = next {
        if out.send(encode(&ResponseFrame { id, body })?).await.is_err() {
            return Ok(());
        }
        next = match tokio::time::timeout(HEARTBEAT, events.next()).await {
            Ok(event) => event.transpose()?.map(ResponseBody::Event),
            Err(_) => Some(ResponseBody::Heartbeat),
        };
    }
    Ok(())
}
