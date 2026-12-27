use crate::fixture::*;
use frameport_core::{
    Digest, ErrorCode, PeerId,
    event::EventBody,
    peer::{Caller, Grant, Permission, Permissions},
    profile::ContentSource,
};
use frameport_store::ApprovalRequest;

fn request(content: &[u8]) -> ApprovalRequest {
    ApprovalRequest {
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
    let digest = Digest::of(b"jar");
    let (approval, event) = h.db.request_approval(&caller, &request(b"jar")).unwrap();
    assert!(event.is_some());
    assert_eq!((approval.peer_id.as_ref(), approval.granted), (Some(&one.id), None));
    let (same, event) = h.db.request_approval(&caller, &request(b"jar")).unwrap();
    assert_eq!((same.id, event), (approval.id.clone(), None));
    assert_eq!(h.db.approvals(true).unwrap().len(), 1);

    // A denial stands until the local user reverses it.
    h.db.decide_approval(&approval.id, false).unwrap();
    assert!(h.db.request_approval(&caller, &request(b"jar")).unwrap().1.is_none());
    let wanted = [digest.clone(), Digest::of(b"other")];
    assert_eq!(h.db.unauthorized(&caller, &wanted).unwrap(), wanted);
    let (granted, event) = h.db.decide_approval(&approval.id, true).unwrap();
    assert_eq!(granted.granted, Some(true));
    assert!(matches!(event.unwrap().body, EventBody::ApprovalDecided { granted: true, .. }));
    assert!(h.db.decide_approval(&approval.id, true).unwrap().1.is_none());
    assert!(h.db.approvals(true).unwrap().is_empty());

    assert_eq!(h.db.unauthorized(&caller, &wanted).unwrap(), [Digest::of(b"other")]);
    for other in [Caller::Peer(two.id), Caller::Local] {
        assert_eq!(h.db.unauthorized(&other, &wanted).unwrap(), wanted);
    }
    // Withdrawing it means the peer has to ask again.
    h.db.deauthorize(&caller, &digest).unwrap();
    assert!(h.db.request_approval(&caller, &request(b"jar")).unwrap().1.is_some());
}

#[test]
fn revoking_removes_everything_the_peer_was_given() {
    let h = Home::new();
    let p = peer("peer_one");
    h.db.save_peer(&p).unwrap();
    h.db.set_peer_connected(&p.id, true).unwrap();
    let caller = Caller::Peer(p.id.clone());
    h.db.authorize(&caller, &Digest::of(b"jar")).unwrap();
    h.db.request_approval(&caller, &request(b"pending")).unwrap();
    let events = h.db.revoke_peer(&p.id).unwrap();
    assert!(matches!(
        events.iter().map(|e| &e.body).collect::<Vec<_>>()[..],
        [
            EventBody::WorkerConnection { connected: false, .. },
            EventBody::ApprovalDecided { granted: false, .. }
        ]
    ));
    let stored = h.db.peer(&p.id).unwrap();
    assert!(stored.revoked && !stored.connected);
    assert!(h.db.approvals(false).unwrap().is_empty());
    assert_eq!(h.db.unauthorized(&caller, &[Digest::of(b"jar")]).unwrap().len(), 1);
    // A connection racing with the revocation does not count.
    assert!(h.db.set_peer_connected(&p.id, true).unwrap().is_none());
}
