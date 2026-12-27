use crate::fixture::*;
use frameport_core::{
    ErrorCode, PeerId,
    peer::Caller,
    profile::{AssetRef, ContentSource, ModEntry, ProfileSpec},
};
use frameport_store::Change;

fn with_mod(h: &Home, content: &str) -> ProfileSpec {
    let file = h.input(content, "example.jar");
    let mut s = spec("cinematic");
    s.mods.push(ModEntry {
        id: "example".into(),
        version: "1".into(),
        enabled: true,
        asset: AssetRef {
            digest: file.digest,
            size: file.size,
            filename: file.filename,
            source: ContentSource::Local { label: "Example".into() },
        },
    });
    s
}

#[test]
fn edits_add_revisions_and_old_ones_stay_readable() {
    let h = Home::new();
    let one = h.db.save_profile(&spec("cinematic")).unwrap();
    assert_eq!(h.db.save_profile(&spec("cinematic")).unwrap(), one);
    let mut edited = spec("cinematic");
    // Not exactly representable, so this also checks the stored JSON text.
    edited.game.entity_distance = Some(0.1 + 0.2);
    let two = h.db.save_profile(&edited).unwrap();
    assert_eq!((two.number, &two.profile_id), (2, &one.profile_id));
    let undone = h.db.save_profile(&spec("cinematic")).unwrap();
    assert_eq!((undone.number, &undone.digest), (3, &one.digest));

    let h = h.reopen();
    assert_eq!(h.db.profiles().unwrap(), std::slice::from_ref(&undone));
    assert_eq!(h.db.profile(one.profile_id.as_str()).unwrap(), undone);
    let stored = h.db.revision(&two.digest).unwrap();
    assert_eq!(stored, two);
    assert_eq!(stored.spec.digest(), two.digest);
    assert_eq!(h.db.profile("absent").unwrap_err().code, ErrorCode::NotFound);
}

#[test]
fn profiles_in_use_cannot_be_deleted() {
    let h = Home::new();
    let job = h.submit("a");
    let profile = h.revision();
    assert_eq!(h.db.delete_profile(&profile.profile_id).unwrap_err().code, ErrorCode::InvalidState);
    h.db.change_job(&job.id, 1, Change::Failed(failure())).unwrap();
    h.db.delete_profile(&profile.profile_id).unwrap();
    assert!(h.db.profiles().unwrap().is_empty());
    // The finished job can still be retried on its frozen revision.
    h.db.change_job(&job.id, 1, Change::Retry).unwrap();
    assert_eq!(h.db.revision(&job.profile_revision).unwrap().spec, profile.spec);
    // The name is free again.
    assert_ne!(h.revision().profile_id, profile.profile_id);
}

#[test]
fn newest_revision_pins_its_assets() {
    let h = Home::new();
    let old = with_mod(&h, "old jar");
    let new = with_mod(&h, "new jar");
    h.db.save_profile(&old).unwrap();
    let saved = h.db.save_profile(&new).unwrap();
    assert_eq!(h.objects.evict(0).unwrap().objects, 1);
    let kept = &new.mods[0].asset;
    assert!(h.objects.contains(&kept.digest, kept.size).unwrap());
    h.db.delete_profile(&saved.profile_id).unwrap();
    assert_eq!(h.objects.evict(0).unwrap().objects, 0);
}

#[test]
fn worker_revisions_are_kept_by_activation_order() {
    let h = Home::new();
    let peer = Caller::Peer(PeerId("peer_a".into()));
    let one = h.db.save_profile(&spec("one")).unwrap();
    let two = h.db.save_profile(&spec("two")).unwrap();
    h.db.save_worker_revision(&Caller::Local, &one).unwrap();
    assert_eq!(h.db.worker_revision(&two.digest).unwrap(), None);
    h.db.save_worker_revision(&peer, &two).unwrap();
    assert_eq!(h.db.worker_revision(&one.digest).unwrap(), Some(one.clone()));
    assert_eq!(h.db.worker_revisions().unwrap(), [two.clone(), one.clone()]);
    assert!(h.db.has_worker_revision(&peer, &two.digest).unwrap());
    assert!(!h.db.has_worker_revision(&peer, &one.digest).unwrap());

    // Activating it again makes it the newest one. Only old ones go.
    h.db.save_worker_revision(&peer, &one).unwrap();
    for n in 0..15 {
        let revision = h.db.save_profile(&spec(&format!("next {n}"))).unwrap();
        h.db.save_worker_revision(&peer, &revision).unwrap();
    }
    assert!(!h.db.has_worker_revision(&peer, &two.digest).unwrap());
    assert!(h.db.has_worker_revision(&peer, &one.digest).unwrap());
    assert!(h.db.has_worker_revision(&Caller::Local, &one.digest).unwrap());
}
