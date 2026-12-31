use crate::fixture::*;
use frameport_core::{
    Digest, ErrorCode, PeerId, Timestamp,
    event::EventBody,
    peer::{Caller, Grant, Member, Permission, Permissions, Roles},
    profile::{ApprovalNeed, ContentSource},
};

fn request(content: &[u8]) -> ApprovalNeed {
    ApprovalNeed {
        permission: Permission::InstallMods,
        digest: Digest::of(content),
        label: "Example mod".into(),
        version: "1.0".into(),
        source: ContentSource::Local { label: "example.jar".into() },
    }
}

#[test]
fn pairings_persist_and_track_addresses() {
    let h = Home::new();
    let p = peer("peer_one");
    h.db.save_peer(&p).unwrap();
    assert_eq!(h.db.peer(&p.id).unwrap(), p);
    h.db.peer_seen(&p.id, Some("192.0.2.9:4000")).unwrap();
    h.db.peer_seen(&p.id, Some("192.0.2.1:4000")).unwrap();
    let mut permissions = Permissions::default();
    permissions.0.insert(Permission::SyncShaders, Grant::Deny);
    h.db.set_permissions(&p.id, &permissions).unwrap();
    let h = h.reopen();
    let stored = h.db.peers().unwrap().remove(0);
    assert_eq!(stored.addresses, ["192.0.2.1:4000", "192.0.2.9:4000"]);
    assert_eq!(stored.permissions.get(Permission::SyncShaders), Grant::Deny);
    assert!(stored.last_seen.is_some());
    let unknown = PeerId("peer_none".into());
    assert_eq!(h.db.set_permissions(&unknown, &permissions).unwrap_err().code, ErrorCode::NotFound);
}

#[test]
fn connection_changes_are_journaled_and_reset_on_restart() {
    let h = Home::new();
    let p = peer("peer_one");
    h.db.save_peer(&p).unwrap();
    assert!(h.db.set_peer_connected(&p.id, false).unwrap().is_none());
    assert!(h.db.set_peer_connected(&p.id, true).unwrap().is_some());
    // Saving the record again does not touch the live state.
    h.db.save_peer(&p).unwrap();
    assert!(h.db.peer(&p.id).unwrap().connected);
    let before = h.db.latest_cursor().unwrap();
    let h = h.reopen();
    assert!(!h.db.peer(&p.id).unwrap().connected);
    let page = h.db.events_after(before, &Default::default(), 10).unwrap();
    assert_eq!(page.events[0].body, EventBody::WorkerConnection { peer_id: p.id, connected: false });
}

#[test]
fn internet_enrollment_is_scoped_to_one_pairing() {
    let h = Home::new();
    let p = peer("peer_one");
    let enrolled = || h.db.value::<Option<String>>("coordinator/peer_one").unwrap().flatten();
    assert!(enrolled().is_none());
    h.db.pair_with_coordinator(&p, Some("example.org")).unwrap();
    assert_eq!(enrolled().as_deref(), Some("example.org"));
    h.db.pair_peer(&p).unwrap();
    assert!(enrolled().is_none());
    h.db.pair_with_coordinator(&p, Some("example.org")).unwrap();
    h.db.revoke_peer(&p.id).unwrap();
    assert!(enrolled().is_none());
}

#[test]
fn every_pairing_is_announced() {
    let h = Home::new();
    let p = peer("peer_one");
    for _ in 0..2 {
        let before = h.db.latest_cursor().unwrap();
        let (saved, event) = h.db.pair_peer(&p).unwrap();
        assert!(!saved.revoked);
        assert_eq!(event.body, EventBody::DevicePaired { peer_id: p.id.clone(), name: p.name.clone() });
        assert_eq!(h.db.events_after(before, &Default::default(), 10).unwrap().events, [event]);
        h.db.revoke_peer(&p.id).unwrap();
    }
}

#[test]
fn approvals_authorize_one_caller() {
    let h = Home::new();
    let (one, two) = (peer("peer_one"), peer("peer_two"));
    h.db.save_peer(&one).unwrap();
    let caller = Caller::Peer(one.id.clone());
    let (approval, event) = h.db.request_approval(&caller, &request(b"jar")).unwrap();
    assert!(event.is_some());
    assert_eq!((approval.peer_id.as_ref(), approval.granted), (Some(&one.id), None));
    let (same, event) = h.db.request_approval(&caller, &request(b"jar")).unwrap();
    assert_eq!((same.id, event), (approval.id.clone(), None));
    assert_eq!(h.db.approvals(true).unwrap().len(), 1);

    // A denial stands until the local user reverses it.
    h.db.decide_approval(&approval.id, false).unwrap();
    assert!(h.db.request_approval(&caller, &request(b"jar")).unwrap().1.is_none());
    let wanted = [request(b"jar"), request(b"other")];
    assert_eq!(h.db.approved(&caller, &wanted).unwrap(), []);
    let (granted, event) = h.db.decide_approval(&approval.id, true).unwrap();
    assert_eq!(granted.granted, Some(true));
    assert!(matches!(event.unwrap().body, EventBody::ApprovalDecided { granted: true, .. }));
    assert!(h.db.decide_approval(&approval.id, true).unwrap().1.is_none());
    assert!(h.db.approvals(true).unwrap().is_empty());

    assert_eq!(h.db.approved(&caller, &wanted).unwrap(), wanted[..1]);
    assert!(h.db.has_approved(&caller, &wanted[0].digest).unwrap());
    for other in [Caller::Peer(two.id), Caller::Local] {
        assert_eq!(h.db.approved(&other, &wanted).unwrap(), []);
        assert!(!h.db.has_approved(&other, &wanted[0].digest).unwrap());
    }
    // Withdrawing it applies at once.
    h.db.decide_approval(&approval.id, false).unwrap();
    assert_eq!(h.db.approved(&caller, &wanted).unwrap(), []);
}

#[test]
fn an_approval_covers_what_was_shown() {
    let h = Home::new();
    let caller = Caller::Local;
    let shown = request(b"jar");
    let others = [
        ApprovalNeed { permission: Permission::SyncResourcePacks, ..shown.clone() },
        ApprovalNeed { label: "Other mod".into(), ..shown.clone() },
        ApprovalNeed { version: "1.1".into(), ..shown.clone() },
        ApprovalNeed { source: ContentSource::Local { label: "other.jar".into() }, ..shown.clone() },
    ];
    let (first, _) = h.db.request_approval(&caller, &shown).unwrap();
    h.db.decide_approval(&first.id, true).unwrap();
    assert_eq!(h.db.approved(&caller, &others).unwrap(), []);
    let asked = others.each_ref().map(|o| h.db.request_approval(&caller, o).unwrap());
    assert!(asked.iter().all(|(approval, event)| approval.granted.is_none() && event.is_some()));
    // Asking for what is approved does not ask again.
    assert_eq!(h.db.request_approval(&caller, &shown).unwrap().0.granted, Some(true));

    // A new name does not get around a denial, but a denied pack may still be a good mod.
    h.db.decide_approval(&asked[0].0.id, false).unwrap();
    let renamed = ApprovalNeed { label: "New name".into(), ..others[0].clone() };
    let (denied, event) = h.db.request_approval(&caller, &renamed).unwrap();
    assert_eq!((denied.id, event), (asked[0].0.id.clone(), None));
    assert_eq!(h.db.approved(&caller, std::slice::from_ref(&shown)).unwrap(), [shown]);
}

#[test]
fn revoking_removes_everything_the_peer_was_given() {
    let h = Home::new();
    let p = peer("peer_one");
    h.db.save_peer(&p).unwrap();
    h.db.set_peer_connected(&p.id, true).unwrap();
    let caller = Caller::Peer(p.id.clone());
    let (approval, _) = h.db.request_approval(&caller, &request(b"jar")).unwrap();
    h.db.decide_approval(&approval.id, true).unwrap();
    h.db.request_approval(&caller, &request(b"pending")).unwrap();
    let events = h.db.revoke_peer(&p.id).unwrap();
    assert!(matches!(
        events.iter().map(|e| &e.body).collect::<Vec<_>>()[..],
        [
            EventBody::WorkerConnection { connected: false, .. },
            EventBody::ApprovalDecided { granted: false, .. },
            EventBody::DeviceRemoved { .. }
        ]
    ));
    let stored = h.db.peer(&p.id).unwrap();
    assert!(stored.revoked && !stored.connected);
    assert!(h.db.approvals(false).unwrap().is_empty());
    assert!(!h.db.has_approved(&caller, &Digest::of(b"jar")).unwrap());
    // A connection racing with the revocation does not count.
    assert!(h.db.set_peer_connected(&p.id, true).unwrap().is_none());
}

fn at(millis: i64) -> Timestamp {
    Timestamp::from_unix_millis(1_767_225_600_000 + millis)
}

fn member(id: &str, joined: i64, removed: Option<i64>) -> Member {
    Member {
        id: PeerId(id.into()),
        name: format!("Device {id}"),
        roles: Roles { controller: false, worker: true },
        addresses: vec!["192.0.2.7:4000".into()],
        joined_at: at(joined),
        removed_at: removed.map(at),
    }
}

const ME: &str = "peer_me";
const FROM: &str = "peer_from";

fn merge(h: &Home, members: &[Member]) -> frameport_store::Merged {
    h.db.merge_members(&PeerId(ME.into()), &PeerId(FROM.into()), members).unwrap()
}

#[test]
fn another_member_introduces_new_devices() {
    let h = Home::new();
    h.db.save_peer(&peer(FROM)).unwrap();
    let merged = merge(&h, &[member("peer_new", 10, None), member(ME, 0, Some(5)), member(FROM, 0, Some(5))]);
    assert_eq!(merged.joined.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(), ["peer_new"]);
    assert!(merged.removed.is_empty());
    assert!(
        matches!(&merged.events[..], [e] if matches!(&e.body, EventBody::DeviceJoined { introduced_by, .. } if introduced_by.as_str() == FROM))
    );
    let new = h.db.peer(&PeerId("peer_new".into())).unwrap();
    assert_eq!((new.revoked, new.paired_at, new.permissions), (false, at(10), Permissions::default()));
    assert_eq!(new.introduced_by, Some(PeerId(FROM.into())));
    // Neither this device nor the sender changes.
    assert!(!h.db.peer(&PeerId(FROM.into())).unwrap().revoked);
    assert!(h.db.peer(&PeerId(ME.into())).is_err());
    // Hearing it again changes nothing.
    assert!(!merge(&h, &[member("peer_new", 10, None)]).changed());
}

#[test]
fn the_newer_word_about_a_device_wins() {
    let h = Home::new();
    merge(&h, &[member("peer_a", 10, None)]);
    // An old removal does not count.
    assert!(!merge(&h, &[member("peer_a", 0, Some(5))]).changed());
    let removed = merge(&h, &[member("peer_a", 10, Some(20))]);
    assert_eq!(removed.removed, [PeerId("peer_a".into())]);
    assert!(removed.events.iter().any(|e| matches!(e.body, EventBody::DeviceRemoved { .. })));
    let record = h.db.peer(&PeerId("peer_a".into())).unwrap();
    assert_eq!((record.revoked, record.revoked_at), (true, Some(at(20))));
    // A member that still trusts it from before cannot bring it back.
    assert!(!merge(&h, &[member("peer_a", 10, None)]).changed());
    // Joining again later can.
    let back = merge(&h, &[member("peer_a", 30, None)]);
    assert_eq!(back.joined.len(), 1);
    assert!(!h.db.peer(&PeerId("peer_a".into())).unwrap().revoked);
}

#[test]
fn a_removal_wins_a_tie_and_is_kept_for_strangers() {
    let h = Home::new();
    merge(&h, &[member("peer_a", 10, None)]);
    assert_eq!(merge(&h, &[member("peer_a", 10, Some(10))]).removed.len(), 1);
    // A device that left before this one heard of it is remembered as gone.
    assert!(!merge(&h, &[member("peer_b", 0, Some(5))]).changed());
    assert!(h.db.peer(&PeerId("peer_b".into())).unwrap().revoked);
    assert!(!merge(&h, &[member("peer_b", 0, None)]).changed());
}

#[test]
fn a_directly_paired_device_keeps_its_permissions() {
    let h = Home::new();
    let mut direct = peer("peer_a");
    direct.paired_at = at(10);
    direct.permissions.0.insert(Permission::InstallMods, Grant::Allow);
    h.db.save_peer(&direct).unwrap();
    let mut news = member("peer_a", 50, None);
    news.addresses = vec!["198.51.100.4:4000".into()];
    assert!(!merge(&h, &[news]).changed());
    let record = h.db.peer(&PeerId("peer_a".into())).unwrap();
    assert_eq!((record.permissions, record.introduced_by), (direct.permissions, None));
    assert_eq!(record.addresses, ["192.0.2.1:4000", "198.51.100.4:4000"]);
    // What this device says about others carries the removal time.
    h.db.revoke_peer(&PeerId("peer_a".into())).unwrap();
    let told = h.db.members().unwrap();
    assert!(told[0].removed_at.is_some());
}
