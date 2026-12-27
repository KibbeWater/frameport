//! Finding other Frameport devices on the local network with mDNS.
//!
//! The record holds a random name that changes at every start, a port, the
//! host's addresses and the supported protocol versions. It names no device,
//! host or user. A result grants nothing.

use crate::wire::{Hello, negotiate};
use frameport_core::{
    Error, ErrorCode, Result, Stage, api::Discovery, peer::DiscoveredPeer, traits::unavailable,
};
use mdns_sd::{DaemonStatus, IfKind, ResolvedService, ScopedIp, ServiceDaemon, ServiceEvent, ServiceInfo};
use rand::{Rng, distr::Alphanumeric};
use std::{
    collections::BTreeMap,
    net::{IpAddr, SocketAddr, SocketAddrV6},
    ops::RangeInclusive,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    task::AbortHandle,
    time::{Instant, timeout},
};

const SERVICE: &str = "_frameport._udp.local.";
const KEY_MIN: &str = "min";
const KEY_MAX: &str = "max";
/// This device should hear its own announcement within this time.
const ECHO_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_PEERS: usize = 64;
const MAX_ADDRESSES: usize = 16;

/// Addresses worth trying when the known ones fail.
pub trait AddressSource: Send + Sync {
    fn addresses(&self) -> Vec<String>;
}

/// Announces this device and collects others until dropped.
pub struct LanDiscovery {
    daemon: ServiceDaemon,
    protocol: RangeInclusive<u32>,
    found: Arc<Mutex<Found>>,
    started: Instant,
    listener: AbortHandle,
}

#[derive(Default)]
struct Found {
    /// By full service name.
    peers: BTreeMap<String, DiscoveredPeer>,
    heard_self: bool,
}

fn blocked(message: &str) -> Error {
    unavailable(format!("{message} You can still connect by entering the other device's address."))
        .at(Stage::Preflight)
}

impl LanDiscovery {
    /// `port` is the node's UDP port and `protocol` the versions it speaks.
    pub fn start(port: u16, protocol: RangeInclusive<u32>) -> Result<Self> {
        let daemon = ServiceDaemon::new()
            .map_err(|_| blocked("Discovery could not start, because multicast DNS is unavailable."))?;
        // Hearing our own announcement on loopback would hide a blocked network.
        let setup = daemon.disable_interface(vec![IfKind::LoopbackV4, IfKind::LoopbackV6]);
        Self::run(daemon, setup, port, protocol)
    }

    fn run(
        daemon: ServiceDaemon,
        setup: mdns_sd::Result<()>,
        port: u16,
        protocol: RangeInclusive<u32>,
    ) -> Result<Self> {
        let record = record(port, &protocol)?;
        let own = record.get_fullname().to_owned();
        let events = setup
            .and_then(|()| daemon.register(record))
            .and_then(|()| daemon.browse(SERVICE))
            .map_err(|_| blocked("Discovery could not announce this device."))?;
        let found = Arc::new(Mutex::new(Found::default()));
        let shared = found.clone();
        let listener = tokio::spawn(async move {
            while let Ok(event) = events.recv_async().await {
                shared.lock().unwrap().apply(event, &own);
            }
        })
        .abort_handle();
        Ok(Self { daemon, protocol, found, started: Instant::now(), listener })
    }

    /// Devices seen so far, with the reasons why others may be missing.
    pub async fn snapshot(&self) -> Discovery {
        let (peers, heard_self) = {
            let found = self.found.lock().unwrap();
            (found.peers.values().cloned().collect::<Vec<_>>(), found.heard_self)
        };
        let mut problems: Vec<Error> = peers
            .iter()
            .filter_map(|p| {
                let theirs = Hello { protocol_min: p.protocol_min, protocol_max: p.protocol_max };
                negotiate(&self.protocol, &theirs).err()
            })
            .collect();
        if let Some(e) = self.setup_problem().await {
            problems.push(e);
        } else if !heard_self && self.started.elapsed() > ECHO_TIMEOUT {
            problems.push(blocked(
                "Multicast seems to be blocked. Allow Frameport on the local network in the system's privacy \
                 and firewall settings, and check for a VPN or a guest network.",
            ));
        }
        Discovery { peers, problems }
    }

    async fn setup_problem(&self) -> Option<Error> {
        let status = self.daemon.status().ok()?;
        let Ok(Ok(DaemonStatus::Running(state))) = timeout(Duration::from_secs(1), status.recv_async()).await
        else {
            return Some(blocked("Discovery stopped. Restart Frameport to search again."));
        };
        if !state.ipv4_socket().is_bound() && !state.ipv6_socket().is_bound() {
            return Some(blocked("Another program blocks UDP port 5353, which discovery needs."));
        }
        let joined = state
            .enabled_intfs()
            .iter()
            .any(|i| [i.ipv4(), i.ipv6()].into_iter().flatten().any(|m| m.is_joined()));
        (!joined).then(|| blocked("No network connection supports discovery."))
    }
}

impl AddressSource for LanDiscovery {
    fn addresses(&self) -> Vec<String> {
        self.found.lock().unwrap().peers.values().flat_map(|p| p.addresses.clone()).collect()
    }
}

impl Drop for LanDiscovery {
    fn drop(&mut self) {
        self.listener.abort();
        // Also withdraws the announcement.
        let _ = self.daemon.shutdown();
    }
}

fn record(port: u16, protocol: &RangeInclusive<u32>) -> Result<ServiceInfo> {
    let random = || -> String {
        rand::rng().sample_iter(Alphanumeric).take(16).map(|b| char::from(b.to_ascii_lowercase())).collect()
    };
    let versions = [(KEY_MIN, protocol.start().to_string()), (KEY_MAX, protocol.end().to_string())];
    // The host name is random too. The system's name often contains a person's name.
    ServiceInfo::new(SERVICE, &random(), &format!("{}.local.", random()), "", port, &versions[..])
        .map(ServiceInfo::enable_addr_auto)
        .map_err(|_| Error::new(ErrorCode::Internal, Stage::Preflight, "The discovery record is invalid."))
}

impl Found {
    fn apply(&mut self, event: ServiceEvent, own: &str) {
        match event {
            ServiceEvent::ServiceResolved(s) if s.fullname.eq_ignore_ascii_case(own) => {
                self.heard_self = true
            }
            ServiceEvent::ServiceResolved(s) => {
                if let Some(peer) = parse(&s)
                    && (self.peers.len() < MAX_PEERS || self.peers.contains_key(&s.fullname))
                {
                    self.peers.insert(s.fullname.clone(), peer);
                }
            }
            ServiceEvent::ServiceRemoved(_, name) => {
                self.peers.remove(&name);
            }
            _ => {}
        }
    }
}

/// Anyone on the network can send these, so odd records are dropped.
fn parse(s: &ResolvedService) -> Option<DiscoveredPeer> {
    let instance = s.fullname.strip_suffix(SERVICE)?.strip_suffix('.')?;
    let plain = !instance.is_empty() && instance.bytes().all(|b| b.is_ascii_alphanumeric());
    if !plain || s.port == 0 {
        return None;
    }
    let version = |key| s.get_property_val_str(key)?.parse().ok();
    let mut addresses: Vec<SocketAddr> = s
        .addresses
        .iter()
        .filter(|ip| !ip.to_ip_addr().is_unspecified() && !ip.to_ip_addr().is_multicast())
        .map(|ip| match ip {
            ScopedIp::V6(v6) if v6.addr().is_unicast_link_local() => {
                SocketAddrV6::new(*v6.addr(), s.port, 0, v6.scope_id().index).into()
            }
            ip => SocketAddr::new(ip.to_ip_addr(), s.port),
        })
        .collect();
    // IPv4 first, because people read and type it more easily.
    addresses.sort_by_key(|a| (matches!(a.ip(), IpAddr::V6(_)), *a));
    addresses.truncate(MAX_ADDRESSES);
    if addresses.is_empty() {
        return None;
    }
    Some(DiscoveredPeer {
        instance: instance.to_owned(),
        addresses: addresses.iter().map(ToString::to_string).collect(),
        protocol_min: version(KEY_MIN)?,
        protocol_max: version(KEY_MAX)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_names_nobody() {
        let (a, b) = (record(4000, &(1..=2)).unwrap(), record(4000, &(1..=2)).unwrap());
        assert_ne!(a.get_fullname(), b.get_fullname());
        assert_ne!(a.get_hostname(), b.get_hostname());
        let host = a.get_hostname().strip_suffix(".local.").unwrap();
        assert!(host.len() == 16 && host.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()));
        let mut properties: Vec<_> =
            a.get_properties().iter().map(|p| (p.key().to_owned(), p.val_str().to_owned())).collect();
        properties.sort();
        assert_eq!(properties, [("max".into(), "2".into()), ("min".into(), "1".into())]);
    }

    fn resolved(name: &str, ips: &str, port: u16, min: &str) -> Box<ResolvedService> {
        let properties = [(KEY_MIN, min), (KEY_MAX, "3")];
        let info = ServiceInfo::new(SERVICE, name, "x.local.", ips, port, &properties[..]).unwrap();
        Box::new(info.as_resolved_service())
    }

    #[test]
    fn events_become_peers() {
        let mut found = Found::default();
        let own = format!("me.{SERVICE}");
        let apply = |found: &mut Found, s| found.apply(ServiceEvent::ServiceResolved(s), &own);
        apply(&mut found, resolved("me", "192.0.2.1", 1, "1"));
        assert!(found.heard_self && found.peers.is_empty());
        apply(&mut found, resolved("other", "2001:db8::1,192.0.2.7,0.0.0.0", 4000, "2"));
        apply(&mut found, resolved("noport", "192.0.2.8", 0, "1"));
        apply(&mut found, resolved("badversion", "192.0.2.8", 1, "x"));
        apply(&mut found, resolved("odd name", "192.0.2.8", 1, "1"));
        let peers: Vec<_> = found.peers.values().cloned().collect();
        assert_eq!(
            peers,
            [DiscoveredPeer {
                instance: "other".into(),
                addresses: vec!["192.0.2.7:4000".into(), "[2001:db8::1]:4000".into()],
                protocol_min: 2,
                protocol_max: 3,
            }]
        );
        found.apply(ServiceEvent::ServiceRemoved(SERVICE.into(), format!("other.{SERVICE}")), &own);
        assert!(found.peers.is_empty());
    }

    #[test]
    fn scoped_addresses_survive_as_text() {
        let a: SocketAddr = SocketAddrV6::new("fe80::1".parse().unwrap(), 4000, 0, 7).into();
        assert_eq!(a.to_string().parse::<SocketAddr>().unwrap(), a);
    }

    /// Real mDNS on loopback only, on a private port.
    #[tokio::test]
    async fn two_devices_find_each_other() {
        let start = |mdns_port, port, protocol| {
            let daemon = ServiceDaemon::new_with_port(mdns_port).unwrap();
            let setup = daemon
                .disable_interface(IfKind::All)
                .and_then(|()| daemon.enable_interface(IfKind::LoopbackV4));
            LanDiscovery::run(daemon, setup, port, protocol).unwrap()
        };
        let mdns_port = rand::rng().random_range(20_000..40_000);
        let a = start(mdns_port, 4001, 1..=1);
        let b = start(mdns_port, 4002, 2..=2);
        let both = async {
            while a.snapshot().await.peers.is_empty() || !a.found.lock().unwrap().heard_self {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        timeout(Duration::from_secs(10), both).await.expect("no announcement on loopback");
        let seen = a.snapshot().await;
        assert_eq!((seen.peers[0].protocol_min, seen.peers[0].protocol_max), (2, 2));
        assert_eq!(seen.problems[0].code, ErrorCode::ProtocolMismatch);
        drop(b);
    }
    /// Announces on the real network, so it runs only on request.
    #[tokio::test]
    #[ignore = "sends multicast on the local network"]
    async fn hears_itself_on_the_network() {
        let discovery = LanDiscovery::start(4001, 1..=1).unwrap();
        tokio::time::sleep(ECHO_TIMEOUT + Duration::from_secs(1)).await;
        let result = discovery.snapshot().await;
        assert!(result.problems.is_empty(), "{:?}", result.problems);
    }
}
