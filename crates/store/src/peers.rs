use crate::{
    Db,
    db::{json, tag, to_json},
    events::append,
    fault::Outcome,
};
use frameport_core::{
    ApprovalId, Digest, Error, PeerId, Result, Timestamp,
    event::{Event, EventBody},
    peer::{Approval, Caller, PeerRecord, Permissions},
    profile::ContentSource,
};
use rusqlite::{Row, Transaction, params};

const LOCAL: &str = "local";
const MAX_ADDRESSES: usize = 8;

pub(crate) fn caller_key(caller: &Caller) -> &str {
    match caller {
        Caller::Local => LOCAL,
        Caller::Peer(id) => id.as_str(),
    }
}

pub(crate) fn caller_from_key(key: String) -> Caller {
    if key == LOCAL { Caller::Local } else { Caller::Peer(PeerId(key)) }
}

/// Content that needs a decision by the local user.
#[derive(Clone, Debug, PartialEq)]
pub struct ApprovalRequest {
    pub digest: Digest,
    pub label: String,
    pub version: String,
    pub source: ContentSource,
}

impl Db {
    /// Adds or replaces a pairing. `connected` is ignored: only
    /// `set_peer_connected` changes it.
    pub fn save_peer(&self, peer: &PeerRecord) -> Result<()> {
        self.write(|tx| save(tx, peer))
    }

    /// Saves a new pairing and announces it.
    pub fn pair_peer(&self, new: &PeerRecord) -> Result<(PeerRecord, Event)> {
        self.write(|tx| {
            save(tx, new)?;
            let paired = EventBody::DevicePaired { peer_id: new.id.clone(), name: new.name.clone() };
            Ok((peer(tx, &new.id)?, append(tx, paired)?))
        })
    }

    pub fn peer(&self, id: &PeerId) -> Result<PeerRecord> {
        self.read(|tx| peer(tx, id))
    }

    /// Every known peer, revoked ones included, oldest pairing first.
    pub fn peers(&self) -> Result<Vec<PeerRecord>> {
        self.read(|tx| {
            tx.prepare_cached("SELECT * FROM peers ORDER BY paired_at, id")?
                .query_and_then([], peer_from_row)?
                .collect()
        })
    }

    pub fn set_permissions(&self, id: &PeerId, permissions: &Permissions) -> Result<PeerRecord> {
        self.write(|tx| {
            tx.execute(
                "UPDATE peers SET permissions = ?2 WHERE id = ?1",
                params![id.as_str(), to_json(permissions)?],
            )?;
            peer(tx, id)
        })
    }

    /// Updates `last_seen` and moves a working address to the front.
    pub fn peer_seen(&self, id: &PeerId, address: Option<&str>) -> Result<()> {
        self.write(|tx| {
            let mut addresses = peer(tx, id)?.addresses;
            if let Some(address) = address {
                addresses.retain(|a| a != address);
                addresses.insert(0, address.to_owned());
                addresses.truncate(MAX_ADDRESSES);
            }
            tx.execute(
                "UPDATE peers SET last_seen = ?2, addresses = ?3 WHERE id = ?1",
                params![id.as_str(), Timestamp::now().0, to_json(&addresses)?],
            )?;
            Ok(())
        })
    }

    /// Returns an event only if the connection state changed. A revoked peer
    /// never counts as connected.
    pub fn set_peer_connected(&self, id: &PeerId, connected: bool) -> Result<Option<Event>> {
        self.write(|tx| {
            peer(tx, id)?;
            set_connected(tx, id, connected)
        })
    }

    /// Marks the peer revoked, disconnects it, and removes its approvals and
    /// authorized content. Pairing again starts from nothing.
    pub fn revoke_peer(&self, id: &PeerId) -> Result<Vec<Event>> {
        self.write(|tx| {
            peer(tx, id)?;
            let mut events = Vec::from_iter(set_connected(tx, id, false)?);
            tx.execute("UPDATE peers SET revoked = 1 WHERE id = ?1", [id.as_str()])?;
            tx.execute("DELETE FROM authorized_digests WHERE caller = ?1", [id.as_str()])?;
            let pending = tx
                .prepare("SELECT id FROM approvals WHERE caller = ?1 AND granted IS NULL ORDER BY seq")?
                .query_map([id.as_str()], |r| r.get(0))?
                .collect::<rusqlite::Result<Vec<String>>>()?;
            tx.execute("DELETE FROM approvals WHERE caller = ?1", [id.as_str()])?;
            for approval in pending {
                events.push(append(
                    tx,
                    EventBody::ApprovalDecided { approval_id: ApprovalId(approval), granted: false },
                )?);
            }
            Ok(events)
        })
    }

    /// No connection survives a restart.
    pub(crate) fn disconnect_all(&self) -> Result<()> {
        self.write(|tx| {
            let ids = tx
                .prepare("SELECT id FROM peers WHERE connected = 1")?
                .query_map([], |r| r.get(0))?
                .collect::<rusqlite::Result<Vec<String>>>()?;
            for id in ids {
                set_connected(tx, &PeerId(id), false)?;
            }
            Ok(())
        })
    }

    /// Asks the local user to approve content for `caller`. While an earlier
    /// request for the same content is pending or denied, that one is returned
    /// without an event, so a peer cannot repeat a question already answered.
    pub fn request_approval(
        &self,
        caller: &Caller,
        new: &ApprovalRequest,
    ) -> Result<(Approval, Option<Event>)> {
        self.write(|tx| {
            let caller = caller_key(caller);
            let open = tx
                .prepare_cached(
                    "SELECT * FROM approvals WHERE caller = ?1 AND digest = ?2 AND granted IS NOT 1
                     ORDER BY seq DESC LIMIT 1",
                )?
                .query_and_then([caller, new.digest.as_str()], approval_from_row)?
                .next()
                .transpose()?;
            if let Some(approval) = open {
                return Ok((approval, None));
            }
            let id = ApprovalId::generate();
            tx.execute(
                "INSERT INTO approvals (id, caller, digest, label, version, source, requested_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    id.as_str(),
                    caller,
                    new.digest.as_str(),
                    new.label,
                    new.version,
                    to_json(&new.source)?,
                    Timestamp::now().0
                ],
            )?;
            let event = append(
                tx,
                EventBody::ApprovalRequested { approval_id: id.clone(), label: new.label.clone() },
            )?;
            Ok((approval(tx, &id)?, Some(event)))
        })
    }

    /// Oldest first.
    pub fn approvals(&self, pending_only: bool) -> Result<Vec<Approval>> {
        self.read(|tx| {
            tx.prepare_cached("SELECT * FROM approvals WHERE granted IS NULL OR NOT ?1 ORDER BY seq")?
                .query_and_then([pending_only], approval_from_row)?
                .collect()
        })
    }

    /// Records the local user's decision and updates the caller's authorized
    /// content. A decision can be reversed later.
    pub fn decide_approval(&self, id: &ApprovalId, granted: bool) -> Result<(Approval, Option<Event>)> {
        self.write(|tx| {
            let before = approval(tx, id)?;
            if before.granted == Some(granted) {
                return Ok((before, None));
            }
            tx.execute("UPDATE approvals SET granted = ?2 WHERE id = ?1", params![id.as_str(), granted])?;
            let caller = before.peer_id.as_ref().map_or(LOCAL, PeerId::as_str);
            set_authorized(tx, caller, &before.digest, granted)?;
            let event = append(tx, EventBody::ApprovalDecided { approval_id: id.clone(), granted })?;
            Ok((approval(tx, id)?, Some(event)))
        })
    }

    /// Authorizes content directly, for example under a standing permission.
    pub fn authorize(&self, caller: &Caller, digest: &Digest) -> Result<()> {
        self.write(|tx| set_authorized(tx, caller_key(caller), digest, true))
    }

    pub fn deauthorize(&self, caller: &Caller, digest: &Digest) -> Result<()> {
        self.write(|tx| set_authorized(tx, caller_key(caller), digest, false))
    }

    /// The digests that `caller` may not activate yet, in the given order.
    pub fn unauthorized(&self, caller: &Caller, digests: &[Digest]) -> Result<Vec<Digest>> {
        self.read(|tx| {
            let mut query = tx.prepare_cached(
                "SELECT EXISTS (SELECT 1 FROM authorized_digests WHERE caller = ?1 AND digest = ?2)",
            )?;
            let mut out = Vec::new();
            for digest in digests {
                if !query.query_row([caller_key(caller), digest.as_str()], |r| r.get::<_, bool>(0))? {
                    out.push(digest.clone());
                }
            }
            Ok(out)
        })
    }
}

fn save(tx: &Transaction<'_>, peer: &PeerRecord) -> Outcome<()> {
    tx.execute(
        "INSERT INTO peers (id, name, paired_at, last_seen, addresses, permissions, roles, revoked)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT (id) DO UPDATE SET name = excluded.name, paired_at = excluded.paired_at,
             last_seen = excluded.last_seen, addresses = excluded.addresses,
             permissions = excluded.permissions, roles = excluded.roles, revoked = excluded.revoked",
        params![
            peer.id.as_str(),
            peer.name,
            peer.paired_at.0,
            peer.last_seen.as_ref().map(|t| &t.0),
            to_json(&peer.addresses)?,
            to_json(&peer.permissions)?,
            to_json(&peer.roles)?,
            peer.revoked
        ],
    )?;
    Ok(())
}

fn set_connected(tx: &Transaction<'_>, id: &PeerId, connected: bool) -> Outcome<Option<Event>> {
    let changed = tx.execute(
        "UPDATE peers SET connected = ?2 WHERE id = ?1 AND connected <> ?2 AND (revoked = 0 OR ?2 = 0)",
        params![id.as_str(), connected],
    )?;
    if changed == 0 {
        return Ok(None);
    }
    append(tx, EventBody::WorkerConnection { peer_id: id.clone(), connected }).map(Some)
}

fn set_authorized(tx: &Transaction<'_>, caller: &str, digest: &Digest, yes: bool) -> Outcome<()> {
    let sql = if yes {
        "INSERT OR IGNORE INTO authorized_digests (caller, digest) VALUES (?1, ?2)"
    } else {
        "DELETE FROM authorized_digests WHERE caller = ?1 AND digest = ?2"
    };
    tx.execute(sql, [caller, digest.as_str()])?;
    Ok(())
}

fn peer(tx: &Transaction<'_>, id: &PeerId) -> Outcome<PeerRecord> {
    tx.prepare_cached("SELECT * FROM peers WHERE id = ?1")?
        .query_and_then([id.as_str()], peer_from_row)?
        .next()
        .unwrap_or_else(|| Err(Error::not_found("The device").into()))
}

fn peer_from_row(r: &Row<'_>) -> Outcome<PeerRecord> {
    Ok(PeerRecord {
        id: PeerId(r.get("id")?),
        name: r.get("name")?,
        paired_at: Timestamp(r.get("paired_at")?),
        last_seen: r.get::<_, Option<_>>("last_seen")?.map(Timestamp),
        addresses: json(r, "addresses")?,
        permissions: json(r, "permissions")?,
        revoked: r.get("revoked")?,
        connected: r.get("connected")?,
        roles: json(r, "roles")?,
    })
}

fn approval(tx: &Transaction<'_>, id: &ApprovalId) -> Outcome<Approval> {
    tx.prepare_cached("SELECT * FROM approvals WHERE id = ?1")?
        .query_and_then([id.as_str()], approval_from_row)?
        .next()
        .unwrap_or_else(|| Err(Error::not_found(format!("Approval {id}")).into()))
}

fn approval_from_row(r: &Row<'_>) -> Outcome<Approval> {
    Ok(Approval {
        id: ApprovalId(r.get("id")?),
        peer_id: match caller_from_key(r.get("caller")?) {
            Caller::Local => None,
            Caller::Peer(id) => Some(id),
        },
        digest: tag(r, "digest")?,
        label: r.get("label")?,
        version: r.get("version")?,
        source: json(r, "source")?,
        requested_at: Timestamp(r.get("requested_at")?),
        granted: r.get("granted")?,
    })
}
