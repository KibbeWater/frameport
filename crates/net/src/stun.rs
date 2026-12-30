//! Let Quinn remain the sole reader. Only intercept a STUN response from
//! the server we contacted with our current random transaction ID.
use quinn::{
    AsyncUdpSocket, Runtime, UdpPoller,
    udp::{RecvMeta, Transmit},
};
use std::{
    io::{self, IoSliceMut},
    net::{Ipv4Addr, SocketAddr, SocketAddrV4},
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll},
    time::Duration,
};
use tokio::sync::oneshot;

#[derive(Debug)]
struct Query {
    source: SocketAddr,
    transaction: [u8; 12],
    answer: oneshot::Sender<SocketAddrV4>,
}
#[derive(Debug)]
pub(crate) struct Socket {
    udp: Arc<dyn AsyncUdpSocket>,
    pending: Mutex<Option<Query>>,
}

impl Socket {
    pub fn new(socket: std::net::UdpSocket) -> io::Result<Arc<Self>> {
        Ok(Arc::new(Self { udp: quinn::TokioRuntime.wrap_udp_socket(socket)?, pending: Mutex::default() }))
    }
    fn address(&self, v4: SocketAddrV4) -> SocketAddr {
        if self.local_addr().is_ok_and(|a| a.is_ipv6()) {
            SocketAddr::new(v4.ip().to_ipv6_mapped().into(), v4.port())
        } else {
            v4.into()
        }
    }
    fn send(&self, destination: SocketAddr, contents: &[u8]) {
        let _ = self.udp.try_send(&Transmit {
            destination,
            contents,
            ecn: None,
            segment_size: None,
            src_ip: None,
        });
    }
    pub fn punch(&self, remote: SocketAddrV4) {
        self.send(self.address(remote), b"fp");
    }
    pub async fn mapped(&self) -> Option<SocketAddrV4> {
        let server =
            tokio::net::lookup_host(("stun.cloudflare.com", 3478)).await.ok()?.find_map(
                |addr| match addr {
                    SocketAddr::V4(v) if frameport_rendezvous::public_ip(*v.ip()) => Some(v),
                    _ => None,
                },
            )?;
        self.query(server).await
    }
    async fn query(&self, server: SocketAddrV4) -> Option<SocketAddrV4> {
        let source = self.address(server);
        let transaction: [u8; 12] = rand::random();
        let mut bytes = [0u8; 20];
        bytes[..8].copy_from_slice(&[0, 1, 0, 0, 0x21, 0x12, 0xa4, 0x42]);
        bytes[8..].copy_from_slice(&transaction);
        let (answer, mut rx) = oneshot::channel();
        *self.pending.lock().unwrap() = Some(Query { source, transaction, answer });
        for delay in [500, 1000, 2000] {
            self.send(source, &bytes);
            if let Ok(result) = tokio::time::timeout(Duration::from_millis(delay), &mut rx).await {
                return result.ok();
            }
        }
        self.pending.lock().unwrap().take();
        None
    }
}

fn parse(data: &[u8], id: &[u8; 12]) -> Option<SocketAddrV4> {
    if data.len() < 20
        || data[..2] != [1, 1]
        || data[4..8] != [0x21, 0x12, 0xa4, 0x42]
        || data[8..20] != *id
        || u16::from_be_bytes([data[2], data[3]]) as usize != data.len() - 20
    {
        return None;
    }
    let mut attrs = &data[20..];
    while attrs.len() >= 4 {
        let n = u16::from_be_bytes([attrs[2], attrs[3]]) as usize;
        let v = attrs.get(4..4 + n)?;
        if attrs[..2] == [0, 0x20] && n == 8 && v[1] == 1 {
            let port = u16::from_be_bytes([v[2], v[3]]) ^ 0x2112;
            let ip = Ipv4Addr::from(u32::from_be_bytes(v[4..].try_into().ok()?) ^ 0x2112a442);
            return Some(SocketAddrV4::new(ip, port));
        }
        attrs = attrs.get(4 + n.next_multiple_of(4)..)?;
    }
    None
}

impl AsyncUdpSocket for Socket {
    fn create_io_poller(self: Arc<Self>) -> Pin<Box<dyn UdpPoller>> {
        self.udp.clone().create_io_poller()
    }
    fn try_send(&self, t: &Transmit<'_>) -> io::Result<()> {
        self.udp.try_send(t)
    }
    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.udp.local_addr()
    }
    fn max_transmit_segments(&self) -> usize {
        self.udp.max_transmit_segments()
    }
    fn max_receive_segments(&self) -> usize {
        self.udp.max_receive_segments()
    }
    fn may_fragment(&self) -> bool {
        self.udp.may_fragment()
    }
    fn poll_recv(
        &self,
        cx: &mut Context<'_>,
        bufs: &mut [IoSliceMut<'_>],
        meta: &mut [RecvMeta],
    ) -> Poll<io::Result<usize>> {
        let n = std::task::ready!(self.udp.poll_recv(cx, bufs, meta))?;
        for (m, b) in meta.iter_mut().zip(bufs).take(n) {
            if m.len >= 20 && b[..2] == [1, 1] {
                let mut pending = self.pending.lock().unwrap();
                if let Some(q) = pending.as_ref()
                    && q.source.port() == m.addr.port()
                    && q.source.ip().to_canonical() == m.addr.ip().to_canonical()
                    && let Some(mapped) = parse(&b[..m.len], &q.transaction)
                {
                    let _ = pending.take().unwrap().answer.send(mapped);
                    m.len = 0;
                }
            }
        }
        Poll::Ready(Ok(n))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn lookup_uses_peer_port_and_checks_transaction() {
        lookup(std::net::UdpSocket::bind("127.0.0.1:0").unwrap()).await;
        // Production normally uses one dual-stack endpoint.
        if let Ok(socket) = crate::node::open_socket("[::]:0".parse().unwrap()) {
            lookup(socket).await;
        }
    }

    async fn lookup(local: std::net::UdpSocket) {
        let udp = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let SocketAddr::V4(addr) = udp.local_addr().unwrap() else { panic!() };
        let socket = Socket::new(local).unwrap();
        let ep = quinn::Endpoint::new_with_abstract_socket(
            Default::default(),
            None,
            socket.clone(),
            Arc::new(quinn::TokioRuntime),
        )
        .unwrap();
        let task = tokio::spawn(async move {
            let mut reply = [0; 32];
            let (n, from) = udp.recv_from(&mut reply).await.unwrap();
            assert_eq!(n, 20);
            assert_eq!(from.port(), ep.local_addr().unwrap().port());
            assert!(from.ip().is_loopback());
            reply[0] = 1;
            reply[3] = 12;
            reply[20..].copy_from_slice(&[0, 32, 0, 8, 0, 1, 0x32, 0x9a, 0x2a, 0x12, 0xa4, 0x43]);
            let mut wrong = reply;
            wrong[9] ^= 1;
            wrong[31] ^= 1;
            udp.send_to(&wrong, from).await.unwrap();
            udp.send_to(&reply, from).await.unwrap();
            ep
        });
        assert_eq!(socket.query(addr).await.unwrap().to_string(), "11.0.0.1:5000");
        drop(task.await.unwrap());
    }
}
