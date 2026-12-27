use crate::{
    Layout,
    frame::{FrameReader, ReadError, encode, write_frames},
    platform, protocol,
    server::{HEARTBEAT, WATCH_CANCEL},
    unavailable,
};
use frameport_core::{
    API_VERSION, Error, ErrorCode, Result, Stage,
    api::{Request, RequestFrame, ResponseBody, ResponseFrame, WatchRequest, WatchSnapshot},
    event::Event,
};
use futures::Stream;
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::Value;
use std::{
    collections::HashMap,
    io,
    pin::Pin,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    task::{Context, Poll},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    sync::{mpsc, oneshot},
};
use tokio_util::task::AbortOnDropHandle;

/// A connection with an open watch carries at least a heartbeat this often.
const SILENCE_LIMIT: Duration = HEARTBEAT.saturating_mul(3);
/// Events held for a caller that is not reading its watch. Beyond this the
/// watch fails and can resume from its cursor, so other requests never wait.
const WATCH_BUFFER: usize = 4_096;

/// One connection to the service. Clones share it, and calls and watches run
/// side by side. After a disconnect every call fails with
/// `SERVICE_UNAVAILABLE`; connect again to recover.
#[derive(Clone)]
pub struct Client {
    connection: Arc<Connection>,
}

struct Connection {
    out: mpsc::Sender<Vec<u8>>,
    routes: Arc<Routes>,
    _reader: AbortOnDropHandle<()>,
    _writer: AbortOnDropHandle<()>,
}

impl Client {
    /// Connects to a running service. `SERVICE_UNAVAILABLE` if there is none.
    pub async fn connect(layout: &Layout) -> Result<Self> {
        match platform::connect(&layout.endpoint()).await {
            Ok(stream) => Ok(Self::from_stream(stream)),
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => Err(Error::new(
                ErrorCode::PermissionDenied,
                Stage::Request,
                "The local endpoint belongs to another user. Check FRAMEPORT_HOME.",
            )),
            Err(e) => {
                tracing::debug!(kind = %e.kind(), "no local API service");
                Err(unavailable("The Frameport service is not running."))
            }
        }
    }

    pub(crate) fn from_stream<S: AsyncRead + AsyncWrite + Send + 'static>(stream: S) -> Self {
        let (read, write) = tokio::io::split(stream);
        let (out, frames) = mpsc::channel(256);
        let routes = Arc::new(Routes::default());
        let reader = tokio::spawn(read_responses(read, routes.clone()));
        let writer = tokio::spawn(write_frames(write, frames));
        Self {
            connection: Arc::new(Connection {
                out,
                routes,
                _reader: AbortOnDropHandle::new(reader),
                _writer: AbortOnDropHandle::new(writer),
            }),
        }
    }

    /// `T` is the result type listed on the `Request` variant. Has no timeout
    /// of its own. Dropping the future does not undo the request.
    pub async fn call<T: DeserializeOwned>(&self, request: Request) -> Result<T> {
        if matches!(request, Request::Watch(_)) {
            return Err(Error::invalid("Use a watch stream for this request."));
        }
        let (reply, response) = oneshot::channel();
        self.connection.send(request, Route::Call(reply)).await?;
        let value = response.await.unwrap_or_else(|_| Err(lost()))?;
        serde_json::from_value(value).map_err(|_| unreadable())
    }

    /// Returns once the snapshot arrives. Dropping the stream detaches the
    /// observer and leaves its jobs running.
    pub async fn watch(&self, request: WatchRequest) -> Result<(WatchSnapshot, WatchStream)> {
        let (reply, snapshot) = oneshot::channel();
        // One slot is kept free for the final error.
        let (events, receiver) = mpsc::channel(WATCH_BUFFER + 1);
        let route = Route::Watch { snapshot: Some(reply), events };
        let id = self.connection.send(Request::Watch(request), route).await?;
        // Built before waiting, so giving up on the snapshot also cancels.
        let stream = WatchStream { id, events: receiver, connection: self.connection.clone() };
        let snapshot = snapshot.await.unwrap_or_else(|_| Err(lost()))?;
        Ok((snapshot, stream))
    }

    pub fn is_connected(&self) -> bool {
        self.connection.routes.lock().closed.is_none()
    }

    #[cfg(test)]
    pub(crate) fn connection_is_watching(&self) -> bool {
        self.connection.routes.is_streaming()
    }
}

impl Connection {
    async fn send(&self, request: Request, route: Route) -> Result<u64> {
        let id = self.routes.add(route)?;
        let sent = match encode(&RequestFrame { api_version: API_VERSION, id, request }) {
            Ok(line) => self.out.send(line).await.map_err(|_| lost()),
            Err(error) => Err(error),
        };
        if sent.is_err() {
            self.routes.lock().open.remove(&id);
        }
        sent.map(|()| id)
    }
}

/// Events after the snapshot. A lost connection ends it with `STREAM_ERROR`.
pub struct WatchStream {
    id: u64,
    events: mpsc::Receiver<Result<Event>>,
    connection: Arc<Connection>,
}

impl WatchStream {
    /// `None` once every target is finished. Cancel safe.
    pub async fn next(&mut self) -> Option<Result<Event>> {
        self.events.recv().await
    }
}

impl Stream for WatchStream {
    type Item = Result<Event>;
    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.events.poll_recv(cx)
    }
}

impl Drop for WatchStream {
    fn drop(&mut self) {
        if self.connection.routes.lock().open.remove(&self.id).is_some() {
            let cancel = serde_json::json!({
                "api_version": API_VERSION, "id": self.id, "method": WATCH_CANCEL,
            });
            if let Ok(line) = encode(&cancel) {
                let _ = self.connection.out.try_send(line);
            }
        }
    }
}

enum Route {
    Call(oneshot::Sender<Result<Value>>),
    Watch {
        /// Taken when the snapshot arrives.
        snapshot: Option<oneshot::Sender<Result<WatchSnapshot>>>,
        events: mpsc::Sender<Result<Event>>,
    },
}

impl Route {
    fn fail(self, error: Error) {
        match self {
            Self::Call(reply) => drop(reply.send(Err(error))),
            Self::Watch { snapshot: Some(reply), .. } => drop(reply.send(Err(error))),
            Self::Watch { snapshot: None, events } => drop(events.try_send(Err(error))),
        }
    }
}

/// Where each response goes, by request id.
#[derive(Default)]
struct Routes(Mutex<Table>);

#[derive(Default)]
struct Table {
    last_id: u64,
    open: HashMap<u64, Route>,
    closed: Option<Error>,
}

impl Routes {
    fn lock(&self) -> MutexGuard<'_, Table> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn add(&self, route: Route) -> Result<u64> {
        let mut table = self.lock();
        if let Some(error) = &table.closed {
            return Err(error.clone());
        }
        // Zero is reserved for errors about the connection itself.
        table.last_id += 1;
        let id = table.last_id;
        table.open.insert(id, route);
        Ok(id)
    }

    fn close(&self, error: Error) {
        let mut table = self.lock();
        for (_, route) in table.open.drain() {
            let streaming = matches!(route, Route::Watch { snapshot: None, .. });
            if streaming && error.code == ErrorCode::ServiceUnavailable {
                route.fail(Error::new(
                    ErrorCode::StreamError,
                    Stage::Stream,
                    "The connection to the Frameport service was lost. Resume from the last cursor.",
                ));
            } else {
                route.fail(error.clone());
            }
        }
        table.closed = Some(error);
    }

    fn is_streaming(&self) -> bool {
        self.lock().open.values().any(|r| matches!(r, Route::Watch { snapshot: None, .. }))
    }

    /// An error means the connection is unusable.
    fn deliver(&self, line: &[u8]) -> Result<()> {
        #[derive(Deserialize)]
        struct Id {
            id: u64,
        }
        let (id, body) = match serde_json::from_slice::<ResponseFrame>(line) {
            Ok(frame) => (frame.id, frame.body),
            // Newer services may add shapes this client cannot read. Only the
            // request that asked for one fails.
            Err(_) => match serde_json::from_slice::<Id>(line) {
                Ok(Id { id }) => (id, ResponseBody::Error(unreadable())),
                Err(_) => return Err(unreadable()),
            },
        };
        if id == 0 {
            return match body {
                ResponseBody::Error(error) => Err(error),
                _ => Err(unreadable()),
            };
        }
        let mut table = self.lock();
        // Missing when the caller has already given up.
        let Some(route) = table.open.remove(&id) else { return Ok(()) };
        if let Some(route) = route.receive(body) {
            table.open.insert(id, route);
        }
        Ok(())
    }
}

impl Route {
    /// Returns the route if more responses can follow.
    fn receive(self, body: ResponseBody) -> Option<Self> {
        match (self, body) {
            (route, ResponseBody::Error(error)) => {
                route.fail(error);
                None
            }
            (Self::Call(reply), ResponseBody::Result(value)) => {
                let _ = reply.send(Ok(value));
                None
            }
            (Self::Watch { snapshot: Some(reply), events }, ResponseBody::Snapshot(snapshot)) => {
                let _ = reply.send(Ok(snapshot));
                Some(Self::Watch { snapshot: None, events })
            }
            (route @ Self::Watch { .. }, ResponseBody::Heartbeat) => Some(route),
            (Self::Watch { snapshot: None, events }, ResponseBody::Event(event)) => {
                if events.capacity() > 1 {
                    let _ = events.try_send(Ok(event));
                    return Some(Self::Watch { snapshot: None, events });
                }
                Self::Watch { snapshot: None, events }.fail(Error::new(
                    ErrorCode::StreamError,
                    Stage::Stream,
                    "This watch fell too far behind. Resume from the last cursor.",
                ));
                None
            }
            (Self::Watch { snapshot: None, .. }, ResponseBody::End) => None,
            (route, _) => {
                route.fail(unreadable());
                None
            }
        }
    }
}

async fn read_responses(stream: impl AsyncRead + Unpin, routes: Arc<Routes>) {
    let mut reader = FrameReader::new(stream);
    let error = loop {
        match tokio::time::timeout(SILENCE_LIMIT, reader.next()).await {
            Ok(Ok(Some(line))) => {
                if let Err(error) = routes.deliver(&line) {
                    break error;
                }
            }
            Ok(Ok(None) | Err(ReadError::Io(_))) => break lost(),
            Ok(Err(ReadError::TooLong)) => break unreadable(),
            Err(_) if routes.is_streaming() => {
                break unavailable("The Frameport service stopped responding.");
            }
            // A long call is allowed to be silent.
            Err(_) => {}
        }
    };
    routes.close(error);
}

fn lost() -> Error {
    unavailable("The connection to the Frameport service was lost. The request may still have completed.")
}

fn unreadable() -> Error {
    protocol("The service sent a response this client cannot read. Use matching Frameport versions.")
}
