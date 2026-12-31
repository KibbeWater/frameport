//! One UDP endpoint: the accept loop, dialing and the table of live connections.

use crate::{
    identity::{Identity, peer_id_of},
    pairing, serve,
    tls::{self, ALPN_PAIR, ALPN_PEER, Policy},
    wire::{self, Hello, Sender},
};
use frameport_core::{
    Error, ErrorCode, PEER_PROTOCOL_MIN, PEER_PROTOCOL_VERSION, PeerId, Result, peer::Member,
    traits::WorkerEndpoint,
};
use futures::{StreamExt, stream::FuturesUnordered};
use quinn::{Connection, ConnectionError, Endpoint, Incoming, crypto::rustls::HandshakeData};
use rustls::pki_types::CertificateDer;
use socket2::{Domain, Protocol, Socket, Type};
use std::{
    collections::{BTreeSet, HashMap},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    ops::RangeInclusive,
    sync::{Arc, Mutex, RwLock, Weak},
    time::Duration,
};
use tokio::{
    sync::{Semaphore, broadcast},
    time::timeout,
};

/// Handshakes in progress from anyone who can reach the port.
const MAX_HANDSHAKES: usize = 64;
/// The share of one address. Several devices can be behind one router, and a
/// device tries all addresses of another one at once.
const MAX_HANDSHAKES_PER_ADDRESS: usize = 8;
/// The share of one IPv6 network, where a single host can use any address.
const MAX_HANDSHAKES_PER_NETWORK: usize = 32;
/// A reconnecting peer may briefly hold an old connection next to a new one.
const MAX_CONNECTIONS_PER_PEER: usize = 4;
const MAX_ADDRESSES: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PeerStatus {
    Trusted,
    Revoked,
    Unknown,
}

/// Answers another member's list of devices with this device's list.
#[async_trait::async_trait]
pub trait Membership: Send + Sync {
    async fn exchange(&self, from: &PeerId, theirs: Vec<Member>) -> Result<Vec<Member>>;
}

/// The caller's record of paired devices.
///
/// Called during every TLS handshake on a runtime thread, so it must answer
/// from memory.
pub trait PeerDirectory: Send + Sync {
    fn status(&self, peer: &PeerId) -> PeerStatus;
}

#[derive(Clone, Debug)]
pub struct NodeConfig {
    /// Port zero lets the system choose. An unspecified IPv6 address also accepts IPv4.
    pub listen: SocketAddr,
    /// Peer protocol versions this build speaks.
    pub protocol: RangeInclusive<u32>,
    /// Largest JSON message in either direction.
    pub max_message_bytes: u32,
    /// Calls one peer may have open at once, across all of its connections.
    pub max_calls_per_peer: u32,
    pub keep_alive: Duration,
    /// A silent connection counts as lost after this long.
    pub idle_timeout: Duration,
    /// Limit for one connection attempt including the version check.
    pub connect_timeout: Duration,
    /// Reconnect delay. Doubles from the first value up to the second.
    pub retry_min: Duration,
    pub retry_max: Duration,
}

impl Default for NodeConfig {
    fn default() -> Self {
        Self {
            listen: (Ipv6Addr::UNSPECIFIED, 0).into(),
            protocol: PEER_PROTOCOL_MIN..=PEER_PROTOCOL_VERSION,
            max_message_bytes: 8 * 1024 * 1024,
            max_calls_per_peer: 32,
            keep_alive: Duration::from_secs(5),
            idle_timeout: Duration::from_secs(20),
            connect_timeout: Duration::from_secs(8),
            retry_min: Duration::from_millis(500),
            retry_max: Duration::from_secs(30),
        }
    }
}

/// Which way calls travel on a connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Link {
    /// The peer works for this device.
    Worker,
    /// The peer controls this device.
    Controller,
}

#[derive(Clone, Debug)]
pub struct ConnectionEvent {
    pub peer_id: PeerId,
    pub link: Link,
    pub connected: bool,
    /// `host:port` that worked. Store it as the first hint for this peer.
    pub address: Option<String>,
    /// Why the peer is not connected.
    pub error: Option<Error>,
}

/// A running transport. Clones share it. End it with `shutdown`, because live
/// connections keep it open.
#[derive(Clone)]
pub struct Node(pub(crate) Arc<Inner>);

pub(crate) struct Inner {
    pub udp: Arc<crate::stun::Socket>,
    pub internet: crate::internet::Internet,
    pub endpoint: Endpoint,
    pub identity: Identity,
    pub directory: Arc<dyn PeerDirectory>,
    pub config: NodeConfig,
    pub pairing: pairing::Slot,
    /// Offered only while a code is shown.
    pairing_tls: Arc<quinn::ServerConfig>,
    worker: RwLock<Option<Arc<dyn WorkerEndpoint>>>,
    membership: RwLock<Option<Arc<dyn Membership>>>,
    peers: Mutex<HashMap<PeerId, Peer>>,
    events: broadcast::Sender<ConnectionEvent>,
}

struct Peer {
    connections: Vec<(Link, Connection)>,
    calls: Arc<Semaphore>,
}

impl Drop for Inner {
    fn drop(&mut self) {
        self.endpoint.close(wire::CLOSE_DONE, b"");
    }
}

impl Node {
    /// Opens the port and starts accepting. Needs a Tokio runtime.
    pub fn bind(identity: Identity, directory: Arc<dyn PeerDirectory>, config: NodeConfig) -> Result<Self> {
        let normal =
            tls::server_config(&identity, Policy::Trusted(directory.clone()), &[ALPN_PEER], &config)?;
        let pairing_tls =
            Arc::new(tls::server_config(&identity, Policy::AnyKey, &[ALPN_PEER, ALPN_PAIR], &config)?);
        let udp = crate::stun::Socket::new(open_socket(config.listen)?)?;
        let endpoint = Endpoint::new_with_abstract_socket(
            quinn::EndpointConfig::default(),
            Some(normal),
            udp.clone(),
            Arc::new(quinn::TokioRuntime),
        )?;
        let inner = Arc::new(Inner {
            udp,
            internet: Default::default(),
            endpoint: endpoint.clone(),
            identity,
            directory,
            config,
            pairing: pairing::Slot::default(),
            pairing_tls,
            worker: RwLock::default(),
            membership: RwLock::default(),
            peers: Mutex::default(),
            events: broadcast::channel(256).0,
        });
        tokio::spawn(accept_loop(endpoint, Arc::downgrade(&inner)));
        Ok(Self(inner))
    }

    pub fn peer_id(&self) -> &PeerId {
        self.0.identity.peer_id()
    }

    pub fn port(&self) -> Result<u16> {
        Ok(self.0.endpoint.local_addr()?.port())
    }

    /// `host:port` values another device can use, for manual entry.
    pub fn addresses(&self) -> Result<Vec<String>> {
        let local = self.0.endpoint.local_addr()?;
        if !local.ip().is_unspecified() {
            return Ok(vec![local.to_string()]);
        }
        let mut ips: Vec<IpAddr> = if_addrs::get_if_addrs()?
            .iter()
            .map(|i| i.ip())
            // Link-local IPv6 needs an interface number that differs per machine.
            .filter(|ip| !ip.is_loopback() && !matches!(ip, IpAddr::V6(v6) if v6.is_unicast_link_local()))
            .filter(|ip| ip.is_ipv4() || local.is_ipv6())
            .collect();
        ips.sort();
        ips.dedup();
        Ok(ips.into_iter().map(|ip| SocketAddr::new(ip, local.port()).to_string()).collect())
    }

    /// Exposes `worker` to paired peers. `None` refuses further calls.
    pub fn serve(&self, worker: Option<Arc<dyn WorkerEndpoint>>) {
        *self.0.worker.write().unwrap() = worker;
    }

    /// Answers other members' lists of devices. `None` refuses them.
    pub fn share_members(&self, membership: Option<Arc<dyn Membership>>) {
        *self.0.membership.write().unwrap() = membership;
    }

    /// Connection changes from now on. A receiver that lags misses the oldest
    /// ones and should read `is_connected` again.
    pub fn events(&self) -> broadcast::Receiver<ConnectionEvent> {
        self.0.events.subscribe()
    }

    pub fn is_connected(&self, peer: &PeerId) -> bool {
        self.0.peers.lock().unwrap().get(peer).is_some_and(|p| !p.connections.is_empty())
    }

    /// Closes every live connection with `peer`. Update the directory first,
    /// otherwise the peer can connect again.
    pub fn revoke(&self, peer: &PeerId) {
        let connections = match self.0.peers.lock().unwrap().get(peer) {
            Some(p) => p.connections.clone(),
            None => return,
        };
        for (_, connection) in connections {
            connection.close(wire::CLOSE_REVOKED, b"");
        }
    }

    /// Closes everything and tells the peers. Pending calls fail as unavailable.
    pub async fn shutdown(&self) {
        self.0.internet.stop();
        self.0.pairing.cancel();
        self.0.endpoint.close(wire::CLOSE_DONE, b"");
        let _ = timeout(Duration::from_secs(2), self.0.endpoint.wait_idle()).await;
    }
}

pub(crate) fn open_socket(listen: SocketAddr) -> Result<std::net::UdpSocket> {
    let bind = |address: SocketAddr| -> std::io::Result<std::net::UdpSocket> {
        let socket = Socket::new(Domain::for_address(address), Type::DGRAM, Some(Protocol::UDP))?;
        if address.is_ipv6() {
            // Windows leaves this on, macOS off.
            socket.set_only_v6(false)?;
        }
        socket.bind(&address.into())?;
        Ok(socket.into())
    };
    let result = match bind(listen) {
        // IPv6 can be switched off entirely.
        Err(e) if listen.is_ipv6() && listen.ip().is_unspecified() && !in_use(&e) => {
            bind((Ipv4Addr::UNSPECIFIED, listen.port()).into())
        }
        r => r,
    };
    result.map_err(|e| {
        if in_use(&e) {
            Error::invalid(format!(
                "UDP port {} is in use by another program. Choose another port in settings.",
                listen.port()
            ))
        } else {
            e.into()
        }
    })
}

fn in_use(e: &std::io::Error) -> bool {
    e.kind() == std::io::ErrorKind::AddrInUse
}

/// Where the handshakes in progress come from.
#[derive(Default)]
pub(crate) struct Handshakes(Mutex<Vec<IpAddr>>);

/// One handshake in progress. Ends when dropped.
pub(crate) struct Handshake {
    all: Arc<Handshakes>,
    source: IpAddr,
}

impl Handshakes {
    /// `None` if there are too many, in total or from this source.
    pub fn begin(self: &Arc<Self>, source: IpAddr) -> Option<Handshake> {
        let source = source.to_canonical();
        let network = |ip: &IpAddr| match ip {
            IpAddr::V4(_) => None,
            IpAddr::V6(v6) => Some(v6.to_bits() >> 64),
        };
        let mut open = self.0.lock().unwrap();
        let same_address = open.iter().filter(|ip| **ip == source).count();
        let same_network =
            network(&source).map_or(0, |n| open.iter().filter(|ip| network(ip) == Some(n)).count());
        if open.len() >= MAX_HANDSHAKES
            || same_address >= MAX_HANDSHAKES_PER_ADDRESS
            || same_network >= MAX_HANDSHAKES_PER_NETWORK
        {
            return None;
        }
        open.push(source);
        Some(Handshake { all: self.clone(), source })
    }
}

impl Drop for Handshake {
    fn drop(&mut self) {
        let mut open = self.all.0.lock().unwrap();
        if let Some(i) = open.iter().position(|ip| *ip == self.source) {
            open.swap_remove(i);
        }
    }
}

async fn accept_loop(endpoint: Endpoint, inner: Weak<Inner>) {
    let handshakes = Arc::<Handshakes>::default();
    while let Some(incoming) = endpoint.accept().await {
        let Some(inner) = inner.upgrade() else { break };
        if !incoming.remote_address_validated() {
            // The sender has to show that it receives answers at its address.
            // Until then it costs nothing here. An unvalidated one may always retry.
            let _ = incoming.retry();
            continue;
        }
        let Some(handshake) = handshakes.begin(incoming.remote_address().ip()) else {
            incoming.refuse();
            continue;
        };
        tokio::spawn(async move {
            let limit = inner.config.connect_timeout;
            let Ok(Ok(accepted)) = timeout(limit, inner.accept(incoming)).await else { return };
            match accepted {
                Accepted::Pairing(connection, peer) => {
                    pairing::respond(&inner, &connection, peer).await;
                }
                Accepted::Peer(connection, peer) => {
                    drop(handshake);
                    inner.serve_calls(connection, peer).await;
                }
            }
        });
    }
}

enum Accepted {
    Pairing(Connection, PeerId),
    Peer(Connection, PeerId),
}

impl Inner {
    async fn accept(&self, incoming: Incoming) -> Result<Accepted> {
        let lost = |e: ConnectionError| wire::connection_error(&e);
        let connecting = if self.pairing.is_open() {
            incoming.accept_with(self.pairing_tls.clone())
        } else {
            incoming.accept()
        };
        let connection = connecting.map_err(lost)?.await.map_err(lost)?;
        let (peer, _) = remote_identity(&connection)?;
        if negotiated_alpn(&connection).as_deref() == Some(ALPN_PAIR) {
            return Ok(Accepted::Pairing(connection, peer));
        }
        // While a code is shown the handshake accepts any key.
        self.require_trusted(&connection, &peer)?;
        tls::lift_limits(&connection, &self.config);
        let (send, mut recv) = connection.accept_bi().await.map_err(lost)?;
        let mut send = Sender::new(send);
        let hello: Hello = wire::read(&mut recv, 1024).await?;
        send.send(&Hello::new(&self.config.protocol), 1024).await?;
        send.finish();
        match wire::negotiate(&self.config.protocol, &hello) {
            Ok(version) => tracing::debug!(%peer, version, "peer connected"),
            Err(e) => {
                // Let the reply arrive, so the peer can name both versions.
                send.stopped().await;
                connection.close(wire::CLOSE_PROTOCOL, b"");
                return Err(e);
            }
        }
        Ok(Accepted::Peer(connection, peer))
    }

    pub fn trust(&self, peer: &PeerId) -> Result<()> {
        match self.directory.status(peer) {
            PeerStatus::Trusted => Ok(()),
            PeerStatus::Revoked => Err(wire::revoked()),
            PeerStatus::Unknown => Err(wire::not_paired()),
        }
    }

    fn require_trusted(&self, connection: &Connection, peer: &PeerId) -> Result<()> {
        self.trust(peer).inspect_err(|e| {
            let revoked = e.code == ErrorCode::PeerRevoked;
            connection.close(if revoked { wire::CLOSE_REVOKED } else { wire::CLOSE_NOT_PAIRED }, b"");
        })
    }

    async fn serve_calls(self: Arc<Self>, connection: Connection, peer: PeerId) {
        let Ok(calls) = self.track(&peer, Link::Controller, &connection) else { return };
        while let Ok((send, recv)) = connection.accept_bi().await {
            let Ok(permit) = calls.clone().acquire_owned().await else { break };
            let worker = self.worker.read().unwrap().clone();
            let membership = self.membership.read().unwrap().clone();
            let (peer, max) = (peer.clone(), self.config.max_message_bytes);
            // Not tied to the connection: a call that already started, such as
            // accepting a job, finishes even when the controller goes away.
            tokio::spawn(async move {
                serve::call(worker, membership, peer, Sender::new(send), recv, max).await;
                drop(permit);
            });
        }
        self.untrack(&peer, Link::Controller, &connection, None);
    }

    /// Registers a live connection, then checks trust. In this order a
    /// concurrent `revoke` either closes it or is seen by the check.
    pub fn track(&self, peer: &PeerId, link: Link, connection: &Connection) -> Result<Arc<Semaphore>> {
        let calls = {
            let mut peers = self.peers.lock().unwrap();
            let entry = peers.entry(peer.clone()).or_insert_with(|| Peer {
                connections: Vec::new(),
                calls: Arc::new(Semaphore::new(self.config.max_calls_per_peer as usize)),
            });
            let same = entry.connections.iter().filter(|(l, _)| *l == link).count();
            if same >= MAX_CONNECTIONS_PER_PEER
                && let Some(oldest) = entry.connections.iter().position(|(l, _)| *l == link)
            {
                entry.connections.remove(oldest).1.close(wire::CLOSE_REPLACED, b"");
            }
            entry.connections.push((link, connection.clone()));
            entry.calls.clone()
        };
        if let Err(e) = self.require_trusted(connection, peer) {
            self.forget(peer, connection);
            return Err(e);
        }
        self.report(ConnectionEvent {
            peer_id: peer.clone(),
            link,
            connected: true,
            address: Some(show_address(connection.remote_address())),
            error: None,
        });
        Ok(calls)
    }

    pub fn untrack(&self, peer: &PeerId, link: Link, connection: &Connection, error: Option<Error>) {
        if !self.forget(peer, connection).contains(&link) {
            self.report(ConnectionEvent {
                peer_id: peer.clone(),
                link,
                connected: false,
                address: None,
                error,
            });
        }
    }

    /// Returns the links that remain.
    fn forget(&self, peer: &PeerId, connection: &Connection) -> Vec<Link> {
        let mut peers = self.peers.lock().unwrap();
        let Some(entry) = peers.get_mut(peer) else { return Vec::new() };
        entry.connections.retain(|(_, c)| c.stable_id() != connection.stable_id());
        entry.connections.iter().map(|(l, _)| *l).collect()
    }

    pub fn report(&self, event: ConnectionEvent) {
        // Nobody listening is fine.
        let _ = self.events.send(event);
    }

    /// Tries all addresses at once. The first completed handshake wins.
    pub async fn dial(&self, addresses: &[String], tls: quinn::ClientConfig) -> Result<Connection> {
        let resolved = futures::future::join_all(addresses.iter().map(|a| async move {
            let found = timeout(self.config.connect_timeout, tokio::net::lookup_host(a.as_str())).await;
            found.ok().and_then(|r| r.ok()).map(|r| r.collect::<Vec<_>>()).unwrap_or_default()
        }))
        .await;
        let targets: BTreeSet<SocketAddr> = resolved.into_iter().flatten().take(MAX_ADDRESSES).collect();
        let mut attempts: FuturesUnordered<_> = targets
            .into_iter()
            .map(|target| {
                let tls = tls.clone();
                async move {
                    // The name is never sent. Certificates are checked by key.
                    let connecting = self.endpoint.connect_with(tls, target, "frameport.invalid").ok()?;
                    Some(match timeout(self.config.connect_timeout, connecting).await {
                        Ok(r) => r.map_err(|e| wire::connection_error(&e)),
                        Err(_) => Err(wire::connection_error(&ConnectionError::TimedOut)),
                    })
                }
            })
            .collect();
        let mut error = None;
        while let Some(result) = attempts.next().await {
            match result {
                Some(Ok(connection)) => return Ok(connection),
                Some(Err(e)) => error = Some(e),
                None => {}
            }
        }
        Err(error.unwrap_or_else(|| {
            frameport_core::traits::unavailable("No usable address is known for the other device.")
        }))
    }
}

/// Peer ID and certificate from the finished handshake.
pub(crate) fn remote_identity(connection: &Connection) -> Result<(PeerId, CertificateDer<'static>)> {
    connection
        .peer_identity()
        .and_then(|any| any.downcast::<Vec<CertificateDer<'static>>>().ok())
        .and_then(|chain| chain.into_iter().next())
        .and_then(|certificate| Some((peer_id_of(&certificate).ok()?, certificate)))
        .ok_or_else(wire::not_paired)
}

fn negotiated_alpn(connection: &Connection) -> Option<Vec<u8>> {
    connection.handshake_data()?.downcast::<HandshakeData>().ok()?.protocol
}

/// IPv4 peers appear as mapped IPv6 addresses on a dual-stack socket.
pub(crate) fn show_address(address: SocketAddr) -> String {
    match address.ip().to_canonical() {
        IpAddr::V4(v4) => SocketAddr::new(v4.into(), address.port()).to_string(),
        IpAddr::V6(_) => address.to_string(),
    }
}
