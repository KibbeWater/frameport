//! Members of a network tell each other which devices they trust.
//!
//! Pairing with any member makes a device a member. Every connection from a
//! controller to another member swaps the lists of known devices, removed ones
//! included, when it opens, after a change and every little while. The newer
//! statement about a device wins, and of two equally new ones the removal. A
//! device that only renders never calls anyone, so it shares what it knows when
//! a controller calls it.

use crate::{lock, service::Inner};
use async_trait::async_trait;
use frameport_core::{PeerId, Result, Timestamp, job::WorkerTarget, peer::Member, traits::unavailable};
use frameport_net::{Membership, Node, PeerStatus};
use futures::future::BoxFuture;
use std::sync::{Arc, Weak};

/// Answers the lists of other members.
pub(crate) struct Share(pub Weak<Inner>);

#[async_trait]
impl Membership for Share {
    async fn exchange(&self, from: &PeerId, theirs: Vec<Member>) -> Result<Vec<Member>> {
        let inner = self.0.upgrade().ok_or_else(|| unavailable("The service is stopping."))?;
        inner.take_members(from, theirs).await?;
        inner.members().await
    }
}

impl Inner {
    /// Takes in what another member knows, and acts on what changed. Boxed,
    /// because sharing what changed leads here again.
    pub(crate) fn take_members<'a>(
        self: &'a Arc<Self>,
        from: &'a PeerId,
        theirs: Vec<Member>,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(self.try_take_members(from, theirs))
    }

    async fn try_take_members(self: &Arc<Self>, from: &PeerId, theirs: Vec<Member>) -> Result<()> {
        let Some(me) = lock(&self.network.node).as_ref().map(|n| n.peer_id().clone()) else {
            return Ok(());
        };
        let merged = {
            // Held so that `apply_network` cannot bring back an older answer.
            let _unchanged = self.network.transport.lock().await;
            let from = from.clone();
            let merged = self.with_store(move |s| s.db.merge_members(&me, &from, &theirs)).await?;
            for peer in &merged.removed {
                self.network.trust(peer.clone(), PeerStatus::Revoked);
            }
            for peer in &merged.joined {
                self.network.trust(peer.id.clone(), PeerStatus::Trusted);
            }
            merged
        };
        if !merged.changed() {
            return Ok(());
        }
        for peer in &merged.removed {
            tracing::info!(%peer, by = %from, "a device left the network");
            self.forget_device(peer).await?;
        }
        for peer in &merged.joined {
            tracing::info!(peer = %peer.id, by = %from, "a device joined the network");
        }
        self.apply_network(false).await;
        for peer in merged.joined {
            self.start_lane(WorkerTarget::Peer(peer.id));
        }
        self.share_all();
        self.poke();
        Ok(())
    }

    /// What this device tells other members: the devices it knows, and where
    /// it can be reached itself.
    pub(crate) async fn members(&self) -> Result<Vec<Member>> {
        let mut members = self.with_store(|s| s.db.members()).await?;
        let node = lock(&self.network.node).clone();
        if let Some(node) = node {
            let settings = self.settings();
            members.push(Member {
                id: node.peer_id().clone(),
                name: settings.device_name.clone(),
                roles: settings.roles,
                addresses: node.addresses().unwrap_or_default(),
                // Others decide about this device by their own pairing with it.
                joined_at: Timestamp::from_unix_millis(0),
                removed_at: None,
            });
        }
        Ok(members)
    }

    /// Swaps lists with one member, if it is connected.
    pub(crate) async fn share_with(self: &Arc<Self>, peer: PeerId) {
        let Some(remote) = self.network.remote(&peer).filter(|r| r.is_connected()) else { return };
        let swapped = async {
            let mine = self.members().await?;
            let theirs = remote.exchange_members(mine).await?;
            self.take_members(&peer, theirs).await
        };
        if let Err(e) = swapped.await {
            // An older version does not know the call. Its pairings stay its own.
            tracing::debug!(%peer, code = ?e.code, "devices were not shared: {e}");
        }
    }

    /// Swaps lists with every connected member.
    pub(crate) fn share_all(self: &Arc<Self>) {
        for peer in self.network.connected_remotes() {
            self.spawn(share_with_task(self.clone(), peer));
        }
    }
}

pub(crate) async fn share_with_task(inner: Arc<Inner>, peer: PeerId) {
    inner.share_with(peer).await;
}

/// Swaps lists with every connected member from time to time, so that what a
/// device that only renders learned reaches the others.
pub(crate) async fn keep_sharing(inner: Weak<Inner>, node: Node) {
    let every = match inner.upgrade() {
        Some(inner) => inner.options.members_every,
        None => return,
    };
    let mut ticks = tokio::time::interval(every);
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        ticks.tick().await;
        let Some(inner) = inner.upgrade() else { return };
        if lock(&inner.network.node).as_ref().is_none_or(|n| n.peer_id() != node.peer_id()) {
            return;
        }
        inner.share_all();
    }
}
