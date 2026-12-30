mod router;
#[cfg(test)]
mod tests;

use frameport_rendezvous::{Client, MAX_MESSAGE, PATH, Server, proof, public_ip};
use futures_util::{SinkExt, StreamExt};
use ring::{
    rand::{SecureRandom, SystemRandom},
    signature,
};
use router::{CAP, Router};
use std::{cell::RefCell, env, io, net::Ipv4Addr, rc::Rc, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::{Notify, Semaphore, mpsc},
    task::LocalSet,
    time::{Instant, sleep_until, timeout},
};
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{
        Message,
        handshake::{
            machine::TryParse,
            server::{Request, create_response, write_response},
        },
        protocol::{Role, WebSocketConfig},
    },
};

type Socket = WebSocketStream<TcpStream>;
const SHORT: Duration = Duration::from_secs(5);

struct State {
    host: String,
    allowed: Vec<String>,
    routes: RefCell<Router>,
    changed: Notify,
    // At most 128 distinct sources can reserve slots during a minute.
    sources: RefCell<Vec<(Ipv4Addr, Instant, u16)>>,
}

impl State {
    fn admit(&self, ip: Ipv4Addr) -> bool {
        let now = Instant::now();
        let mut sources = self.sources.borrow_mut();
        sources.retain(|r| r.1 > now);
        if let Some(r) = sources.iter_mut().find(|r| r.0 == ip) {
            if r.2 >= 120 {
                return false;
            }
            r.2 += 1;
        } else if sources.len() < 128 {
            sources.push((ip, now + Duration::from_secs(60), 1));
        } else {
            return false;
        }
        true
    }
    async fn expire(&self) {
        loop {
            let deadline = self.routes.borrow().deadline();
            match deadline {
                Some(at) => tokio::select! {
                    _ = sleep_until(at) => self.routes.borrow_mut().expire(),
                    _ = self.changed.notified() => {}
                },
                None => self.changed.notified().await,
            }
        }
    }
}

fn identity(host: &str, nonce: &str, key: &str, sig: &str) -> Option<String> {
    let key: [u8; 32] = hex::decode(key).ok()?.try_into().ok()?;
    // RFC 8410 SubjectPublicKeyInfo, matching the desktop certificate identity.
    let mut der = [0u8; 44];
    der[..12].copy_from_slice(&[0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00]);
    der[12..].copy_from_slice(&key);
    let id = format!("peer_{}", blake3::hash(&der).to_hex());
    signature::UnparsedPublicKey::new(&signature::ED25519, key)
        .verify(&proof(host, nonce, &id), &hex::decode(sig).ok()?)
        .ok()?;
    Some(id)
}

async fn send(ws: &mut Socket, msg: &Server) -> Option<()> {
    let data = serde_json::to_string(msg).ok()?;
    timeout(SHORT, ws.send(Message::text(data))).await.ok()?.ok()
}

fn source(req: &Request) -> Option<Ipv4Addr> {
    let mut headers = req.headers().get_all("x-real-ip").iter();
    let ip = headers.next()?.to_str().ok()?.parse().ok()?;
    (headers.next().is_none() && public_ip(ip)).then_some(ip)
}

async fn upgrade(mut tcp: TcpStream, state: &State) -> Option<(Socket, Ipv4Addr)> {
    let mut buf = Vec::with_capacity(1024);
    let mut limited = (&mut tcp).take(8192);
    let req = loop {
        if limited.read_buf(&mut buf).await.ok()? == 0 {
            return None;
        }
        if buf.windows(4).any(|s| s == b"\r\n\r\n") {
            let (len, req) = Request::try_parse(&buf).ok()??;
            if len != buf.len() {
                return None;
            }
            break req;
        }
    };
    if req.uri() == "/healthz" {
        tcp.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\nok\n").await.ok()?;
        return None;
    }
    if req.uri() != PATH || req.headers().contains_key("origin") {
        return None;
    }
    let ip = source(&req)?;
    if !state.admit(ip) {
        return None;
    }
    let response = create_response(&req).ok()?;
    buf.clear();
    write_response(&mut buf, &response).ok()?;
    tcp.write_all(&buf).await.ok()?;
    let config = WebSocketConfig::default()
        .read_buffer_size(MAX_MESSAGE)
        .write_buffer_size(0)
        .max_write_buffer_size(4096)
        .max_frame_size(Some(MAX_MESSAGE))
        .max_message_size(Some(MAX_MESSAGE));
    Some((WebSocketStream::from_raw_socket(tcp, Role::Server, Some(config)).await, ip))
}

async fn authenticate(tcp: TcpStream, state: &State) -> Option<(Socket, Ipv4Addr, String)> {
    let (mut ws, ip) = upgrade(tcp, state).await?;
    let mut bytes = [0; 32];
    SystemRandom::new().fill(&mut bytes).ok()?;
    let nonce = hex::encode(bytes);
    send(&mut ws, &Server::Challenge { nonce: nonce.clone() }).await?;
    let Message::Text(data) = ws.next().await?.ok()? else { return None };
    let Client::Authenticate { public_key, signature } = serde_json::from_str(&data).ok()? else {
        return None;
    };
    let id = identity(&state.host, &nonce, &public_key, &signature)?;
    if !state.allowed.contains(&id) {
        return None;
    }
    Some((ws, ip, id))
}

async fn connection(tcp: TcpStream, state: Rc<State>, permit: tokio::sync::OwnedSemaphorePermit) {
    let Ok(Some((mut ws, ip, id))) = timeout(SHORT, authenticate(tcp, &state)).await else { return };
    drop(permit);
    let (tx, mut rx) = mpsc::channel(2);
    let Some(s) = state.routes.borrow_mut().register(id, ip, tx) else { return };
    if send(&mut ws, &Server::Ready { ip }).await.is_some() {
        let mut idle = Instant::now() + Duration::from_secs(180);
        let mut window = Instant::now();
        let mut messages = 0;
        loop {
            tokio::select! {
                _ = sleep_until(idle) => break,
                msg = rx.recv() => {
                    let Some(msg) = msg else { break };
                    if send(&mut ws, &msg).await.is_none() { break }
                }
                event = ws.next() => {
                    if window.elapsed() >= Duration::from_secs(1) {
                        window = Instant::now();
                        messages = 0;
                    }
                    messages += 1;
                    if messages > 24 { break }
                    idle = Instant::now() + Duration::from_secs(180);
                    match event {
                        Some(Ok(Message::Ping(_))) => {
                            if !matches!(timeout(SHORT, ws.flush()).await, Ok(Ok(()))) { break }
                        }
                        Some(Ok(Message::Text(data))) => {
                            let Ok(msg) = serde_json::from_str(&data) else { break };
                            if !state.routes.borrow_mut().handle(s, msg) { break }
                            state.changed.notify_one();
                        }
                        _ => break,
                    }
                }
            }
        }
    }
    state.routes.borrow_mut().remove(s);
    state.changed.notify_one();
}

async fn serve(listener: TcpListener, host: String, allowed: Vec<String>) -> io::Result<()> {
    let state = Rc::new(State {
        host,
        allowed,
        routes: RefCell::default(),
        changed: Notify::new(),
        sources: RefCell::default(),
    });
    let timer = state.clone();
    tokio::task::spawn_local(async move { timer.expire().await });
    let pending = Arc::new(Semaphore::new(8));
    let total = Arc::new(Semaphore::new(CAP + 8));
    loop {
        let (tcp, _) = listener.accept().await?;
        let Ok(all) = total.clone().try_acquire_owned() else { continue };
        let Ok(permit) = pending.clone().try_acquire_owned() else { continue };
        let state = state.clone();
        tokio::task::spawn_local(async move {
            let _slot = all;
            connection(tcp, state, permit).await;
        });
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> io::Result<()> {
    let host = env::var("COORDINATOR_HOST")
        .or_else(|_| env::var("RAILWAY_PUBLIC_DOMAIN"))
        .expect("Set COORDINATOR_HOST");
    assert!(!host.is_empty() && host.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'.')));
    let allowed: Vec<_> = env::var("ALLOWED_PEERS")
        .unwrap_or_default()
        .split([',', ' ', '\n', '\r'])
        .filter(|p| !p.is_empty())
        .map(String::from)
        .collect();
    assert!(
        allowed.len() <= CAP
            && allowed.iter().all(|p| p
                .strip_prefix("peer_")
                .is_some_and(|id| id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()))),
        "Invalid ALLOWED_PEERS"
    );
    let port = env::var("PORT").unwrap_or_else(|_| "8080".into()).parse::<u16>().expect("Invalid PORT");
    let listener = TcpListener::bind((Ipv4Addr::UNSPECIFIED, port)).await?;
    LocalSet::new().run_until(serve(listener, host, allowed)).await
}
