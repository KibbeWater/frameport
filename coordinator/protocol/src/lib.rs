//! Wire protocol for introductions. No pairing secrets or render data belong here.
use serde::{Deserialize, Serialize};
use std::net::{Ipv4Addr, SocketAddrV4};

pub const PATH: &str = "/v1/connect";
pub const MAX_MESSAGE: usize = 2048;
pub const DEFAULT_HOST: &str = "coordinator-production-4ffa073a.up.railway.app";

/// All variable fields are validated ASCII names, hex or canonical peer IDs.
pub fn proof(host: &str, nonce: &str, id: &str) -> Vec<u8> {
    format!("Frameport coordinator v1\0wss://{host}\0{nonce}\0{id}").into_bytes()
}

#[derive(Serialize, Deserialize, Debug)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Client {
    Authenticate { public_key: String, signature: String },
    Publish { invitation: String, seconds: u32 },
    Withdraw,
    Join { invitation: String, request: u64 },
    Connect { peer: String, request: u64 },
    Accept { attempt: u64 },
    Decline { attempt: u64 },
    Candidate { attempt: u64, port: u16 },
    Cancel { request: u64 },
}

#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Server {
    Challenge { nonce: String },
    Ready { ip: Ipv4Addr },
    Published { invitation: String },
    Offer { attempt: u64, peer: String, invitation: Option<String> },
    Gather { attempt: u64, request: Option<u64> },
    Introduce { attempt: u64, peer: String, address: SocketAddrV4 },
    Unavailable { request: u64 },
    Closed { attempt: u64 },
    Busy { request: u64 },
}

pub fn public_ip(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !(ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_documentation()
        || a == 0
        || a >= 224
        || (a == 100 && (64..128).contains(&b))
        || (a == 198 && (b == 18 || b == 19))
        || (a == 192 && ((b == 0 && c == 0) || (b == 88 && c == 99))))
}
