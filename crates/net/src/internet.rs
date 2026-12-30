//! One outbound signaling connection for a device, only while there is demand.
//! The coordinator supplies a route. The peer protocol still decides trust.
use crate::{DeviceCard, Node, PendingPairing, node::Inner};
use frameport_core::{Error, PeerId, Result, traits::unavailable};
use frameport_rendezvous::{Client, MAX_MESSAGE, PATH, Server, public_ip};
use futures::{SinkExt, StreamExt};
use std::{
    collections::HashSet,
    net::Ipv4Addr,
    sync::{Arc, Mutex, Weak},
    time::Duration,
};
use tokio::{
    net::TcpStream,
    sync::{mpsc, oneshot, watch},
    task::AbortHandle,
    time::{Instant, sleep_until, timeout},
};
use tokio_tungstenite::{
    Connector, MaybeTlsStream, WebSocketStream, client_async_tls_with_config,
    tungstenite::{Message, protocol::WebSocketConfig},
};

type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;
type Route = (PeerId, String);
type Answer = oneshot::Sender<Result<Route>>;
#[derive(Default)]
pub(crate) struct Internet(Mutex<Option<Handle>>);
struct Handle {
    tx: mpsc::Sender<Command>,
    listening: watch::Sender<HashSet<PeerId>>,
    task: AbortHandle,
}
impl Drop for Handle {
    fn drop(&mut self) {
        self.task.abort()
    }
}
enum Command {
    Publish(String, oneshot::Sender<Result<()>>),
    Dial(Client, Answer),
}
fn offline() -> Error {
    unavailable("Could not reach the coordinator. Check the connection and the coordinator host.")
}
fn missing() -> Error {
    unavailable("The other device is unavailable or the invitation expired.")
}

impl Node {
    pub fn configure_internet(&self, host: &str, peers: HashSet<PeerId>) {
        let mut slot = self.0.internet.0.lock().unwrap();
        if host.is_empty() || self.0.config.listen.ip().is_loopback() {
            *slot = None;
            return;
        }
        if let Some(h) = slot.as_ref() {
            h.listening.send_if_modified(|old| {
                if *old == peers {
                    false
                } else {
                    *old = peers;
                    true
                }
            });
            return;
        }
        let (tx, rx) = mpsc::channel(8);
        let (listening, watch) = watch::channel(peers);
        let task = tokio::spawn(run(Arc::downgrade(&self.0), host.into(), rx, watch)).abort_handle();
        *slot = Some(Handle { tx, listening, task });
    }
    pub fn refresh_internet(&self) {
        if let Some(h) = self.0.internet.0.lock().unwrap().as_ref() {
            h.listening.send_modify(|_| {});
        }
    }
    pub async fn internet_listen(&self, card: DeviceCard) -> Result<PendingPairing> {
        let id = hex::encode(rand::random::<[u8; 16]>());
        let mut pending = self.listen_for(card, Some(id.clone()))?;
        pending.addresses = vec![format!("fp1-{id}")];
        let (tx, rx) = oneshot::channel();
        self.0.internet.queue(Command::Publish(id, tx))?;
        timeout(Duration::from_secs(22), rx).await.map_err(|_| offline())?.map_err(|_| offline())??;
        Ok(pending)
    }
}
impl Internet {
    pub fn stop(&self) {
        self.0.lock().unwrap().take();
    }
    fn queue(&self, cmd: Command) -> Result<()> {
        self.0
            .lock()
            .unwrap()
            .as_ref()
            .ok_or_else(|| Error::invalid("Enable internet pairing in settings first."))?
            .tx
            .try_send(cmd)
            .map_err(|_| offline())
    }
    async fn request(&self, cmd: Client) -> Result<Route> {
        let (tx, rx) = oneshot::channel();
        self.queue(Command::Dial(cmd, tx))?;
        timeout(Duration::from_secs(38), rx).await.map_err(|_| missing())?.map_err(|_| offline())?
    }
    pub async fn join(&self, id: &str) -> Result<Route> {
        if id.len() != 32 || !id.bytes().all(|c| c.is_ascii_hexdigit()) {
            return Err(Error::invalid("Invalid invitation."));
        }
        self.request(Client::Join { invitation: id.into(), request: rand::random() }).await
    }
    pub async fn connect(&self, id: &PeerId) -> Result<String> {
        let (peer, addr) =
            self.request(Client::Connect { peer: id.to_string(), request: rand::random() }).await?;
        if peer != *id {
            return Err(missing());
        }
        Ok(addr)
    }
}
async fn send(ws: &mut Ws, msg: Client) -> Result<()> {
    let data = serde_json::to_string(&msg).map_err(|_| offline())?;
    timeout(Duration::from_secs(5), ws.send(Message::text(data)))
        .await
        .map_err(|_| offline())?
        .map_err(|_| offline())
}
async fn read(ws: &mut Ws) -> Result<Server> {
    match ws.next().await {
        Some(Ok(Message::Text(data))) => serde_json::from_str(&data).map_err(|_| offline()),
        _ => Err(offline()),
    }
}
async fn open(node: &Inner, host: &str) -> Result<(Ws, Ipv4Addr)> {
    let addr = tokio::net::lookup_host((host, 443))
        .await
        .map_err(|_| offline())?
        .find(|a| a.is_ipv4())
        .ok_or_else(offline)?;
    let tcp = TcpStream::connect(addr).await.map_err(|_| offline())?;
    let tls =
        rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()
            .map_err(|_| offline())?
            .with_root_certificates(rustls::RootCertStore::from_iter(
                webpki_roots::TLS_SERVER_ROOTS.iter().cloned(),
            ))
            .with_no_client_auth();
    let config = WebSocketConfig::default()
        .read_buffer_size(MAX_MESSAGE)
        .write_buffer_size(0)
        .max_write_buffer_size(4096)
        .max_frame_size(Some(MAX_MESSAGE))
        .max_message_size(Some(MAX_MESSAGE));
    let (mut ws, _) = client_async_tls_with_config(
        format!("wss://{host}{PATH}"),
        tcp,
        Some(config),
        Some(Connector::Rustls(Arc::new(tls))),
    )
    .await
    .map_err(|_| offline())?;
    let Server::Challenge { nonce } = read(&mut ws).await? else { return Err(offline()) };
    send(&mut ws, node.identity.authenticate(host, &nonce)?).await?;
    let Server::Ready { ip } = read(&mut ws).await? else { return Err(offline()) };
    Ok((ws, ip))
}

async fn run(
    weak: Weak<Inner>,
    host: String,
    mut rx: mpsc::Receiver<Command>,
    mut peers: watch::Receiver<HashSet<PeerId>>,
) {
    let mut delay = 1u64;
    let mut command = None;
    loop {
        if peers.borrow().is_empty() && command.is_none() {
            tokio::select! {
                c = rx.recv() => {
                    let Some(c) = c else { return };
                    command = Some(c);
                }
                _ = peers.changed() => continue,
            }
        }
        let Some(node) = weak.upgrade() else { return };
        if let Ok(Ok((mut ws, ip))) = timeout(Duration::from_secs(15), open(&node, &host)).await {
            delay = 1;
            let mut session = Session::default();
            let result = session.drive(&node, &mut ws, ip, &mut rx, &mut peers, command.take()).await;
            if let Some(id) = session.published
                && node.pairing.invitation().as_ref() == Some(&id)
            {
                node.pairing.cancel();
            }
            if result.is_ok() {
                continue;
            }
        }
        drop(node);
        command = None;
        let wait = Duration::from_millis(delay * 500 + rand::random::<u64>() % (delay * 500));
        tokio::select! {
            _ = tokio::time::sleep(wait) => delay = (delay * 2).min(300),
            c = rx.recv() => {
                let Some(c) = c else { return };
                command = Some(c);
            }
            _ = peers.changed() => {}
        }
    }
}

struct Dial {
    request: u64,
    attempt: Option<u64>,
    reply: Answer,
    deadline: Instant,
}
struct Offer {
    attempt: u64,
    peer: PeerId,
    invitation: Option<String>,
    deadline: Instant,
}
#[derive(Default)]
struct Session {
    publishing: Option<oneshot::Sender<Result<()>>>,
    published: Option<String>,
    dial: Option<Dial>,
    offer: Option<Offer>,
}

impl Session {
    async fn command(&mut self, node: &Inner, ws: &mut Ws, cmd: Command) -> Result<()> {
        match cmd {
            Command::Publish(invitation, reply) => {
                if reply.is_closed() || node.pairing.invitation().as_ref() != Some(&invitation) {
                    return Ok(());
                }
                self.publishing = Some(reply);
                self.published = Some(invitation.clone());
                send(ws, Client::Publish { invitation, seconds: 120 }).await
            }
            Command::Dial(msg, reply) => {
                if reply.is_closed() {
                    return Ok(());
                }
                if self.dial.is_some() {
                    let _ = reply.send(Err(missing()));
                    return Ok(());
                }
                let request = match &msg {
                    Client::Connect { request, .. } | Client::Join { request, .. } => *request,
                    _ => unreachable!(),
                };
                self.dial = Some(Dial {
                    request,
                    reply,
                    attempt: None,
                    deadline: Instant::now() + Duration::from_secs(21),
                });
                send(ws, msg).await
            }
        }
    }
    async fn drive(
        &mut self,
        node: &Inner,
        ws: &mut Ws,
        ip: Ipv4Addr,
        rx: &mut mpsc::Receiver<Command>,
        peers: &mut watch::Receiver<HashSet<PeerId>>,
        first: Option<Command>,
    ) -> Result<()> {
        if let Some(c) = first {
            self.command(node, ws, c).await?
        }
        let mut ping = Instant::now() + Duration::from_secs(120);
        let mut awaiting = false;
        loop {
            let now = Instant::now();
            if self.published.is_some() && self.published != node.pairing.invitation() {
                self.published = None;
                self.publishing = None;
                send(ws, Client::Withdraw).await?;
            }
            if self.dial.as_ref().is_some_and(|d| d.deadline <= now || d.reply.is_closed()) {
                let d = self.dial.take().unwrap();
                send(ws, Client::Cancel { request: d.request }).await?;
            }
            if self.offer.as_ref().is_some_and(|o| o.deadline <= now || !o.valid(node, &peers.borrow())) {
                let o = self.offer.take().unwrap();
                send(ws, Client::Decline { attempt: o.attempt }).await?;
            }
            if self.dial.is_none() && self.published.is_none() && peers.borrow().is_empty() {
                return Ok(());
            }
            let next =
                [Some(ping), self.dial.as_ref().map(|d| d.deadline), self.offer.as_ref().map(|o| o.deadline)]
                    .into_iter()
                    .flatten()
                    .min()
                    .unwrap();
            tokio::select! {
                _ = sleep_until(next) => {
                    if Instant::now() >= ping {
                        if awaiting { return Err(offline()) }
                        timeout(Duration::from_secs(5), ws.send(Message::Ping(Default::default())))
                            .await.map_err(|_| offline())?.map_err(|_| offline())?;
                        awaiting = true;
                        ping = Instant::now() + Duration::from_secs(30);
                    }
                }
                _ = peers.changed() => {}
                c = rx.recv() => self.command(node, ws, c.ok_or_else(offline)?).await?,
                msg = ws.next() => {
                    awaiting = false;
                    ping = Instant::now() + Duration::from_secs(120);
                    match msg {
                        Some(Ok(Message::Pong(_))) => {}
                        Some(Ok(Message::Text(data))) => {
                            let msg = serde_json::from_str(&data).map_err(|_| offline())?;
                            self.event(node, ws, ip, peers, msg).await?;
                        }
                        _ => return Err(offline()),
                    }
                }
            }
        }
    }
    async fn event(
        &mut self,
        node: &Inner,
        ws: &mut Ws,
        ip: Ipv4Addr,
        peers: &watch::Receiver<HashSet<PeerId>>,
        msg: Server,
    ) -> Result<()> {
        match msg {
            Server::Published { invitation } if self.published.as_ref() == Some(&invitation) => {
                if let Some(reply) = self.publishing.take() {
                    let _ = reply.send(Ok(()));
                }
            }
            Server::Offer { attempt, peer, invitation } => {
                let offer = Offer {
                    attempt,
                    peer: peer.into(),
                    invitation,
                    deadline: Instant::now() + Duration::from_secs(20),
                };
                if self.offer.is_none() && offer.valid(node, &peers.borrow()) {
                    self.offer = Some(offer);
                    send(ws, Client::Accept { attempt }).await?;
                } else {
                    send(ws, Client::Decline { attempt }).await?;
                }
            }
            Server::Gather { attempt, request } => {
                if let Some(request) = request {
                    let Some(d) = self.dial.as_mut().filter(|d| d.request == request) else { return Ok(()) };
                    d.attempt = Some(attempt);
                } else if self.offer.as_ref().is_none_or(|o| o.attempt != attempt) {
                    return Ok(());
                }
                let mapped = timeout(Duration::from_secs(6), node.udp.mapped()).await.ok().flatten();
                if let Some(addr) = mapped.filter(|a| *a.ip() == ip && a.port() > 1023) {
                    send(ws, Client::Candidate { attempt, port: addr.port() }).await?;
                } else {
                    send(ws, Client::Decline { attempt }).await?;
                    if let Some(d) = self.dial.take_if(|d| d.attempt == Some(attempt)) {
                        let _ =
                            d.reply.send(Err(unavailable("No matching public UDP route. Try a LAN or VPN.")));
                    }
                }
            }
            Server::Introduce { attempt, peer, address } => {
                if !public_ip(*address.ip())
                    || address.port() <= 1023
                    || *address.ip() == ip
                    || if_addrs::get_if_addrs()?.iter().any(|a| a.ip() == *address.ip())
                {
                    return Err(missing());
                }
                if let Some(d) = self.dial.take_if(|d| d.attempt == Some(attempt)) {
                    let _ = d.reply.send(Ok((peer.into(), address.to_string())));
                } else if let Some(o) = self.offer.take_if(|o| o.attempt == attempt)
                    && o.peer.as_str() == peer
                    && o.valid(node, &peers.borrow())
                {
                    if let Some(id) = o.invitation
                        && !node.pairing.expect(&id, o.peer)
                    {
                        return Ok(());
                    }
                    for _ in 0..3 {
                        node.udp.punch(address);
                        tokio::time::sleep(Duration::from_millis(40)).await;
                    }
                }
            }
            Server::Closed { attempt } => {
                self.offer.take_if(|o| o.attempt == attempt);
            }
            Server::Unavailable { request } | Server::Busy { request } => {
                if let Some(d) = self.dial.take_if(|d| d.request == request) {
                    let _ = d.reply.send(Err(missing()));
                }
            }
            _ => return Err(offline()),
        }
        Ok(())
    }
}
impl Offer {
    fn valid(&self, node: &Inner, peers: &HashSet<PeerId>) -> bool {
        match &self.invitation {
            Some(id) => node.pairing.invitation().as_ref() == Some(id),
            None => peers.contains(&self.peer) && node.trust(&self.peer).is_ok(),
        }
    }
}
