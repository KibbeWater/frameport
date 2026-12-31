//! A paired worker reached over QUIC, and the task that keeps it connected.

use crate::{
    discovery::AddressSource,
    node::{ConnectionEvent, Inner, Link, Node, show_address},
    tls::{self, ALPN_PEER, Policy},
    wire::{self, Hello, Reply, Request, Sender},
};
use async_trait::async_trait;
use frameport_core::{
    Digest, Error, JobId, PeerId, Result, Stage,
    job::JobOffer,
    peer::{ArtifactKind, BlobNeed, Caller, Member, WorkerInfo, WorkerJobStatus},
    profile::{DiffReport, ProfileRevision},
    traits::{ByteStream, WorkerEndpoint, unavailable},
};
use futures::{
    StreamExt,
    future::{Either, select},
    stream::BoxStream,
};
use quinn::{Connection, RecvStream};
use rand::Rng;
use serde::de::DeserializeOwned;
use std::{
    pin::pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{
    sync::{Notify, watch},
    task::AbortHandle,
    time::{sleep, timeout},
};

const MAX_HINTS: usize = 8;
/// How long known addresses may try alone before discovered ones join in.
const HEAD_START: Duration = Duration::from_secs(1);

/// `WorkerEndpoint` for a paired device.
///
/// A background task connects and reconnects with growing delays. It tries the
/// last working addresses, then also every discovered device. Calls never wait for
/// a connection. While there is none they fail with the reason.
///
/// The `caller` argument is ignored, because the worker identifies this device
/// by its certificate. Streams returned by `open_artifact` report a lost
/// connection as an I/O error; resume with the number of bytes received.
pub struct RemoteWorker {
    shared: Arc<Shared>,
    manager: AbortHandle,
}

struct Shared {
    internet: AtomicBool,
    needed: AtomicBool,
    requested: AtomicBool,
    node: Arc<Inner>,
    peer: PeerId,
    tls: quinn::ClientConfig,
    discovery: Option<Arc<dyn AddressSource>>,
    /// Most recent first.
    hints: Mutex<Vec<String>>,
    state: watch::Sender<Result<Connection>>,
    wake: Notify,
}

impl Node {
    /// Starts connecting to a paired worker. `addresses` are `host:port` hints,
    /// best first. Dropping the result ends the connection.
    pub fn remote_worker(
        &self,
        peer: PeerId,
        addresses: Vec<String>,
        discovery: Option<Arc<dyn AddressSource>>,
    ) -> Result<RemoteWorker> {
        let policy = Policy::Exactly(peer.clone(), self.0.directory.clone());
        let shared = Arc::new(Shared {
            internet: AtomicBool::new(false),
            needed: AtomicBool::new(false),
            requested: AtomicBool::new(false),
            tls: tls::client_config(&self.0.identity, policy, ALPN_PEER, &self.0.config)?,
            node: self.0.clone(),
            peer,
            discovery,
            hints: Mutex::new(addresses),
            state: watch::channel(Err(unavailable("Still connecting to the other device."))).0,
            wake: Notify::new(),
        });
        let manager = tokio::spawn(keep_connected(shared.clone())).abort_handle();
        Ok(RemoteWorker { shared, manager })
    }
}

impl Drop for RemoteWorker {
    fn drop(&mut self) {
        self.manager.abort();
    }
}

/// A connection in use. Cleans up when it ends or the manager is aborted.
struct Live<'a> {
    shared: &'a Shared,
    connection: Connection,
    error: Option<Error>,
}

impl Drop for Live<'_> {
    fn drop(&mut self) {
        // Closing again would replace the peer's reason for calls still reading it.
        if self.connection.close_reason().is_none() {
            self.connection.close(wire::CLOSE_DONE, b"");
        }
        self.shared.node.untrack(&self.shared.peer, Link::Worker, &self.connection, self.error.take());
    }
}

async fn keep_connected(shared: Arc<Shared>) {
    let config = &shared.node.config;
    let mut delay = config.retry_min;
    let mut reported: Option<Error> = None;
    loop {
        let error = match shared.connect().await {
            Ok(connection) => {
                delay = config.retry_min;
                shared.set_state(Ok(connection.clone()));
                let mut live = Live { shared: &shared, connection, error: None };
                let closed = live.connection.closed().await;
                // After a local revocation the directory knows the better reason.
                let error =
                    shared.node.trust(&shared.peer).err().unwrap_or_else(|| wire::connection_error(&closed));
                shared.set_state(Err(error.clone()));
                live.error = Some(error.clone());
                reported = Some(error.clone());
                error
            }
            Err(e) => {
                shared.set_state(Err(e.clone()));
                e
            }
        };
        if reported.as_ref() != Some(&error) {
            shared.node.report(ConnectionEvent {
                peer_id: shared.peer.clone(),
                link: Link::Worker,
                connected: false,
                address: None,
                error: Some(error.clone()),
            });
            reported = Some(error);
        }
        // Spread out, so two devices that woke together do not keep colliding.
        let wait = delay.mul_f64(rand::rng().random_range(0.5..1.0));
        tokio::select! {
            () = sleep(wait) => delay = (delay * 2).min(config.retry_max),
            () = shared.wake.notified() => delay = config.retry_min,
        }
    }
}

impl Shared {
    fn set_state(&self, state: Result<Connection>) {
        self.state.send_modify(|s| *s = state);
    }

    async fn connect(&self) -> Result<Connection> {
        self.node.trust(&self.peer)?;
        let hints = self.hints.lock().unwrap().clone();
        let known = self.node.dial(&hints, self.tls.clone());
        let others = async {
            if !hints.is_empty() {
                sleep(HEAD_START).await;
            }
            // Discovery names nobody, so each address is tried. The expected
            // key decides, and others are refused before they learn who called.
            let mut found: Vec<_> = self.discovery.iter().flat_map(|d| d.addresses()).collect();
            found.retain(|a| !hints.contains(a));
            self.node.dial(&found, self.tls.clone()).await
        };
        let local = async {
            match select(pin!(known), pin!(others)).await {
                Either::Left((Ok(connection), _)) | Either::Right((Ok(connection), _)) => Ok(connection),
                // The error about the usual address helps more.
                Either::Left((Err(e), others)) => others.await.map_err(|_| e),
                Either::Right((Err(_), known)) => known.await,
            }
        };
        let connection = if self.internet.load(Ordering::Acquire)
            && (self.requested.swap(false, Ordering::AcqRel) || self.needed.load(Ordering::Acquire))
        {
            let internet = async {
                sleep(HEAD_START).await;
                let address = self.node.internet.connect(&self.peer).await?;
                self.node.trust(&self.peer)?;
                self.node.dial(&[address], self.tls.clone()).await
            };
            match select(pin!(local), pin!(internet)).await {
                Either::Left((Ok(c), _)) | Either::Right((Ok(c), _)) => c,
                Either::Left((Err(_), remaining)) => remaining.await?,
                Either::Right((Err(e), remaining)) => remaining.await.map_err(|_| e)?,
            }
        } else {
            local.await?
        };
        timeout(self.node.config.connect_timeout, self.greet(&connection))
            .await
            .unwrap_or_else(|_| Err(unavailable("The other device did not answer in time.")))
            .inspect_err(|_| connection.close(wire::CLOSE_PROTOCOL, b""))?;
        self.node.track(&self.peer, Link::Worker, &connection)?;
        if !self.internet.load(Ordering::Acquire) {
            self.add_hint(show_address(connection.remote_address()));
        }
        Ok(connection)
    }

    async fn greet(&self, connection: &Connection) -> Result<()> {
        let (send, mut recv) = connection.open_bi().await.map_err(|e| wire::connection_error(&e))?;
        let mut send = Sender::new(send);
        send.send(&Hello::new(&self.node.config.protocol), 1024).await?;
        send.finish();
        let hello: Hello = wire::read(&mut recv, 1024).await?;
        wire::negotiate(&self.node.config.protocol, &hello).map(|_| ())
    }

    fn add_hint(&self, address: String) {
        let mut hints = self.hints.lock().unwrap();
        hints.retain(|a| *a != address);
        hints.insert(0, address);
        hints.truncate(MAX_HINTS);
    }
}

impl RemoteWorker {
    pub fn enable_internet(&self, enabled: bool) {
        self.shared.internet.store(enabled, Ordering::Release);
        if !enabled {
            self.shared.requested.store(false, Ordering::Release);
        }
    }

    pub fn request_connection(&self) {
        if !self.is_connected() && self.shared.internet.load(Ordering::Acquire) {
            self.shared.requested.store(true, Ordering::Release);
            self.shared.wake.notify_one();
        }
    }

    pub fn set_pending_jobs(&self, needed: bool) {
        if !self.shared.needed.swap(needed, Ordering::AcqRel)
            && needed
            && self.shared.internet.load(Ordering::Acquire)
        {
            self.shared.wake.notify_one();
        }
    }
    pub fn peer_id(&self) -> &PeerId {
        &self.shared.peer
    }

    pub fn is_connected(&self) -> bool {
        self.shared.state.borrow().is_ok()
    }

    /// Returns once connected. Wrap it in a timeout.
    pub async fn wait_connected(&self) {
        // The sender lives in `self`, so this cannot fail.
        let _ = self.shared.state.subscribe().wait_for(|s| s.is_ok()).await;
    }

    /// Tries again now, for example after wake or a manual address entry.
    /// `address` becomes the first hint.
    pub fn retry_now(&self, address: Option<String>) {
        if let Some(address) = address {
            self.shared.add_hint(address);
        }
        if !self.is_connected() {
            self.shared.wake.notify_one();
        }
    }

    /// Tells the other device which devices this one knows, and learns which
    /// it knows. Works whether or not it renders.
    pub async fn exchange_members(&self, members: Vec<Member>) -> Result<Vec<Member>> {
        self.call(Request::Members { members }).await
    }

    fn max(&self) -> u32 {
        self.shared.node.config.max_message_bytes
    }

    /// Opens a stream and sends the request without ending the stream.
    async fn open(&self, request: &Request) -> Result<(Sender, RecvStream, Result<()>)> {
        let frame = wire::encode(request, self.max())?;
        let connection = self.shared.state.borrow().clone()?;
        let (send, recv) = connection.open_bi().await.map_err(|e| wire::connection_error(&e))?;
        let mut send = Sender::new(send);
        let sent = send.write(frame).await;
        Ok((send, recv, sent))
    }

    async fn call<T: DeserializeOwned>(&self, request: Request) -> Result<T> {
        let (mut send, mut recv, sent) = self.open(&request).await?;
        send.finish();
        self.reply(&mut recv, sent).await
    }

    /// A worker that refuses early stops the upload, so the reply explains a
    /// failed send and takes precedence over it.
    async fn reply<T: DeserializeOwned>(&self, recv: &mut RecvStream, sent: Result<()>) -> Result<T> {
        match wire::read::<Reply<T>>(recv, self.max()).await {
            Ok(reply) => reply,
            Err(e) => Err(sent.err().unwrap_or(e)),
        }
    }
}

#[async_trait]
impl WorkerEndpoint for RemoteWorker {
    async fn info(&self, _: &Caller) -> Result<WorkerInfo> {
        self.call(Request::Info).await
    }

    async fn diff(&self, _: &Caller, revision: &ProfileRevision) -> Result<DiffReport> {
        self.call(Request::Diff { revision: Box::new(revision.clone()) }).await
    }

    async fn missing(&self, _: &Caller, wanted: &[(Digest, u64)]) -> Result<Vec<BlobNeed>> {
        self.call(Request::Missing { wanted: wanted.to_vec() }).await
    }

    async fn put_blob(
        &self,
        _: &Caller,
        digest: &Digest,
        size: u64,
        offset: u64,
        data: ByteStream,
    ) -> Result<()> {
        let request = Request::PutBlob { digest: digest.clone(), size, offset };
        let (mut send, mut recv, mut sent) = self.open(&request).await?;
        if sent.is_ok() {
            // On a local read error `send` drops and resets the stream.
            sent = send.copy(data).await.map_err(|e| Error::from(e).at(Stage::Transfer))?;
        }
        send.finish();
        self.reply(&mut recv, sent).await
    }

    async fn activate(&self, _: &Caller, revision: &ProfileRevision) -> Result<()> {
        self.call(Request::Activate { revision: Box::new(revision.clone()) }).await
    }

    async fn offer(&self, _: &Caller, offer: &JobOffer) -> Result<WorkerJobStatus> {
        self.call(Request::Offer { offer: Box::new(offer.clone()) }).await
    }

    async fn job_status(&self, _: &Caller, job: &JobId, attempt: u32) -> Result<Option<WorkerJobStatus>> {
        self.call(Request::JobStatus { job: job.clone(), attempt }).await
    }

    async fn cancel(&self, _: &Caller, job: &JobId, attempt: u32) -> Result<WorkerJobStatus> {
        self.call(Request::Cancel { job: job.clone(), attempt }).await
    }

    async fn updates(&self, _: &Caller, after: u64) -> Result<BoxStream<'static, Result<WorkerJobStatus>>> {
        let (mut send, mut recv, sent) = self.open(&Request::Updates { after }).await?;
        send.finish();
        self.reply::<()>(&mut recv, sent).await?;
        let max = self.max();
        let updates = futures::stream::unfold(Some(recv), move |recv| async move {
            let mut recv = recv?;
            match wire::read_optional::<Reply<WorkerJobStatus>>(&mut recv, max).await {
                Ok(Some(update)) => Some((update, Some(recv))),
                Ok(None) => None,
                Err(e) => Some((Err(e), None)),
            }
        });
        Ok(updates.boxed())
    }

    async fn open_artifact(
        &self,
        _: &Caller,
        job: &JobId,
        attempt: u32,
        kind: ArtifactKind,
        offset: u64,
    ) -> Result<ByteStream> {
        let request = Request::OpenArtifact { job: job.clone(), attempt, kind, offset };
        let (mut send, mut recv, sent) = self.open(&request).await?;
        send.finish();
        self.reply::<()>(&mut recv, sent).await?;
        Ok(Box::pin(recv))
    }

    async fn acknowledge(&self, _: &Caller, job: &JobId, attempt: u32) -> Result<()> {
        self.call(Request::Acknowledge { job: job.clone(), attempt }).await
    }
}
