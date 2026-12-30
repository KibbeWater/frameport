use super::*;
use frameport_rendezvous::Client::*;
use ring::signature::{Ed25519KeyPair, KeyPair};
use router::PER_IP;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

fn test_key(seed: u8) -> (Ed25519KeyPair, String) {
    let pair = Ed25519KeyPair::from_seed_unchecked(&[seed; 32]).unwrap();
    let mut der = hex::decode("302a300506032b6570032100").unwrap();
    der.extend(pair.public_key().as_ref());
    let id = format!("peer_{}", blake3::hash(&der));
    (pair, id)
}

async fn read(ws: &mut Socket) -> Server {
    let msg = timeout(SHORT, ws.next()).await.unwrap().unwrap().unwrap();
    serde_json::from_str(msg.to_text().unwrap()).unwrap()
}
async fn write(ws: &mut Socket, msg: Client) {
    ws.send(Message::text(serde_json::to_string(&msg).unwrap())).await.unwrap();
}
async fn login(addr: std::net::SocketAddr, seed: u8) -> Socket {
    let (key, id) = test_key(seed);
    let mut req = format!("ws://{addr}{PATH}").into_client_request().unwrap();
    req.headers_mut().insert("x-real-ip", format!("11.0.0.{seed}").parse().unwrap());
    let tcp = TcpStream::connect(addr).await.unwrap();
    let (mut ws, _) = tokio_tungstenite::client_async(req, tcp).await.unwrap();
    let Server::Challenge { nonce } = read(&mut ws).await else { panic!() };
    let signature = hex::encode(key.sign(&proof("example.org", &nonce, &id)));
    write(&mut ws, Authenticate { public_key: hex::encode(key.public_key()), signature }).await;
    ws
}
async fn start() -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::task::spawn_local(serve(listener, "example.org".into()));
    addr
}

#[tokio::test]
async fn authenticated_introduction_over_websockets() {
    LocalSet::new()
        .run_until(async {
            let addr = start().await;
            let mut http = TcpStream::connect(addr).await.unwrap();
            http.write_all(b"GET /healthz HTTP/1.1\r\nHost: localhost\r\n\r\n").await.unwrap();
            let mut status = String::new();
            http.read_to_string(&mut status).await.unwrap();
            assert!(status.starts_with("HTTP/1.1 200"));
            // Any device with a valid signature may register.
            let mut stranger = login(addr, 3).await;
            assert!(matches!(read(&mut stranger).await, Server::Ready { .. }));
            let mut a = login(addr, 1).await;
            let mut b = login(addr, 2).await;
            assert!(matches!(read(&mut a).await, Server::Ready { .. }));
            assert!(matches!(read(&mut b).await, Server::Ready { .. }));
            let invitation = "af".repeat(16);
            write(&mut b, Publish { invitation: invitation.clone(), seconds: 120 }).await;
            assert!(matches!(read(&mut b).await, Server::Published { .. }));
            write(&mut a, Join { invitation, request: 7 }).await;
            let Server::Offer { attempt, peer, .. } = read(&mut b).await else { panic!() };
            assert_eq!(peer, test_key(1).1);
            write(&mut b, Accept { attempt }).await;
            assert!(matches!(read(&mut a).await, Server::Gather { request: Some(7), .. }));
            assert!(matches!(read(&mut b).await, Server::Gather { request: None, .. }));
            write(&mut a, Candidate { attempt, port: 3456 }).await;
            write(&mut b, Candidate { attempt, port: 4567 }).await;
            for (ws, expected) in [(&mut a, "11.0.0.2:4567"), (&mut b, "11.0.0.1:3456")] {
                let Server::Introduce { address, .. } = read(ws).await else { panic!() };
                assert_eq!(address.to_string(), expected);
            }
        })
        .await;
}

#[test]
fn rejects_replay_and_untrusted_addresses() {
    let (key, id) = test_key(4);
    let public = hex::encode(key.public_key());
    let sig = hex::encode(key.sign(&proof("example.org", "first", &id)));
    assert_eq!(identity("example.org", "first", &public, &sig), Some(id));
    assert!(identity("example.org", "second", &public, &sig).is_none());
    assert!(identity("wrong.example", "first", &public, &sig).is_none());
    let mut req = Request::new(());
    for ip in ["127.0.0.1", "10.0.0.1", "100.64.1.1", "::1", "169.254.169.254", "255.255.255.255"] {
        req.headers_mut().insert("x-real-ip", ip.parse().unwrap());
        assert!(source(&req).is_none());
    }
    req.headers_mut().insert("x-real-ip", "11.0.0.1".parse().unwrap());
    req.headers_mut().append("x-real-ip", "11.0.0.2".parse().unwrap());
    assert!(source(&req).is_none());
}

#[tokio::test(start_paused = true)]
async fn replacement_expiry_cancellation_and_rate_limits() {
    let mut r = Router::default();
    let (tx, mut a) = mpsc::channel(2);
    let s = r.register("a".into(), Ipv4Addr::LOCALHOST, tx).unwrap();
    let (tx, mut b) = mpsc::channel(2);
    let t = r.register("b".into(), Ipv4Addr::LOCALHOST, tx).unwrap();
    let connect = || Connect { peer: "b".into(), request: 1 };
    r.handle(s, connect());
    let Server::Offer { attempt, .. } = b.try_recv().unwrap() else { panic!() };
    r.handle(s, Accept { attempt });
    assert!(a.try_recv().is_err());
    r.handle(s, Cancel { request: 1 });
    assert!(matches!(a.try_recv(), Ok(Server::Unavailable { .. })));
    assert!(matches!(b.try_recv(), Ok(Server::Closed { .. })));
    r.handle(s, connect());
    tokio::time::advance(Duration::from_secs(11)).await;
    r.expire();
    assert!(matches!(a.try_recv(), Ok(Server::Unavailable { .. })));
    let (tx, _rx) = mpsc::channel(2);
    r.register("b".into(), Ipv4Addr::LOCALHOST, tx).unwrap();
    assert!(!r.handle(t, Accept { attempt }));
    for _ in 0..8 {
        r.handle(s, Connect { peer: "absent".into(), request: 3 });
        assert!(matches!(a.try_recv(), Ok(Server::Unavailable { .. })));
    }
    r.handle(s, connect());
    assert!(matches!(a.try_recv(), Ok(Server::Busy { .. })));
    tokio::time::advance(Duration::from_secs(61)).await;
    r.expire();
    assert!(r.deadline().is_none());
}

#[tokio::test]
async fn full_capacity_and_churn() {
    LocalSet::new()
        .run_until(async {
            let addr = start().await;
            let mut sockets = vec![];
            for seed in 1..=CAP as u8 {
                let mut socket = login(addr, seed).await;
                assert!(matches!(read(&mut socket).await, Server::Ready { .. }));
                sockets.push(socket);
            }
            let seconds = env::var("IDLE_TEST_SECONDS").ok().and_then(|v| v.parse().ok()).unwrap_or(0);
            tokio::time::sleep(Duration::from_secs(seconds)).await;
            for mut socket in sockets {
                socket.send(Message::Ping(Default::default())).await.unwrap();
                assert!(matches!(socket.next().await, Some(Ok(Message::Pong(_)))));
            }
        })
        .await;
    let mut r = Router::default();
    for _ in 0..10000 {
        let (tx, _rx) = mpsc::channel(2);
        let s = r.register("a".into(), Ipv4Addr::LOCALHOST, tx).unwrap();
        r.remove(s);
    }
    assert!(r.deadline().is_none());
}

#[tokio::test(start_paused = true)]
async fn expired_invitations_and_slow_readers_release_their_slots() {
    let mut router = Router::default();
    let (a, mut rx) = mpsc::channel(2);
    let caller = router.register("caller".into(), Ipv4Addr::LOCALHOST, a).unwrap();
    let (b, mut stalled) = mpsc::channel(2);
    let listener = router.register("worker".into(), Ipv4Addr::LOCALHOST, b).unwrap();
    let invitation = "ab".repeat(16);
    router.handle(listener, Publish { invitation: invitation.clone(), seconds: 2 });
    tokio::time::advance(Duration::from_secs(3)).await;
    router.handle(caller, Join { invitation, request: 1 });
    assert!(matches!(rx.try_recv(), Ok(Server::Unavailable { request: 1 })));
    // The undrained publication and first offer fill the worker's queue.
    for request in 2..=3 {
        router.handle(caller, Connect { peer: "worker".into(), request });
    }
    assert!(stalled.is_closed());
    assert!(matches!(stalled.try_recv(), Ok(Server::Published { .. })));
    for _ in 0..2 {
        assert!(matches!(rx.try_recv(), Ok(Server::Unavailable { .. })));
    }
    assert!(!router.handle(listener, Withdraw));
    tokio::time::advance(Duration::from_secs(61)).await;
    router.expire();
    assert!(router.deadline().is_none());
}

#[test]
fn one_address_cannot_fill_the_service_or_reset_its_budget() {
    let mut r = Router::default();
    let ip = Ipv4Addr::new(11, 0, 0, 1);
    let mut keep = vec![];
    let sessions: Vec<_> = (0..PER_IP)
        .map(|i| {
            let (tx, rx) = mpsc::channel(64);
            keep.push(rx);
            r.register(format!("k{i}"), ip, tx).unwrap()
        })
        .collect();
    let (tx, _rx) = mpsc::channel(2);
    assert!(r.register("extra".into(), ip, tx.clone()).is_none());
    assert!(r.register("other".into(), Ipv4Addr::new(11, 0, 0, 2), tx).is_some());
    // Fresh keys from one address share its budget of 30 offers a minute.
    let mut busy = 0;
    for (n, s) in sessions.iter().cycle().take(40).enumerate() {
        r.handle(*s, Connect { peer: "absent".into(), request: n as u64 });
        let rx = &mut keep[n % PER_IP];
        if matches!(rx.try_recv(), Ok(Server::Busy { .. })) {
            busy += 1;
        }
    }
    assert_eq!(busy, 10);
}
