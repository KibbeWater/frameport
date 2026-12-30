//! All state changes run synchronously on the single event loop. Session numbers
//! are never reused, so replies from an old socket cannot affect a replacement.
use frameport_rendezvous::{Client, Server};
use std::{
    net::{Ipv4Addr, SocketAddrV4},
    time::Duration,
};
use tokio::{sync::mpsc, time::Instant};

pub const CAP: usize = 64;
/// Anyone can make a key, so a public address holds only a few sessions.
pub const PER_IP: usize = 8;
type Session = u64;
struct Device {
    session: Session,
    id: String,
    ip: Ipv4Addr,
    out: mpsc::Sender<Server>,
    invitation: Option<(String, Instant)>,
}
struct Attempt {
    id: u64,
    request: u64,
    pair: [Session; 2],
    invitation: Option<String>,
    deadline: Instant,
    accepted: bool,
    ports: [Option<u16>; 2],
}

#[derive(Default)]
pub struct Router {
    devices: Vec<Device>,
    pending: Vec<Attempt>,
    // Keyed by identity and by address, so neither reconnecting nor a fresh key
    // refills the budget.
    rates: Vec<(String, Instant, u8)>,
    next: u64,
}
impl Router {
    fn number(&mut self) -> u64 {
        self.next += 1;
        self.next
    }
    pub fn register(&mut self, id: String, ip: Ipv4Addr, out: mpsc::Sender<Server>) -> Option<Session> {
        if let Some(old) = self.devices.iter().find(|d| d.id == id) {
            self.remove(old.session);
        }
        if self.devices.len() >= CAP || self.devices.iter().filter(|d| d.ip == ip).count() >= PER_IP {
            return None;
        }
        let session = self.number();
        self.devices.push(Device { session, id, ip, out, invitation: None });
        Some(session)
    }
    fn device(&self, s: Session) -> Option<&Device> {
        self.devices.iter().find(|d| d.session == s)
    }
    fn send(&mut self, s: Session, msg: Server) {
        if let Some(d) = self.device(s)
            && d.out.try_send(msg).is_err()
        {
            self.remove(s);
        }
    }
    pub fn remove(&mut self, s: Session) {
        self.devices.retain(|d| d.session != s);
        self.cancel(|a| a.pair.contains(&s));
    }
    fn cancel(&mut self, matches: impl Fn(&Attempt) -> bool) {
        while let Some(i) = self.pending.iter().position(&matches) {
            let a = self.pending.swap_remove(i);
            self.send(a.pair[0], Server::Unavailable { request: a.request });
            self.send(a.pair[1], Server::Closed { attempt: a.id });
        }
    }
    fn withdraw(&mut self, s: Session) {
        if let Some(d) = self.devices.iter_mut().find(|d| d.session == s) {
            d.invitation = None;
        }
        self.cancel(|a| a.pair[1] == s && a.invitation.is_some());
    }
    pub fn deadline(&self) -> Option<Instant> {
        self.pending
            .iter()
            .map(|a| a.deadline)
            .chain(self.devices.iter().filter_map(|d| d.invitation.as_ref().map(|v| v.1)))
            .chain(self.rates.iter().map(|r| r.1))
            .min()
    }
    pub fn expire(&mut self) {
        let now = Instant::now();
        self.rates.retain(|r| r.1 > now);
        self.cancel(|a| a.deadline <= now);
        while let Some(d) = self.devices.iter().find(|d| d.invitation.as_ref().is_some_and(|v| v.1 <= now)) {
            self.withdraw(d.session);
        }
    }
    fn admit(&mut self, s: Session) -> bool {
        let Some(d) = self.device(s) else { return false };
        let keys = [(d.id.clone(), 10), (d.ip.to_string(), 30)];
        let used = |key: &str| self.rates.iter().find(|r| r.0 == key).map_or(0, |r| r.2);
        if keys.iter().any(|(key, limit)| used(key) >= *limit) {
            return false;
        }
        for (key, _) in keys {
            if let Some(r) = self.rates.iter_mut().find(|r| r.0 == key) {
                r.2 += 1;
            } else {
                self.rates.push((key, Instant::now() + Duration::from_secs(60), 1));
            }
        }
        true
    }
    fn offer(&mut self, s: Session, request: u64, target: Option<Session>, invitation: Option<String>) {
        if !self.admit(s) || self.pending.len() >= 32 {
            return self.send(s, Server::Busy { request });
        }
        let Some(t) = target.filter(|t| *t != s) else {
            return self.send(s, Server::Unavailable { request });
        };
        let pair = [s, t];
        if pair.iter().any(|session| self.pending.iter().filter(|a| a.pair.contains(session)).count() >= 2)
            || self.pending.iter().any(|a| {
                (a.pair[0] == s && a.request == request)
                    || (invitation.is_some() && a.invitation == invitation)
            })
            || !self.admit(t)
        {
            return self.send(s, Server::Unavailable { request });
        }
        let attempt = self.number();
        let peer = self.device(s).unwrap().id.clone();
        self.pending.push(Attempt {
            id: attempt,
            request,
            pair,
            invitation: invitation.clone(),
            deadline: Instant::now() + Duration::from_secs(10),
            accepted: false,
            ports: [None, None],
        });
        self.send(t, Server::Offer { attempt, peer, invitation });
    }
    pub fn handle(&mut self, s: Session, msg: Client) -> bool {
        self.expire();
        if self.device(s).is_none() {
            return false;
        }
        match msg {
            Client::Authenticate { .. } => return false,
            Client::Publish { invitation, seconds } => {
                if invitation.len() != 32
                    || !invitation.bytes().all(|c| c.is_ascii_hexdigit())
                    || !(1..=120).contains(&seconds)
                    || self.devices.iter().any(|d| d.invitation.as_ref().is_some_and(|v| v.0 == invitation))
                {
                    return false;
                }
                self.withdraw(s);
                let Some(d) = self.devices.iter_mut().find(|d| d.session == s) else { return false };
                d.invitation =
                    Some((invitation.clone(), Instant::now() + Duration::from_secs(seconds.into())));
                self.send(s, Server::Published { invitation });
            }
            Client::Withdraw => self.withdraw(s),
            Client::Join { invitation, request } => {
                let t = self
                    .devices
                    .iter()
                    .find(|d| d.invitation.as_ref().is_some_and(|v| v.0 == invitation))
                    .map(|d| d.session);
                self.offer(s, request, t, Some(invitation));
            }
            Client::Connect { peer, request } => {
                let t = self.devices.iter().find(|d| d.id == peer).map(|d| d.session);
                self.offer(s, request, t, None);
            }
            Client::Cancel { request } => self.cancel(|a| a.pair[0] == s && a.request == request),
            Client::Decline { attempt } => self.cancel(|a| a.id == attempt && a.pair.contains(&s)),
            Client::Accept { attempt } => {
                if let Some(a) =
                    self.pending.iter_mut().find(|a| a.id == attempt && a.pair[1] == s && !a.accepted)
                {
                    a.accepted = true;
                    a.deadline = Instant::now() + Duration::from_secs(10);
                    let caller = a.pair[0];
                    let request = Some(a.request);
                    self.send(caller, Server::Gather { attempt, request });
                    self.send(s, Server::Gather { attempt, request: None });
                }
            }
            Client::Candidate { attempt, port } => {
                if port <= 1023 {
                    return false;
                }
                let Some(i) =
                    self.pending.iter().position(|a| a.id == attempt && a.accepted && a.pair.contains(&s))
                else {
                    return true;
                };
                let a = &mut self.pending[i];
                let side = usize::from(a.pair[1] == s);
                if a.ports[side].replace(port).is_some() {
                    return false;
                }
                if a.ports.iter().all(Option::is_some) {
                    let a = self.pending.swap_remove(i);
                    for i in [1, 0] {
                        let Some(other) = self.device(a.pair[1 - i]) else { break };
                        let address = SocketAddrV4::new(other.ip, a.ports[1 - i].unwrap());
                        let peer = other.id.clone();
                        self.send(a.pair[i], Server::Introduce { attempt, peer, address });
                    }
                }
            }
        }
        true
    }
}
