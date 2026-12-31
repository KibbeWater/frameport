//! Device identity, discovery, pairing and the QUIC transport between peers.
//!
//! A [`Node`] owns one UDP port. It serves the local worker to paired
//! controllers, accepts pairing while a code is shown, and dials other nodes.
//! [`RemoteWorker`] is a paired device seen through `core::traits::WorkerEndpoint`.
//!
//! Peers are identified by the hash of their public key. Every connection uses
//! mutual TLS and asks the [`PeerDirectory`] whether that key is still trusted.

mod discovery;
mod identity;
mod internet;
mod stun;
pub use frameport_rendezvous::DEFAULT_HOST;
mod node;
mod pairing;
mod remote;
mod serve;
mod tls;
mod wire;

#[cfg(test)]
mod tests;

pub use discovery::{AddressSource, LanDiscovery};
pub use identity::{Identity, KeyringStore, MemoryStore, SecretStore};
pub use node::{ConnectionEvent, Link, Membership, Node, NodeConfig, PeerDirectory, PeerStatus};
pub use pairing::{DeviceCard, PairedPeer, PendingPairing};
pub use remote::RemoteWorker;
