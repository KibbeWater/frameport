use crate::{
    Db,
    db::{json, tag, to_json},
    events::append,
    fault::Fault,
    fault::Outcome,
    profiles::forget_worker_revisions,
};
use frameport_core::{
    ApprovalId, Digest, Error, ErrorCode, PeerId, Result, Timestamp,
    event::{Event, EventBody},
    peer::{Approval, Caller, Member, PeerRecord, Permission, Permissions},
    profile::ApprovalNeed,
};
use rusqlite::{Row, Transaction, params};

const LOCAL: &str = "local";
const MAX_ADDRESSES: usize = 8;

/// What a list from another member changed here.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Merged {
    /// Devices that are trusted now and were not before.
    pub joined: Vec<PeerRecord>,
    /// Devices that were trusted before and are not any more.
    pub removed: Vec<PeerId>,
    pub events: Vec<Event>,
}

impl Merged {
    pub fn changed(&self) -> bool {
        !self.joined.is_empty() || !self.removed.is_empty()
    }
}

pub(crate) fn caller_key(caller: &Caller) -> &str {
    match caller {
        Caller::Local => LOCAL,
        Caller::Peer(id) => id.as_str(),
    }
}

pub(crate) fn caller_from_key(key: String) -> Caller {
    if key == LOCAL { Caller::Local } else { Caller::Peer(PeerId(key)) }
}

impl Db {
    /// Adds or replaces a pairing. `connected` is ignored: only
    /// `set_peer_connected` changes it.
    pub fn save_peer(&self, peer: &PeerRecord) -> Result<()> {
        self.write(|tx| save(tx, peer))
    }

    /// Saves a new pairing and announces it.
    pub fn pair_peer(&self, new: &PeerRecord) -> Result<(PeerRecord, Event)> {
        self.pair_with_coordinator(new, None)
    }

    pub fn pair_with_coordinator(&self, new: &PeerRecord, host: Option<&str>) -> Result<(PeerRecord, Event)> {
        self.write(|tx| {
            save(tx, new)?;
            crate::db::put_value(tx, &format!("coordinator/{}", new.id), &host)?;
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
    /// activated revisions. Pairing again starts from nothing.
    pub fn revoke_peer(&self, id: &PeerId) -> Result<Vec<Event>> {
        self.write(|tx| {
            peer(tx, id)?;
            revoke(tx, id, &Timestamp::now())
        })
    }

    /// What this device tells other members: every device it knows, also
    /// those that left.
    pub fn members(&self) -> Result<Vec<Member>> {
        Ok(self.peers()?.into_iter().map(member).collect())
    }

    /// Takes in what member `from` knows. The newer statement about a device
    /// wins, and of two equally new ones the removal. Nothing changes about
    /// this device, and about `from` only its addresses: their pairing decides.
    pub fn merge_members(&self, me: &PeerId, from: &PeerId, theirs: &[Member]) -> Result<Merged> {
        self.write(|tx| {
            let mut merged = Merged::default();
            if let Some(sender) = theirs.iter().find(|m| m.id == *from)
                && let Some(known) = peer(tx, from).ok().filter(|k| !k.revoked)
            {
                add_addresses(tx, &known, &sender.addresses)?;
            }
            for member in theirs.iter().filter(|m| m.id != *me && m.id != *from) {
                let known = match peer(tx, &member.id) {
                    Ok(known) => Some(known),
                    Err(Fault::Core(e)) if e.code == ErrorCode::NotFound => None,
                    Err(e) => return Err(e),
                };
                let leaves = member.removed_at.is_some();
                match known {
                    Some(known) if known.revoked == leaves => {
                        // Both agree. Only details can be news.
                        if !leaves {
                            add_addresses(tx, &known, &member.addresses)?;
                        } else if member.changed_at() > known.changed_at() {
                            let at = member.removed_at.as_ref().map(|t| &t.0);
                            tx.execute(
                                "UPDATE peers SET revoked_at = ?2 WHERE id = ?1",
                                params![member.id.as_str(), at],
                            )?;
                        }
                        continue;
                    }
                    Some(known) => {
                        let (theirs, ours) = (member.changed_at(), known.changed_at());
                        if theirs < ours || (theirs == ours && !leaves) {
                            continue;
                        }
                    }
                    None => {}
                }
                if let Some(at) = member.removed_at.as_ref().filter(|_| known_trusted(tx, &member.id)) {
                    merged.events.extend(revoke(tx, &member.id, at)?);
                    merged.removed.push(member.id.clone());
                    continue;
                }
                let record = introduced(member, from);
                save(tx, &record)?;
                if record.revoked {
                    // Kept, so that an older word about it cannot bring it back.
                    continue;
                }
                let body = EventBody::DeviceJoined {
                    peer_id: record.id.clone(),
                    name: record.name.clone(),
                    introduced_by: from.clone(),
                };
                merged.events.push(append(tx, body)?);
                merged.joined.push(peer(tx, &record.id)?);
            }
            Ok(merged)
        })
    }
}

fn member(record: PeerRecord) -> Member {
    let removed_at =
        record.revoked.then(|| record.revoked_at.clone().unwrap_or_else(|| record.paired_at.clone()));
    Member {
        id: record.id,
        name: record.name,
        roles: record.roles,
        addresses: record.addresses,
        joined_at: record.paired_at,
        removed_at,
    }
}

/// The record for a device that another member vouches for, or that it says
/// left before this device heard of it.
fn introduced(member: &Member, from: &PeerId) -> PeerRecord {
    let mut addresses = member.addresses.clone();
    addresses.truncate(MAX_ADDRESSES);
    PeerRecord {
        id: member.id.clone(),
        name: member.name.clone(),
        paired_at: member.joined_at.clone(),
        last_seen: None,
        addresses,
        // Trust that comes from another member starts from the defaults.
        permissions: Permissions::default(),
        revoked: member.removed_at.is_some(),
        connected: false,
        roles: member.roles,
        revoked_at: member.removed_at.clone(),
        introduced_by: Some(from.clone()),
    }
}

fn known_trusted(tx: &Transaction<'_>, id: &PeerId) -> bool {
    peer(tx, id).is_ok_and(|p| !p.revoked)
}

fn add_addresses(tx: &Transaction<'_>, known: &PeerRecord, more: &[String]) -> Outcome<()> {
    let mut addresses = known.addresses.clone();
    addresses.extend(more.iter().filter(|a| !known.addresses.contains(a)).cloned());
    addresses.truncate(MAX_ADDRESSES);
    if addresses != known.addresses {
        tx.execute(
            "UPDATE peers SET addresses = ?2 WHERE id = ?1",
            params![known.id.as_str(), to_json(&addresses)?],
        )?;
    }
    Ok(())
}

/// Removes a device from the network. Pairing again starts from nothing.
fn revoke(tx: &Transaction<'_>, id: &PeerId, at: &Timestamp) -> Outcome<Vec<Event>> {
    let mut events = Vec::from_iter(set_connected(tx, id, false)?);
    tx.execute("UPDATE peers SET revoked = 1, revoked_at = ?2 WHERE id = ?1", params![id.as_str(), at.0])?;
    crate::db::put_value(tx, &format!("coordinator/{id}"), &Option::<String>::None)?;
    forget_worker_revisions(tx, id.as_str(), 0)?;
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
    events.push(append(tx, EventBody::DeviceRemoved { peer_id: id.clone() })?);
    Ok(events)
}

impl Db {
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

    /// Asks the local user to approve content for `caller`. A request that was
    /// made before is returned without an event. So is a denial of the same
    /// content under any name, so a peer cannot repeat a question already
    /// answered.
    pub fn request_approval(&self, caller: &Caller, new: &ApprovalNeed) -> Result<(Approval, Option<Event>)> {
        self.write(|tx| {
            let caller = caller_key(caller);
            let (permission, source) = (wire(&new.permission)?, to_json(&new.source)?);
            let known = tx
                .prepare_cached(
                    "SELECT * FROM approvals WHERE caller = ?1 AND digest = ?2 AND permission = ?3
                         AND (granted IS 0 OR (label = ?4 AND version = ?5 AND source = ?6))
                     ORDER BY granted IS 1 DESC, seq DESC LIMIT 1",
                )?
                .query_and_then(
                    [caller, new.digest.as_str(), &permission, &new.label, &new.version, &source],
                    approval_from_row,
                )?
                .next()
                .transpose()?;
            if let Some(approval) = known {
                return Ok((approval, None));
            }
            let id = ApprovalId::generate();
            tx.execute(
                "INSERT INTO approvals (id, caller, permission, digest, label, version, source, requested_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    id.as_str(),
                    caller,
                    permission,
                    new.digest.as_str(),
                    new.label,
                    new.version,
                    source,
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

    /// Records the local user's decision. It applies at once and can be
    /// reversed later.
    pub fn decide_approval(&self, id: &ApprovalId, granted: bool) -> Result<(Approval, Option<Event>)> {
        self.write(|tx| {
            let before = approval(tx, id)?;
            if before.granted == Some(granted) {
                return Ok((before, None));
            }
            tx.execute("UPDATE approvals SET granted = ?2 WHERE id = ?1", params![id.as_str(), granted])?;
            let event = append(tx, EventBody::ApprovalDecided { approval_id: id.clone(), granted })?;
            Ok((approval(tx, id)?, Some(event)))
        })
    }

    /// The part of `needs` that the local user approved for `caller`, compared
    /// with everything the user was shown.
    pub fn approved(&self, caller: &Caller, needs: &[ApprovalNeed]) -> Result<Vec<ApprovalNeed>> {
        self.read(|tx| {
            let mut query = tx.prepare_cached(
                "SELECT EXISTS (SELECT 1 FROM approvals WHERE caller = ?1 AND digest = ?2 AND permission = ?3
                     AND label = ?4 AND version = ?5 AND source = ?6 AND granted = 1)",
            )?;
            let mut out = Vec::new();
            for need in needs {
                let (permission, source) = (wire(&need.permission)?, to_json(&need.source)?);
                let shown = [
                    caller_key(caller),
                    need.digest.as_str(),
                    &permission,
                    &need.label,
                    &need.version,
                    &source,
                ];
                if query.query_row(shown, |r| r.get::<_, bool>(0))? {
                    out.push(need.clone());
                }
            }
            Ok(out)
        })
    }

    /// Whether the local user approved this file for `caller` for any purpose.
    pub fn has_approved(&self, caller: &Caller, digest: &Digest) -> Result<bool> {
        self.read(|tx| {
            Ok(tx
                .prepare_cached(
                    "SELECT EXISTS (SELECT 1 FROM approvals WHERE caller = ?1 AND digest = ?2 AND granted = 1)",
                )?
                .query_row([caller_key(caller), digest.as_str()], |r| r.get(0))?)
        })
    }
}

fn save(tx: &Transaction<'_>, peer: &PeerRecord) -> Outcome<()> {
    tx.execute(
        "INSERT INTO peers (id, name, paired_at, last_seen, addresses, permissions, roles, revoked, revoked_at,
             introduced_by)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
         ON CONFLICT (id) DO UPDATE SET name = excluded.name, paired_at = excluded.paired_at,
             last_seen = excluded.last_seen, addresses = excluded.addresses,
             permissions = excluded.permissions, roles = excluded.roles, revoked = excluded.revoked,
             revoked_at = excluded.revoked_at, introduced_by = excluded.introduced_by",
        params![
            peer.id.as_str(),
            peer.name,
            peer.paired_at.0,
            peer.last_seen.as_ref().map(|t| &t.0),
            to_json(&peer.addresses)?,
            to_json(&peer.permissions)?,
            to_json(&peer.roles)?,
            peer.revoked,
            peer.revoked_at.as_ref().map(|t| &t.0),
            peer.introduced_by.as_ref().map(PeerId::as_str)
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

/// An enum as its bare wire string, as `tag` reads it.
fn wire(permission: &Permission) -> Outcome<String> {
    Ok(serde_json::to_value(permission)?.as_str().unwrap_or_default().to_owned())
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
        revoked_at: r.get::<_, Option<_>>("revoked_at")?.map(Timestamp),
        introduced_by: r.get::<_, Option<_>>("introduced_by")?.map(PeerId),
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
        permission: tag(r, "permission")?,
        digest: tag(r, "digest")?,
        label: r.get("label")?,
        version: r.get("version")?,
        source: json(r, "source")?,
        requested_at: Timestamp(r.get("requested_at")?),
        granted: r.get("granted")?,
    })
}
