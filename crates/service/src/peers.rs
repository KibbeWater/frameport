//! Paired devices: the transport, pairing, connections and trust.

use crate::{
    lock,
    membership::{Share, keep_sharing},
    service::Inner,
    workers::{ANY, LOCAL},
};
use frameport_core::{
    Digest, Error, ErrorCode, PeerId, Result, Stage, Timestamp,
    api::{Discovery, PairingSession},
    job::WorkerTarget,
    peer::{PeerRecord, Permissions},
    traits::WorkerEndpoint,
};
use frameport_net::{
    AddressSource, ConnectionEvent, DeviceCard, Identity, KeyringStore, LanDiscovery, Link, Node, NodeConfig,
    PairedPeer, PeerDirectory, PeerStatus, PendingPairing, RemoteWorker,
};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, RwLock},
    time::Duration,
};
use tokio::{
    sync::broadcast::{Receiver, error::RecvError},
    task::AbortHandle,
};

/// Discovery needs a moment before the first answers arrive.
const FIRST_ANSWERS: Duration = Duration::from_secs(2);

/// Answers the transport's trust questions from memory.
#[derive(Default)]
struct Directory(RwLock<HashMap<PeerId, PeerStatus>>);

impl Directory {
    pub(crate) fn set(&self, peer: PeerId, status: PeerStatus) {
        self.0.write().unwrap_or_else(|e| e.into_inner()).insert(peer, status);
    }
}

impl PeerDirectory for Directory {
    fn status(&self, peer: &PeerId) -> PeerStatus {
        self.0.read().unwrap_or_else(|e| e.into_inner()).get(peer).copied().unwrap_or(PeerStatus::Unknown)
    }
}

/// Keeps connections independent of whether discovery is on right now.
#[derive(Default)]
struct Found(Mutex<Option<Arc<LanDiscovery>>>);

impl AddressSource for Found {
    fn addresses(&self) -> Vec<String> {
        lock(&self.0).as_ref().map(|d| d.addresses()).unwrap_or_default()
    }
}

#[derive(Default)]
pub(crate) struct Transport {
    identity: Option<Identity>,
    open: Option<Open>,
}

struct Open {
    node: Node,
    host: String,
    /// As in the settings, where zero means any.
    port: u16,
    follower: AbortHandle,
    sharer: AbortHandle,
}

#[derive(Default)]
pub(crate) struct Network {
    directory: Arc<Directory>,
    found: Arc<Found>,
    /// Held while anything about the transport changes.
    pub(crate) transport: tokio::sync::Mutex<Transport>,
    pub(crate) node: Mutex<Option<Node>>,
    remotes: Mutex<HashMap<PeerId, Arc<RemoteWorker>>>,
    /// Why a worker is not connected.
    errors: Mutex<HashMap<PeerId, Error>>,
}

impl Network {
    pub const PROBLEM: &'static str = "network";

    pub fn remote(&self, peer: &PeerId) -> Option<Arc<RemoteWorker>> {
        lock(&self.remotes).get(peer).cloned()
    }

    pub fn error(&self, peer: &PeerId) -> Option<Error> {
        lock(&self.errors).get(peer).cloned()
    }

    /// Lets the transport accept or refuse a device from now on.
    pub fn trust(&self, peer: PeerId, status: PeerStatus) {
        self.directory.set(peer, status);
    }

    /// Devices this one calls and that answer now.
    pub fn connected_remotes(&self) -> Vec<PeerId> {
        lock(&self.remotes).iter().filter(|(_, r)| r.is_connected()).map(|(id, _)| id.clone()).collect()
    }

    pub fn any_connected(&self) -> bool {
        lock(&self.remotes).values().any(|r| r.is_connected())
    }

    pub fn is_connected(&self, peer: &PeerId) -> bool {
        lock(&self.node).as_ref().is_some_and(|node| node.is_connected(peer))
    }

    /// Whether `peer` refuses this device for good.
    pub fn rejected_by(&self, peer: &PeerId) -> Option<Error> {
        self.error(peer).filter(|e| e.code == ErrorCode::PeerRevoked)
    }

    /// Remembers why a worker is not connected. A worker that is not used any
    /// more can still report that, because a running shot holds it.
    pub fn worker_changed(&self, peer: &PeerId, connected: bool, error: Option<Error>) {
        let mut errors = lock(&self.errors);
        match error {
            Some(error) if self.remote(peer).is_some() => drop(errors.insert(peer.clone(), error)),
            None if connected => drop(errors.remove(peer)),
            _ => {}
        }
    }

    /// Problems that do not go away by waiting for the other device.
    pub fn problems(&self) -> Vec<Error> {
        let errors = lock(&self.errors);
        errors.values().filter(|e| e.code != ErrorCode::WorkerUnavailable).cloned().collect()
    }

    /// Holds back every change of the transport and of trust.
    #[cfg(test)]
    pub async fn hold(&self) -> impl Drop + '_ {
        self.transport.lock().await
    }

    pub async fn close(&self) {
        let mut transport = self.transport.lock().await;
        self.close_node(&mut transport).await;
    }

    async fn close_node(&self, transport: &mut Transport) {
        *lock(&self.found.0) = None;
        lock(&self.remotes).clear();
        *lock(&self.node) = None;
        if let Some(open) = transport.open.take() {
            open.node.shutdown().await;
            open.follower.abort();
            open.sharer.abort();
        }
    }
}

impl Inner {
    /// Offers the local worker to paired devices, if that role is on.
    pub fn serve_peers(&self) {
        if let Some(node) = &*lock(&self.network.node) {
            let worker = self.local.runtime().filter(|_| self.settings.borrow().roles.worker);
            node.serve(worker.map(|w| w as Arc<dyn WorkerEndpoint>));
        }
    }

    /// Brings the transport in line with the settings and the known devices.
    /// The transport, and with it the device key, is only used once something
    /// needs it or `open` asks for it.
    pub async fn apply_network(self: &Arc<Self>, open: bool) {
        let applied = self.try_apply_network(open).await;
        self.set_problem(Network::PROBLEM, applied.err());
        self.poke();
    }

    async fn try_apply_network(self: &Arc<Self>, open: bool) -> Result<()> {
        let network = &self.network;
        let mut transport = network.transport.lock().await;
        let settings = self.settings();
        let host = self.coordinator();
        let selected = host.clone();
        let (peers, internet) = self
            .with_store(move |s| {
                let peers = s.db.peers()?;
                let mut internet = std::collections::HashSet::new();
                if !selected.is_empty() {
                    for p in peers.iter().filter(|p| !p.revoked) {
                        if s.db.value::<Option<String>>(&format!("coordinator/{}", p.id))?.flatten().as_ref()
                            == Some(&selected)
                        {
                            internet.insert(p.id.clone());
                        }
                    }
                }
                Ok((peers, internet))
            })
            .await?;
        for peer in &peers {
            let status = if peer.revoked { PeerStatus::Revoked } else { PeerStatus::Trusted };
            network.directory.set(peer.id.clone(), status);
        }
        if transport.open.as_ref().is_some_and(|o| o.port != settings.listen_port || o.host != host) {
            network.close_node(&mut transport).await;
        }
        let trusted: Vec<_> = peers.into_iter().filter(|p| !p.revoked).collect();
        let needed = open || settings.roles.worker || !trusted.is_empty();
        if transport.open.is_none() && needed {
            let identity = self.identity(&mut transport).await?;
            let mut config = self.options.network.clone();
            if settings.listen_port != 0 {
                config.listen.set_port(settings.listen_port);
            }
            let node = Node::bind(identity, network.directory.clone(), config)?;
            node.share_members(Some(Arc::new(Share(Arc::downgrade(self)))));
            let follower = self.spawn(follow_connections(self.clone(), node.clone(), node.events()));
            *lock(&network.node) = Some(node.clone());
            let sharer = self.spawn(keep_sharing(Arc::downgrade(self), node.clone()));
            transport.open =
                Some(Open { node, port: settings.listen_port, follower, sharer, host: host.clone() });
        }
        let Some(Open { node, .. }) = &transport.open else { return Ok(()) };
        self.serve_peers();
        node.configure_internet(
            &host,
            if settings.roles.worker { internet.clone() } else { Default::default() },
        );

        let wanted = |id: &PeerId| settings.roles.controller && trusted.iter().any(|p| p.id == *id);
        lock(&network.remotes).retain(|id, _| wanted(id));
        lock(&network.errors).retain(|id, _| wanted(id));
        for peer in trusted.iter().filter(|p| wanted(&p.id)) {
            let mut remotes = lock(&network.remotes);
            if !remotes.contains_key(&peer.id) {
                let source: Arc<dyn AddressSource> = network.found.clone();
                let remote = node.remote_worker(peer.id.clone(), peer.addresses.clone(), Some(source))?;
                remotes.insert(peer.id.clone(), Arc::new(remote));
            }
            remotes[&peer.id].enable_internet(internet.contains(&peer.id));
        }

        let searching = lock(&network.found.0).is_some();
        if settings.discovery && !searching {
            // Not fatal. Known addresses still work, and `discover` tells why.
            match LanDiscovery::start(node.port()?, NodeConfig::default().protocol) {
                Ok(discovery) => *lock(&network.found.0) = Some(Arc::new(discovery)),
                Err(e) => tracing::warn!(code = ?e.code, "{e}"),
            }
        } else if !settings.discovery {
            *lock(&network.found.0) = None;
        }
        Ok(())
    }

    async fn identity(&self, transport: &mut Transport) -> Result<Identity> {
        if let Some(identity) = &transport.identity {
            return Ok(identity.clone());
        }
        let secrets = self.options.secrets.clone().unwrap_or_else(|| {
            // Two data directories of one user are two devices.
            let home = self.layout.home();
            let home = std::fs::canonicalize(home).unwrap_or_else(|_| home.to_owned());
            let account = Digest::of(home.as_os_str().as_encoded_bytes());
            Arc::new(KeyringStore::new(&account.hex()[..16]))
        });
        let identity = crate::blocking(move || Identity::load_or_create(&*secrets)).await?;
        transport.identity = Some(identity.clone());
        Ok(identity)
    }

    /// The open transport. Opens it on first use.
    async fn node(self: &Arc<Self>) -> Result<Node> {
        if lock(&self.network.node).is_none() {
            self.apply_network(true).await;
        }
        let node = lock(&self.network.node).clone();
        node.ok_or_else(|| {
            let problem = self.problems().into_iter().next();
            problem.unwrap_or_else(|| Error::internal("The network could not be opened."))
        })
    }

    pub async fn devices(&self) -> Result<Vec<PeerRecord>> {
        self.with_store(|s| s.db.peers()).await
    }

    pub async fn discover(self: &Arc<Self>) -> Result<Discovery> {
        if !self.settings.borrow().discovery {
            let off =
                "Discovery is turned off. Turn it on in the settings, or enter the other device's address.";
            let problem = Error::new(ErrorCode::InvalidState, Stage::Preflight, off);
            return Ok(Discovery { peers: Vec::new(), problems: vec![problem] });
        }
        let searching = lock(&self.network.found.0).is_some();
        self.node().await?;
        self.apply_network(true).await;
        let Some(discovery) = lock(&self.network.found.0).clone() else {
            let blocked =
                "Discovery could not start on this network. Enter the other device's address instead.";
            let problem = Error::new(ErrorCode::WorkerUnavailable, Stage::Preflight, blocked);
            return Ok(Discovery { peers: Vec::new(), problems: vec![problem] });
        };
        if !searching {
            tokio::time::sleep(FIRST_ANSWERS).await;
        }
        Ok(discovery.snapshot().await)
    }

    fn card(&self) -> DeviceCard {
        let settings = self.settings.borrow();
        DeviceCard { name: settings.device_name.clone(), roles: settings.roles }
    }

    fn coordinator(&self) -> String {
        let s = self.settings.borrow();
        if !s.internet {
            String::new()
        } else if s.coordinator_host.is_empty() {
            frameport_net::DEFAULT_HOST.into()
        } else {
            s.coordinator_host.clone()
        }
    }

    pub async fn public_id(self: &Arc<Self>) -> Result<String> {
        Ok(self.node().await?.peer_id().to_string())
    }

    pub async fn pair_listen(self: &Arc<Self>, internet: bool) -> Result<PairingSession> {
        let node = self.node().await?;
        let host = internet.then(|| self.coordinator());
        let pending = if internet {
            if !self.settings.borrow().roles.worker {
                return Err(Error::invalid("Enable the worker role to accept internet jobs."));
            }
            node.internet_listen(self.card()).await?
        } else {
            node.pair_listen(self.card())?
        };
        let session = PairingSession {
            code: pending.code.clone(),
            expires_at: pending.expires_at.clone(),
            addresses: pending.addresses.clone(),
        };
        self.spawn(finish_pairing(self.clone(), pending, host, node));
        Ok(session)
    }

    pub async fn pair_connect(self: &Arc<Self>, address: &str, code: &str) -> Result<PeerRecord> {
        let host = address.starts_with("fp1-").then(|| self.coordinator());
        let store = |paired| self.store_peer(paired, host);
        let peer = self.node().await?.pair_connect(address, code, &self.card(), store).await?;
        self.use_peer(&peer).await;
        Ok(peer)
    }

    pub fn pair_cancel(&self) {
        if let Some(node) = &*lock(&self.network.node) {
            node.pair_cancel();
            node.refresh_internet();
        }
    }

    /// Saves a paired device and accepts its calls from now on.
    async fn store_peer(&self, paired: PairedPeer, host: Option<String>) -> Result<PeerRecord> {
        let PairedPeer { id, name, roles, address } = paired;
        let known = self.devices().await?.into_iter().find(|p| p.id == id && !p.revoked);
        let record = PeerRecord {
            id: id.clone(),
            // `local` always means this device, and `any` the pool.
            name: if [LOCAL, ANY].iter().any(|n| name.eq_ignore_ascii_case(n)) {
                format!("{name} (paired)")
            } else {
                name
            },
            paired_at: Timestamp::now(),
            last_seen: Some(Timestamp::now()),
            addresses: if host.is_some() { vec![] } else { vec![address] },
            permissions: known.map_or_else(Permissions::default, |k| k.permissions),
            revoked: false,
            connected: false,
            roles,
            revoked_at: None,
            introduced_by: None,
        };
        // Held so that `apply_network` cannot bring back an older answer.
        let _unchanged = self.network.transport.lock().await;
        if host.as_ref().is_some_and(|h| h.is_empty() || *h != self.coordinator()) {
            return Err(Error::invalid("Internet settings changed. Pair again."));
        }
        let (saved, _) =
            self.with_store(move |s| s.db.pair_with_coordinator(&record, host.as_deref())).await?;
        self.network.directory.set(id, PeerStatus::Trusted);
        Ok(saved)
    }

    /// Starts to call a device that has stored the pairing too.
    async fn use_peer(self: &Arc<Self>, peer: &PeerRecord) {
        // Start afresh in case the other device refused this one before.
        lock(&self.network.errors).remove(&peer.id);
        self.apply_network(true).await;
        if let Some(remote) = self.network.remote(&peer.id) {
            remote.retry_now(peer.addresses.first().cloned());
            if peer.roles.worker && peer.addresses.is_empty() {
                remote.request_connection();
            }
        }
        self.start_lane(WorkerTarget::Peer(peer.id.clone()));
        // The other members hear of it.
        self.share_all();
    }

    /// Removes a device from the network. The other members hear of it.
    pub async fn revoke(self: &Arc<Self>, peer: PeerId) -> Result<()> {
        let id = peer.clone();
        self.with_store(move |s| s.db.revoke_peer(&id)).await?;
        self.network.directory.set(peer.clone(), PeerStatus::Revoked);
        self.forget_device(&peer).await?;
        self.share_all();
        Ok(())
    }

    /// Ends everything with a device that is no longer trusted.
    pub(crate) async fn forget_device(self: &Arc<Self>, peer: &PeerId) -> Result<()> {
        let peer = peer.clone();
        // In this order, `worker_changed` cannot bring the error back.
        lock(&self.network.remotes).remove(&peer);
        lock(&self.network.errors).remove(&peer);
        if let Some(node) = &*lock(&self.network.node) {
            node.revoke(&peer);
        }
        if let Some(runtime) = self.local.runtime() {
            runtime.forget_peer(&peer).await?;
        }
        self.apply_network(false).await;
        self.poke();
        Ok(())
    }

    async fn connection_changed(self: &Arc<Self>, node: &Node, event: ConnectionEvent) {
        let ConnectionEvent { peer_id, link, connected, address, error } = event;
        if link == Link::Worker {
            self.network.worker_changed(&peer_id, connected, error);
        }
        // Another connection with the same device may still be open.
        self.record_connection(&peer_id, node.is_connected(&peer_id), address.filter(|_| connected)).await;
        if link == Link::Worker && connected {
            self.spawn(learn_worker(self.clone(), peer_id.clone()));
            self.spawn(crate::membership::share_with_task(self.clone(), peer_id));
        }
        self.poke();
    }

    async fn record_connection(&self, peer: &PeerId, connected: bool, address: Option<String>) {
        let peer = peer.clone();
        let recorded = self.with_store(move |s| {
            if address.is_some() {
                let internet =
                    s.db.value::<Option<String>>(&format!("coordinator/{peer}"))?.flatten().is_some();
                s.db.peer_seen(&peer, address.as_deref().filter(|_| !internet))?;
            }
            s.db.set_peer_connected(&peer, connected).map(drop)
        });
        if let Err(e) = recorded.await {
            tracing::warn!(code = ?e.code, "a connection change could not be recorded: {e}");
        }
    }
}

async fn finish_pairing(inner: Arc<Inner>, pending: PendingPairing, host: Option<String>, node: Node) {
    match pending.wait(|paired| inner.store_peer(paired, host)).await {
        Ok(peer) => inner.use_peer(&peer).await,
        Err(e) => tracing::info!(code = ?e.code, "pairing ended: {e}"),
    }
    node.refresh_internet();
}

/// The role a device had when it was paired may have changed since.
async fn learn_worker(inner: Arc<Inner>, peer: PeerId) {
    let target = WorkerTarget::Peer(peer.clone());
    let Some(worker) = inner.endpoint(&target) else { return };
    if inner.refresh_info(&target, &worker).await.is_err() {
        return;
    }
    let learned = inner.with_store(move |s| {
        let mut record = s.db.peer(&peer)?;
        if !record.roles.worker && !record.revoked {
            record.roles.worker = true;
            s.db.save_peer(&record)?;
        }
        Ok(())
    });
    if let Err(e) = learned.await {
        tracing::warn!(code = ?e.code, "a worker's role could not be saved: {e}");
    }
}

async fn follow_connections(inner: Arc<Inner>, node: Node, mut events: Receiver<ConnectionEvent>) {
    loop {
        match events.recv().await {
            Ok(event) => inner.connection_changed(&node, event).await,
            Err(RecvError::Lagged(_)) => {
                for peer in inner.devices().await.unwrap_or_default() {
                    inner.record_connection(&peer.id, node.is_connected(&peer.id), None).await;
                }
                inner.poke();
            }
            Err(RecvError::Closed) => return,
        }
    }
}
