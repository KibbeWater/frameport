//! Two real endpoints on loopback.

use crate::{
    node::{Handshakes, Inner},
    tls::{self, ALPN_PAIR, ALPN_PEER, Policy},
    wire::{self, Hello, Sender},
    *,
};
use async_trait::async_trait;
use frameport_core::{
    Digest, Error, ErrorCode, JobId, PeerId, Result, Stage,
    job::{JobOffer, JobState, Progress},
    peer::{ArtifactKind, BlobNeed, Caller, Permissions, Roles, WorkerInfo, WorkerJobStatus},
    profile::{DiffReport, ProfileRevision},
    traits::{ByteStream, WorkerEndpoint},
};
use futures::{FutureExt, StreamExt, stream::BoxStream};
use std::{
    collections::{HashMap, HashSet},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering::SeqCst},
    },
    task::{Context, Poll},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, ReadBuf},
    sync::{broadcast, mpsc},
    time::timeout,
};
use tokio_stream::wrappers::UnboundedReceiverStream;

#[derive(Default)]
struct Directory(Mutex<HashMap<PeerId, PeerStatus>>);

impl Directory {
    fn set(&self, peer: &PeerId, status: PeerStatus) {
        self.0.lock().unwrap().insert(peer.clone(), status);
    }
}

impl PeerDirectory for Directory {
    fn status(&self, peer: &PeerId) -> PeerStatus {
        self.0.lock().unwrap().get(peer).copied().unwrap_or(PeerStatus::Unknown)
    }
}

/// Records callers and staged bytes, and serves one artifact.
#[derive(Default)]
struct FakeWorker {
    callers: Mutex<Vec<Caller>>,
    blobs: Mutex<HashMap<Digest, Vec<u8>>>,
    artifact: Vec<u8>,
    reject_blobs: bool,
    updates: Mutex<Vec<mpsc::UnboundedSender<Result<WorkerJobStatus>>>>,
}

fn status(seq: u64) -> WorkerJobStatus {
    WorkerJobStatus {
        seq,
        job_id: "job_1".into(),
        attempt: 1,
        state: JobState::Rendering,
        progress: Progress { render_fps: Some(59.94), ..Progress::default() },
        error: None,
        result: None,
    }
}

fn unused<T>() -> Result<T> {
    Err(Error::internal("not used in this test"))
}

#[async_trait]
impl WorkerEndpoint for FakeWorker {
    async fn info(&self, caller: &Caller) -> Result<WorkerInfo> {
        self.callers.lock().unwrap().push(caller.clone());
        Ok(WorkerInfo {
            app_version: "0.0.0".into(),
            protocol_min: 1,
            protocol_max: 1,
            platform: "test".into(),
            renderers: vec![],
            free_bytes: 1,
            accepting_jobs: true,
            unavailable_reason: None,
            permissions: Permissions::default(),
        })
    }
    async fn diff(&self, _: &Caller, _: &ProfileRevision) -> Result<DiffReport> {
        unused()
    }
    async fn missing(&self, _: &Caller, wanted: &[(Digest, u64)]) -> Result<Vec<BlobNeed>> {
        let blobs = self.blobs.lock().unwrap();
        Ok(wanted
            .iter()
            .map(|(d, size)| (d, *size, blobs.get(d).map_or(0, |b| b.len() as u64)))
            .filter(|(_, size, have)| have < size)
            .map(|(digest, _, have)| BlobNeed { digest: digest.clone(), have })
            .collect())
    }
    async fn put_blob(
        &self,
        _: &Caller,
        digest: &Digest,
        size: u64,
        offset: u64,
        mut data: ByteStream,
    ) -> Result<()> {
        if self.reject_blobs {
            return Err(Error::new(ErrorCode::InsufficientDisk, Stage::Transfer, "The disk is full."));
        }
        let mut buf = vec![0; 8192];
        loop {
            let n = data.read(&mut buf).await?;
            let mut blobs = self.blobs.lock().unwrap();
            let blob = blobs.entry(digest.clone()).or_default();
            if n == 0 {
                let whole = blob.len() as u64 == size && Digest::of(blob) == *digest;
                return if whole { Ok(()) } else { Err(Error::invalid("incomplete")) };
            }
            assert!(blob.len() as u64 >= offset, "gap in the staged object");
            blob.extend_from_slice(&buf[..n]);
        }
    }
    async fn activate(&self, _: &Caller, _: &ProfileRevision) -> Result<()> {
        unused()
    }
    async fn offer(&self, _: &Caller, _: &JobOffer) -> Result<WorkerJobStatus> {
        unused()
    }
    async fn job_status(&self, _: &Caller, _: &JobId, attempt: u32) -> Result<Option<WorkerJobStatus>> {
        Ok((attempt == 1).then(|| status(7)))
    }
    async fn cancel(&self, _: &Caller, job: &JobId, _: u32) -> Result<WorkerJobStatus> {
        Err(Error::not_found(job))
    }
    async fn updates(&self, _: &Caller, after: u64) -> Result<BoxStream<'static, Result<WorkerJobStatus>>> {
        let (tx, rx) = mpsc::unbounded_channel();
        tx.send(Ok(status(after + 1))).unwrap();
        self.updates.lock().unwrap().push(tx);
        Ok(UnboundedReceiverStream::new(rx).boxed())
    }
    async fn open_artifact(
        &self,
        _: &Caller,
        _: &JobId,
        _: u32,
        _: ArtifactKind,
        offset: u64,
    ) -> Result<ByteStream> {
        Ok(Box::pin(std::io::Cursor::new(self.artifact[offset as usize..].to_vec())))
    }
    async fn acknowledge(&self, _: &Caller, _: &JobId, _: u32) -> Result<()> {
        Ok(())
    }
}

/// Yields `head`, then waits forever.
struct Stalled(std::io::Cursor<Vec<u8>>);

impl AsyncRead for Stalled {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        if self.0.position() == self.0.get_ref().len() as u64 {
            return Poll::Pending;
        }
        Pin::new(&mut self.0).poll_read(cx, buf)
    }
}

struct Device {
    node: Node,
    directory: Arc<Directory>,
    identity: Identity,
}

fn config() -> NodeConfig {
    NodeConfig {
        listen: (Ipv4Addr::LOCALHOST, 0).into(),
        retry_min: Duration::from_millis(20),
        retry_max: Duration::from_millis(100),
        connect_timeout: Duration::from_secs(2),
        ..NodeConfig::default()
    }
}

fn device_with(identity: Identity, config: NodeConfig) -> Device {
    let directory = Arc::new(Directory::default());
    let node = Node::bind(identity.clone(), directory.clone(), config).unwrap();
    Device { node, directory, identity }
}

fn device() -> Device {
    device_with(Identity::generate().unwrap(), config())
}

impl Device {
    fn trust(&self, other: &Device) {
        self.directory.set(other.node.peer_id(), PeerStatus::Trusted);
    }
    fn address(&self) -> String {
        self.node.addresses().unwrap().remove(0)
    }
    fn worker(&self, other: &Device) -> RemoteWorker {
        self.node.remote_worker(other.node.peer_id().clone(), vec![other.address()], None).unwrap()
    }
}

/// A controller and a worker that trust each other.
fn paired(worker: FakeWorker) -> (Device, Device, Arc<FakeWorker>) {
    let (controller, server) = (device(), device());
    controller.trust(&server);
    server.trust(&controller);
    let worker = Arc::new(worker);
    server.node.serve(Some(worker.clone()));
    (controller, server, worker)
}

async fn soon<T>(f: impl Future<Output = T>) -> T {
    timeout(Duration::from_secs(10), f).await.expect("took too long")
}

async fn next_error(events: &mut broadcast::Receiver<ConnectionEvent>) -> Error {
    soon(async {
        loop {
            if let Some(e) = events.recv().await.unwrap().error {
                return e;
            }
        }
    })
    .await
}

fn card(name: &str, worker: bool) -> DeviceCard {
    DeviceCard { name: name.into(), roles: Roles { controller: !worker, worker } }
}

/// Stores nothing, for tests that only need the result.
async fn kept(peer: PairedPeer) -> Result<PairedPeer> {
    Ok(peer)
}

#[tokio::test]
async fn internet_pairing_requires_the_introduced_identity_even_with_the_code() {
    let (listener, caller, other) = (device(), device(), device());
    let invitation = "af".repeat(16);
    let pending = listener.node.listen_for(card("Worker", true), Some(invitation.clone())).unwrap();
    let code = pending.code.clone();
    let address = listener.address();
    assert!(!listener.node.0.pairing.expect("gone", other.node.peer_id().clone()));
    assert!(listener.node.0.pairing.expect(&invitation, caller.node.peer_id().clone()));
    let waiting = tokio::spawn(pending.wait(kept));
    for _ in 0..3 {
        assert!(
            soon(other.node.pair_connect(&address, &code, &card("Unrelated", false), kept)).await.is_err()
        );
    }
    soon(caller.node.pair_connect(&address, &code, &card("Controller", false), kept)).await.unwrap();
    assert_eq!(&soon(waiting).await.unwrap().unwrap().id, caller.node.peer_id());
    assert!(listener.node.0.pairing.invitation().is_none());
}

#[tokio::test]
async fn loopback_test_identity_cannot_contact_a_coordinator() {
    let d = device();
    d.node.configure_internet("invalid.example", Default::default());
    assert!(d.node.internet_listen(card("Worker", true)).await.is_err());
    assert!(d.node.0.pairing.invitation().is_none());
}

fn wrong(code: &str) -> String {
    let first = if code.starts_with('0') { '1' } else { '0' };
    format!("{first}{}", &code[1..])
}

const LOCAL: Caller = Caller::Local;

#[tokio::test]
async fn pairing_gives_both_sides_the_other_identity() {
    let (a, b) = (device(), device());
    let pending = b.node.pair_listen(card("Studio\u{202e} PC\n", true)).unwrap();
    let (code, address) = (pending.code.replace('-', " "), pending.addresses[0].clone());
    let waiting = tokio::spawn(pending.wait(kept));
    let seen_by_a = soon(a.node.pair_connect(&address, &code, &card("Laptop", false), kept)).await.unwrap();
    let seen_by_b = soon(waiting).await.unwrap().unwrap();
    assert_eq!(seen_by_a.id, *b.node.peer_id());
    assert_eq!((seen_by_a.name.as_str(), seen_by_a.roles.worker), ("Studio PC", true));
    assert_eq!(seen_by_b.id, *a.node.peer_id());
    assert_eq!((seen_by_b.name.as_str(), seen_by_b.roles.worker), ("Laptop", false));
    // Both listen on the port they dial from, so the address is reusable.
    assert_eq!(seen_by_b.address, a.address());

    // The code worked once.
    let e = soon(a.node.pair_connect(&address, &code, &card("Laptop", false), kept)).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::PairingFailed);
}

/// Slow enough for the other side to run ahead if nothing holds it back.
async fn stored(peer: PairedPeer, done: &AtomicBool) -> Result<PairedPeer> {
    tokio::time::sleep(Duration::from_millis(200)).await;
    done.store(true, SeqCst);
    Ok(peer)
}

#[tokio::test]
async fn both_sides_wait_until_the_other_one_stored_the_pairing() {
    let (a, b) = (device(), device());
    let pending = b.node.pair_listen(card("PC", true)).unwrap();
    let (code, address) = (pending.code.clone(), pending.addresses[0].clone());
    let (by_a, by_b) = (AtomicBool::new(false), AtomicBool::new(false));
    let listen = async {
        pending.wait(|peer| stored(peer, &by_b)).await.unwrap();
        assert!(by_a.load(SeqCst), "the listening device must not call yet");
    };
    let connect = async {
        let store = |peer| {
            assert!(by_b.load(SeqCst), "the connecting device must not call yet");
            stored(peer, &by_a)
        };
        a.node.pair_connect(&address, &code, &card("Laptop", false), store).await.unwrap();
    };
    soon(async { tokio::join!(listen, connect) }).await;
}

#[tokio::test]
async fn a_pairing_that_cannot_be_saved_fails_on_both_sides() {
    let (a, b) = (device(), device());
    let pending = b.node.pair_listen(card("PC", true)).unwrap();
    let (code, address) = (pending.code.clone(), pending.addresses[0].clone());
    let full = || Error::new(ErrorCode::InsufficientDisk, Stage::Preflight, "The disk is full.");
    let listen = pending.wait(|_| async { Err::<(), _>(full()) });
    let laptop = card("Laptop", false);
    let connect = a.node.pair_connect(&address, &code, &laptop, kept);
    let (listened, connected) = soon(async { tokio::join!(listen, connect) }).await;
    assert_eq!(listened.unwrap_err(), full());
    let e = connected.unwrap_err();
    assert_eq!(e.code, ErrorCode::PairingFailed);
    assert!(e.message.contains("could not save"), "{}", e.message);
}

#[tokio::test]
async fn three_wrong_codes_end_the_session() {
    let (a, b) = (device(), device());
    let pending = b.node.pair_listen(card("PC", true)).unwrap();
    let (code, address) = (pending.code.clone(), pending.addresses[0].clone());
    let waiting = tokio::spawn(pending.wait(kept));
    for left in ["2 attempts", "One attempt", "new code"] {
        let e = soon(a.node.pair_connect(&address, &wrong(&code), &card("Laptop", false), kept))
            .await
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::PairingFailed);
        assert!(e.message.contains(left), "{}", e.message);
    }
    assert_eq!(soon(waiting).await.unwrap().unwrap_err().code, ErrorCode::PairingFailed);
    let e = soon(a.node.pair_connect(&address, &code, &card("Laptop", false), kept)).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::PairingFailed);
}

#[tokio::test]
async fn abandoned_guesses_count() {
    let (a, b) = (device(), device());
    let pending = b.node.pair_listen(card("PC", true)).unwrap();
    let address: SocketAddr = pending.addresses[0].parse().unwrap();
    let waiting = tokio::spawn(pending.wait(kept));
    for _ in 0..3 {
        let tls = tls::client_config(&a.identity, Policy::AnyKey, ALPN_PAIR, &config()).unwrap();
        let connection = a.node.0.endpoint.connect_with(tls, address, "x.invalid").unwrap().await.unwrap();
        let (send, mut recv) = connection.open_bi().await.unwrap();
        let mut send = Sender::new(send);
        send.send(&Hello::new(&config().protocol), 1024).await.unwrap();
        let share = spake2::Spake2::<spake2::Ed25519Group>::start_a(
            &spake2::Password::new("00000000"),
            &spake2::Identity::new(b""),
            &spake2::Identity::new(b""),
        )
        .1;
        send.send(&share, 1024).await.unwrap();
        wire::read::<Hello>(&mut recv, 1024).await.unwrap();
        wire::read::<wire::Reply<Vec<u8>>>(&mut recv, 1024).await.unwrap().unwrap();
        connection.close(0u32.into(), b"");
    }
    assert_eq!(soon(waiting).await.unwrap().unwrap_err().code, ErrorCode::PairingFailed);
}

#[tokio::test(start_paused = true)]
async fn code_expires_and_can_be_cancelled() {
    let b = device();
    let pending = b.node.pair_listen(card("PC", true)).unwrap();
    let started = tokio::time::Instant::now();
    let e = pending.wait(kept).await.unwrap_err();
    assert!(e.message.contains("expired"));
    assert_eq!(started.elapsed().as_secs(), 120);

    let pending = b.node.pair_listen(card("PC", true)).unwrap();
    b.node.pair_cancel();
    assert_eq!(pending.wait(kept).await.unwrap_err().code, ErrorCode::Cancelled);

    let first = b.node.pair_listen(card("PC", true)).unwrap();
    let second = b.node.pair_listen(card("PC", true)).unwrap();
    // Dropping the replaced code leaves the new one alone.
    assert_eq!(first.wait(kept).await.unwrap_err().code, ErrorCode::Cancelled);
    assert!(b.node.0.pairing.is_open());
    drop(second);
    assert!(!b.node.0.pairing.is_open());
}

/// Terminates TLS on both sides and forwards every pairing byte unchanged.
async fn relay(relay: Arc<Inner>, listener: quinn::Endpoint, target: SocketAddr) {
    let left = listener.accept().await.unwrap().await.unwrap();
    let tls = tls::client_config(&relay.identity, Policy::AnyKey, ALPN_PAIR, &config()).unwrap();
    let right = relay.endpoint.connect_with(tls, target, "x.invalid").unwrap().await.unwrap();
    let (mut left_send, mut left_recv) = left.accept_bi().await.unwrap();
    let (mut right_send, mut right_recv) = right.open_bi().await.unwrap();
    let forward = async {
        let _ = tokio::io::copy(&mut left_recv, &mut right_send).await;
        let _ = right_send.finish();
    };
    let back = async {
        let _ = tokio::io::copy(&mut right_recv, &mut left_send).await;
        let _ = left_send.finish();
    };
    tokio::join!(forward, back);
    left.closed().await;
}

#[tokio::test]
async fn relay_with_the_right_code_fails() {
    let (a, b, mallory) = (device(), device(), device());
    let pending = b.node.pair_listen(card("PC", true)).unwrap();
    let (code, target) = (pending.code.clone(), pending.addresses[0].parse().unwrap());
    let mut waiting = tokio::spawn(pending.wait(kept));
    let server = tls::server_config(&mallory.identity, Policy::AnyKey, &[ALPN_PAIR], &config()).unwrap();
    let listener = quinn::Endpoint::server(server, (Ipv4Addr::LOCALHOST, 0).into()).unwrap();
    let address = listener.local_addr().unwrap().to_string();
    tokio::spawn(relay(mallory.node.0.clone(), listener, target));

    let e = soon(a.node.pair_connect(&address, &code, &card("Laptop", false), kept)).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::PairingFailed);
    assert!(e.message.contains("The code is wrong"), "{}", e.message);
    assert!(timeout(Duration::from_millis(50), &mut waiting).await.is_err(), "listener must not pair");

    // The honest device can still pair directly.
    soon(a.node.pair_connect(&target.to_string(), &code, &card("Laptop", false), kept)).await.unwrap();
    assert_eq!(soon(waiting).await.unwrap().unwrap().id, *a.node.peer_id());
}

#[tokio::test]
async fn pairing_needs_a_shown_code() {
    let (a, b) = (device(), device());
    let e =
        soon(a.node.pair_connect(&b.address(), "1234-5678", &card("Laptop", false), kept)).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::PairingFailed);
    assert!(e.message.contains("not showing"), "{}", e.message);
    let e = a.node.pair_connect(&b.address(), "12", &card("Laptop", false), kept).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidInput);
    let _pending = a.node.pair_listen(card("Laptop", false)).unwrap();
    let e =
        soon(a.node.pair_connect(&a.address(), "1234-5678", &card("Laptop", false), kept)).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidInput);
}

#[tokio::test]
async fn calls_carry_the_certificate_identity() {
    let (a, b, worker) = paired(FakeWorker::default());
    let remote = a.worker(&b);
    soon(remote.wait_connected()).await;
    // Whatever the client claims, the worker sees the key's ID.
    remote.info(&Caller::Peer("peer_someone_else".into())).await.unwrap();
    assert_eq!(*worker.callers.lock().unwrap(), [Caller::Peer(a.node.peer_id().clone())]);

    assert_eq!(remote.job_status(&LOCAL, &"job_1".into(), 1).await.unwrap(), Some(status(7)));
    assert_eq!(remote.job_status(&LOCAL, &"job_1".into(), 2).await.unwrap(), None);
    let e = remote.cancel(&LOCAL, &"job_9".into(), 1).await.unwrap_err();
    assert_eq!(e, Error::not_found("job_9"));

    b.node.serve(None);
    assert_eq!(remote.info(&LOCAL).await.unwrap_err().code, ErrorCode::WorkerUnavailable);
}

#[tokio::test]
async fn updates_stream_until_the_connection_drops() {
    let (a, b, worker) = paired(FakeWorker::default());
    let remote = a.worker(&b);
    soon(remote.wait_connected()).await;
    let mut updates = remote.updates(&LOCAL, 4).await.unwrap();
    assert_eq!(soon(updates.next()).await.unwrap().unwrap(), status(5));
    let live = worker.updates.lock().unwrap()[0].clone();
    live.send(Ok(status(6))).unwrap();
    assert_eq!(soon(updates.next()).await.unwrap().unwrap().seq, 6);
    // The worker's side ends when the controller stops listening.
    drop(updates);
    soon(live.closed()).await;

    let mut updates = remote.updates(&LOCAL, 6).await.unwrap();
    soon(updates.next()).await.unwrap().unwrap();
    b.node.shutdown().await;
    assert_eq!(soon(updates.next()).await.unwrap().unwrap_err().code, ErrorCode::WorkerUnavailable);
    assert!(soon(updates.next()).await.is_none());
}

#[tokio::test]
async fn unknown_peer_is_rejected() {
    let (a, b) = (device(), device());
    a.trust(&b);
    b.node.serve(Some(Arc::new(FakeWorker::default())));
    let mut events = a.node.events();
    let remote = a.worker(&b);
    assert_eq!(next_error(&mut events).await.code, ErrorCode::PermissionDenied);
    assert_eq!(remote.info(&LOCAL).await.unwrap_err().code, ErrorCode::PermissionDenied);
    drop(remote);

    // Showing a code opens the handshake to strangers, but nothing more.
    let _pending = b.node.pair_listen(card("PC", true)).unwrap();
    let mut events = a.node.events();
    let _remote = a.worker(&b);
    assert_eq!(next_error(&mut events).await.code, ErrorCode::PermissionDenied);
    assert!(!b.node.is_connected(a.node.peer_id()));
}

#[tokio::test]
async fn another_device_at_the_address_is_refused() {
    let (a, b, _worker) = paired(FakeWorker::default());
    let expected = device();
    a.trust(&expected);
    let mut events = a.node.events();
    let _remote = a.node.remote_worker(expected.node.peer_id().clone(), vec![b.address()], None).unwrap();
    let e = next_error(&mut events).await;
    assert_eq!(e.code, ErrorCode::WorkerUnavailable);
    assert!(e.message.contains("different device"), "{}", e.message);
}

#[tokio::test]
async fn revocation_closes_the_connection_and_blocks_the_next() {
    let (a, b, _worker) = paired(FakeWorker::default());
    let remote = a.worker(&b);
    soon(remote.wait_connected()).await;
    remote.info(&LOCAL).await.unwrap();
    let mut updates = remote.updates(&LOCAL, 0).await.unwrap();
    soon(updates.next()).await.unwrap().unwrap();
    let mut events = a.node.events();

    b.directory.set(a.node.peer_id(), PeerStatus::Revoked);
    b.node.revoke(a.node.peer_id());
    assert_eq!(soon(updates.next()).await.unwrap().unwrap_err().code, ErrorCode::PeerRevoked);
    assert_eq!(next_error(&mut events).await.code, ErrorCode::PeerRevoked);
    // Several reconnect attempts later it is still out.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let e = remote.info(&LOCAL).await.unwrap_err();
    assert_eq!((e.code, e.retryable), (ErrorCode::PeerRevoked, false));
    assert!(!b.node.is_connected(a.node.peer_id()));
}

#[tokio::test]
async fn the_controller_can_revoke_a_worker() {
    let (a, b, _worker) = paired(FakeWorker::default());
    let remote = a.worker(&b);
    soon(remote.wait_connected()).await;
    let mut events = a.node.events();
    a.directory.set(b.node.peer_id(), PeerStatus::Revoked);
    a.node.revoke(b.node.peer_id());
    assert_eq!(next_error(&mut events).await.code, ErrorCode::PeerRevoked);
    assert_eq!(remote.info(&LOCAL).await.unwrap_err().code, ErrorCode::PeerRevoked);
}

fn sample(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i * 31 % 251) as u8).collect()
}

#[tokio::test]
async fn dropped_upload_resumes() {
    let (a, b, worker) = paired(FakeWorker::default());
    let remote = a.worker(&b);
    soon(remote.wait_connected()).await;
    let blob = sample(3_000_000);
    let (digest, size) = (Digest::of(&blob), blob.len() as u64);
    let source: ByteStream = Box::pin(Stalled(std::io::Cursor::new(blob[..1_000_000].to_vec())));
    let cut = async {
        // Wait until the first part is staged, then break the connection.
        while worker.blobs.lock().unwrap().get(&digest).map_or(0, Vec::len) < 1_000_000 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        b.node.revoke(a.node.peer_id());
    };
    let (sent, ()) =
        soon(async { tokio::join!(remote.put_blob(&LOCAL, &digest, size, 0, source), cut) }).await;
    assert!(sent.is_err());

    soon(remote.wait_connected()).await;
    let need = remote.missing(&LOCAL, &[(digest.clone(), size)]).await.unwrap();
    assert_eq!(need, [BlobNeed { digest: digest.clone(), have: 1_000_000 }]);
    let rest: ByteStream = Box::pin(std::io::Cursor::new(blob[1_000_000..].to_vec()));
    soon(remote.put_blob(&LOCAL, &digest, size, 1_000_000, rest)).await.unwrap();
    assert!(remote.missing(&LOCAL, &[(digest, size)]).await.unwrap().is_empty());
}

#[tokio::test]
async fn cancelled_upload_is_not_a_clean_end() {
    let (a, b, worker) = paired(FakeWorker::default());
    let remote = a.worker(&b);
    soon(remote.wait_connected()).await;
    let digest = Digest::of(b"whole");
    let source: ByteStream = Box::pin(Stalled(std::io::Cursor::new(b"who".to_vec())));
    let put = remote.put_blob(&LOCAL, &digest, 5, 0, source);
    assert!(timeout(Duration::from_millis(200), put).await.is_err());
    // The prefix may be kept. It must not have been treated as the whole file.
    assert!(worker.blobs.lock().unwrap().get(&digest).is_none_or(|b| b.len() <= 3));
    remote.info(&LOCAL).await.unwrap();
}

#[tokio::test]
async fn early_refusal_stops_the_upload() {
    let (a, b, _worker) = paired(FakeWorker { reject_blobs: true, ..FakeWorker::default() });
    let remote = a.worker(&b);
    soon(remote.wait_connected()).await;
    let blob = sample(20_000_000);
    let data: ByteStream = Box::pin(std::io::Cursor::new(blob));
    let digest = Digest::of(b"x");
    let e = soon(remote.put_blob(&LOCAL, &digest, 20_000_000, 0, data)).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::InsufficientDisk);
    let data: ByteStream = Box::pin(tokio::io::empty());
    let e = soon(remote.put_blob(&LOCAL, &digest, 5, 6, data)).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidInput);
}

#[tokio::test]
async fn dropped_download_resumes() {
    let video = sample(8_000_000);
    let (a, b, _worker) = paired(FakeWorker { artifact: video.clone(), ..FakeWorker::default() });
    let remote = a.worker(&b);
    soon(remote.wait_connected()).await;
    let job: JobId = "job_1".into();
    let mut stream = remote.open_artifact(&LOCAL, &job, 1, ArtifactKind::Video, 0).await.unwrap();
    let mut got = vec![0; 100_000];
    stream.read_exact(&mut got).await.unwrap();
    // Flow control keeps the rest on the worker, so the cut is visible here.
    b.node.revoke(a.node.peer_id());
    let mut tail = Vec::new();
    assert!(soon(stream.read_to_end(&mut tail)).await.is_err());
    got.extend(tail);
    assert!(got.len() < video.len());

    soon(remote.wait_connected()).await;
    let offset = got.len() as u64;
    let mut stream = remote.open_artifact(&LOCAL, &job, 1, ArtifactKind::Video, offset).await.unwrap();
    soon(stream.read_to_end(&mut got)).await.unwrap();
    assert!(got == video);
}

struct Moved(Mutex<Vec<String>>);

impl AddressSource for Moved {
    fn addresses(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }
}

#[tokio::test]
async fn reconnects_after_the_worker_moved() {
    let (a, b, worker) = paired(FakeWorker::default());
    let (old, bystander) = (b.address(), device());
    let found = Arc::new(Moved(Mutex::new(vec![bystander.address()])));
    let remote =
        a.node.remote_worker(b.node.peer_id().clone(), vec![b.address()], Some(found.clone())).unwrap();
    soon(remote.wait_connected()).await;
    let mut events = a.node.events();
    b.node.shutdown().await;
    assert_eq!(next_error(&mut events).await.code, ErrorCode::WorkerUnavailable);

    let moved = device_with(b.identity.clone(), config());
    assert_ne!(moved.address(), old);
    moved.trust(&a);
    moved.node.serve(Some(worker));
    found.0.lock().unwrap().push(moved.address());
    soon(remote.wait_connected()).await;
    remote.info(&LOCAL).await.unwrap();
    let event = soon(async {
        loop {
            let e = events.recv().await.unwrap();
            if e.connected {
                return e;
            }
        }
    })
    .await;
    assert_eq!((event.link, event.address), (Link::Worker, Some(moved.address())));
}

#[tokio::test]
async fn manual_address_replaces_a_stale_one() {
    let (a, b, _worker) = paired(FakeWorker::default());
    let remote = a.node.remote_worker(b.node.peer_id().clone(), vec![], None).unwrap();
    assert_eq!(remote.info(&LOCAL).await.unwrap_err().code, ErrorCode::WorkerUnavailable);
    remote.retry_now(Some(b.address()));
    soon(remote.wait_connected()).await;
}

#[tokio::test]
async fn protocol_mismatch_names_both_versions() {
    let a = device_with(Identity::generate().unwrap(), NodeConfig { protocol: 3..=4, ..config() });
    let b = device_with(Identity::generate().unwrap(), NodeConfig { protocol: 1..=2, ..config() });
    a.trust(&b);
    b.trust(&a);
    let mut events = a.node.events();
    let _remote = a.worker(&b);
    let e = next_error(&mut events).await;
    assert_eq!(e.code, ErrorCode::ProtocolMismatch);
    assert_eq!((e.required.as_deref(), e.available.as_deref()), (Some("3-4"), Some("1-2")));

    let pending = b.node.pair_listen(card("PC", true)).unwrap();
    let (code, address) = (pending.code.clone(), pending.addresses[0].clone());
    let e = soon(a.node.pair_connect(&address, &code, &card("Laptop", false), kept)).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::ProtocolMismatch);
}

/// A raw authenticated connection past the version check.
async fn raw(a: &Device, b: &Device) -> quinn::Connection {
    let policy = Policy::Exactly(b.node.peer_id().clone(), a.directory.clone());
    let tls = tls::client_config(&a.identity, policy, ALPN_PEER, &config()).unwrap();
    let connection = a.node.0.dial(&[b.address()], tls).await.unwrap();
    let (send, mut recv) = connection.open_bi().await.unwrap();
    let mut send = Sender::new(send);
    send.send(&Hello::new(&config().protocol), 1024).await.unwrap();
    send.finish();
    wire::read::<Hello>(&mut recv, 1024).await.unwrap();
    connection
}

#[tokio::test]
async fn oversized_and_malformed_frames_are_refused() {
    let (a, b, _worker) = paired(FakeWorker::default());
    let connection = raw(&a, &b).await;
    let mut huge = u32::MAX.to_be_bytes().to_vec();
    huge.extend([b' '; 100]);
    let mut nonsense = 9u32.to_be_bytes().to_vec();
    nonsense.extend(b"\"unknown\"");
    for (frame, code) in [(huge, ErrorCode::LimitExceeded), (nonsense, ErrorCode::InvalidInput)] {
        let (mut send, mut recv) = connection.open_bi().await.unwrap();
        send.write_all(&frame).await.unwrap();
        let reply = soon(wire::read::<wire::Reply<()>>(&mut recv, 4096)).await.unwrap();
        assert_eq!(reply.unwrap_err().code, code);
    }
    // The sender applies the same limit before it uses the network.
    let small = device_with(a.identity.clone(), NodeConfig { max_message_bytes: 64, ..config() });
    small.trust(&b);
    let remote = small.worker(&b);
    let wanted = vec![(Digest::of(b"x"), 1)];
    assert_eq!(remote.missing(&LOCAL, &wanted).await.unwrap_err().code, ErrorCode::LimitExceeded);
}

#[tokio::test]
async fn calls_per_peer_are_limited() {
    let config = NodeConfig { max_calls_per_peer: 2, ..config() };
    let (a, b) = (device(), device_with(Identity::generate().unwrap(), config));
    a.trust(&b);
    b.trust(&a);
    let worker = Arc::new(FakeWorker::default());
    b.node.serve(Some(worker.clone()));
    let remote = a.worker(&b);
    soon(remote.wait_connected()).await;
    let one = remote.updates(&LOCAL, 0).await.unwrap();
    let _two = remote.updates(&LOCAL, 0).await.unwrap();
    assert!(timeout(Duration::from_millis(150), remote.info(&LOCAL)).await.is_err());
    // A second connection does not add capacity.
    let second = raw(&a, &b).await;
    let (send, mut recv) = second.open_bi().await.unwrap();
    let mut send = Sender::new(send);
    send.send(&wire::Request::Info, 1024).await.unwrap();
    let reply = wire::read::<wire::Reply<WorkerInfo>>(&mut recv, 65536);
    tokio::pin!(reply);
    assert!(timeout(Duration::from_millis(150), &mut reply).await.is_err());
    drop(one);
    soon(reply).await.unwrap().unwrap();
}

#[tokio::test]
async fn dropping_the_remote_worker_disconnects() {
    let (a, b, _worker) = paired(FakeWorker::default());
    let remote = a.worker(&b);
    soon(remote.wait_connected()).await;
    let mut events = b.node.events();
    // The worker may learn of the connection slightly later than the controller.
    while !b.node.is_connected(a.node.peer_id()) {
        soon(events.recv()).await.unwrap();
    }
    drop(remote);
    soon(async { while events.recv().await.unwrap().connected {} }).await;
    assert!(!b.node.is_connected(a.node.peer_id()));
    assert!(!a.node.is_connected(b.node.peer_id()));
}

#[tokio::test]
async fn dual_stack_socket_shows_plain_ipv4() {
    let any = NodeConfig { listen: NodeConfig::default().listen, ..config() };
    let a = device_with(Identity::generate().unwrap(), any);
    let b = device();
    let pending = b.node.pair_listen(card("PC", true)).unwrap();
    let (code, address) = (pending.code.clone(), pending.addresses[0].clone());
    let waiting = tokio::spawn(pending.wait(kept));
    let peer = soon(a.node.pair_connect(&address, &code, &card("Laptop", false), kept)).await.unwrap();
    assert_eq!(peer.address, address);
    let expected = SocketAddr::from((Ipv4Addr::LOCALHOST, a.node.port().unwrap())).to_string();
    assert_eq!(soon(waiting).await.unwrap().unwrap().address, expected);
}

/// Carries datagrams to `target` and drops every answer, like a sender that
/// forged its address. Returns once the target answered `wanted` connections.
async fn one_way(
    near: tokio::net::UdpSocket,
    target: SocketAddr,
    wanted: usize,
    mut connect: impl FnMut(),
) -> tokio::net::UdpSocket {
    let far = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    far.connect(target).await.unwrap();
    let (mut out, mut back) = (vec![0; 65_536], vec![0; 65_536]);
    let mut answered = HashSet::new();
    // Keep every connection pending, but pace the test sender by Retry
    // responses so a small UDP queue cannot drop a synchronized burst.
    connect();
    while answered.len() < wanted {
        tokio::select! {
            r = near.recv(&mut out) => drop(far.send(&out[..r.unwrap()]).await.unwrap()),
            r = far.recv(&mut back) => {
                // A long header has flags, a version and then the ID the sender chose.
                if r.unwrap() > 6 && back[0] & 0x80 != 0
                    && answered.insert(back[6..6 + back[5] as usize].to_vec())
                    && answered.len() < wanted
                {
                    connect();
                }
            }
        }
    }
    far
}

#[tokio::test]
async fn silent_senders_do_not_keep_paired_devices_out() {
    let patient = NodeConfig { connect_timeout: Duration::from_secs(60), ..config() };
    let (a, b) = (device(), device_with(Identity::generate().unwrap(), patient));
    a.trust(&b);
    b.trust(&a);
    let near = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let address = near.local_addr().unwrap();
    let stranger = device();
    let tls = tls::client_config(&stranger.identity, Policy::AnyKey, ALPN_PEER, &config()).unwrap();
    let connect = || stranger.node.0.endpoint.connect_with(tls.clone(), address, "x.invalid").unwrap();
    let mut half_open = Vec::new();
    let _far = soon(one_way(near, b.address().parse().unwrap(), 70, || half_open.push(connect()))).await;
    assert_eq!(half_open.len(), 70);

    let remote = a.worker(&b);
    soon(remote.wait_connected()).await;
}

#[test]
fn one_source_cannot_take_every_handshake() {
    let all = Arc::<Handshakes>::default();
    let begin = |ip: IpAddr| all.begin(ip);
    let v4 = |n| IpAddr::from([192, 0, 2, n]);
    let v6 = |network, host| IpAddr::from([0x2001, 0xdb8, 0, network, 0, 0, 0, host]);

    let mut one: Vec<_> = std::iter::from_fn(|| begin(v4(1))).collect();
    assert_eq!(one.len(), 8);
    // The same address, as a dual-stack socket shows it.
    assert!(begin(Ipv4Addr::new(192, 0, 2, 1).to_ipv6_mapped().into()).is_none());
    // Mapped addresses are not one IPv6 network.
    let other = begin(Ipv4Addr::new(192, 0, 2, 2).to_ipv6_mapped().into()).unwrap();
    one.pop();
    one.push(begin(v4(1)).unwrap());
    assert!(begin(v4(1)).is_none());

    let network: Vec<_> = (0..100).filter_map(|host| begin(v6(1, host))).collect();
    assert_eq!(network.len(), 32);
    assert!(begin(v6(2, 1)).is_some());

    drop((one, other, network));
    let many: Vec<_> = (0..100).filter_map(|n| begin(v4(n))).collect();
    assert_eq!(many.len(), 64);
}

#[tokio::test]
async fn pairing_works_over_ipv6_while_another_host_is_stuck() {
    let any = || NodeConfig { listen: NodeConfig::default().listen, ..config() };
    let a = device_with(Identity::generate().unwrap(), any());
    let b = device_with(Identity::generate().unwrap(), any());
    let pending = b.node.pair_listen(card("PC", true)).unwrap();
    let code = pending.code.clone();
    let waiting = tokio::spawn(pending.wait(kept));
    let at = |ip: IpAddr| SocketAddr::new(ip, b.node.port().unwrap()).to_string();

    // Finishes the handshake and then says nothing, as often as it may.
    let stranger = device();
    let tls = tls::client_config(&stranger.identity, Policy::AnyKey, ALPN_PAIR, &config()).unwrap();
    let mut stuck = Vec::new();
    while let Ok(c) = stranger.node.0.dial(&[at(Ipv4Addr::LOCALHOST.into())], tls.clone()).await {
        stuck.push(c);
        assert!(stuck.len() <= 8, "one address holds too many handshakes");
    }
    assert_eq!(stuck.len(), 8);

    let address = at(Ipv6Addr::LOCALHOST.into());
    let peer = soon(a.node.pair_connect(&address, &code, &card("Laptop", false), kept)).await.unwrap();
    assert_eq!((peer.id, peer.address), (b.node.peer_id().clone(), address));
    assert_eq!(soon(waiting).await.unwrap().unwrap().id, *a.node.peer_id());
}

#[tokio::test]
async fn a_shown_code_does_not_let_strangers_fill_memory() {
    let (a, b, worker) = paired(FakeWorker::default());
    let _pending = b.node.pair_listen(card("PC", true)).unwrap();
    let stranger = device();
    let tls = tls::client_config(&stranger.identity, Policy::AnyKey, ALPN_PAIR, &config()).unwrap();
    let connection = soon(stranger.node.0.dial(&[b.address()], tls)).await.unwrap();
    // Both resolve at once if the other side allows it.
    let (mut send, _recv) = connection.open_bi().now_or_never().unwrap().unwrap();
    assert!(connection.open_bi().now_or_never().is_none(), "a second stream is allowed");
    assert!(send.write_all(&sample(65_537)).now_or_never().is_none(), "too much data is allowed");

    // A paired device that connects meanwhile is not held back.
    let remote = a.worker(&b);
    soon(remote.wait_connected()).await;
    let _updates = soon(remote.updates(&LOCAL, 0)).await.unwrap();
    let blob = sample(3_000_000);
    let digest = Digest::of(&blob);
    let data: ByteStream = Box::pin(std::io::Cursor::new(blob));
    soon(remote.put_blob(&LOCAL, &digest, 3_000_000, 0, data)).await.unwrap();
    assert_eq!(worker.blobs.lock().unwrap()[&digest].len(), 3_000_000);
}
