use crate::*;
use frameport_core::{
    peer::Approval,
    profile::{AssetFile, GameSettings, PackContent, PackEntry, ShaderSelection},
};
use tokio::io::AsyncWriteExt;

fn folder(name: &str, path: &str, bytes: &[u8]) -> PackContent {
    let files = vec![AssetFile { path: path.into(), digest: Digest::of(bytes), size: bytes.len() as u64 }];
    PackContent::Folder { name: name.into(), files, source: ContentSource::Local { label: name.into() } }
}

#[tokio::test(flavor = "multi_thread")]
async fn permission_matrix() {
    use Permission as P;
    let w = World::new().await;
    let plain = ProfileSpec { game: Default::default(), ..spec() };
    let shader = ShaderSelection {
        enabled: true,
        content: folder("Demo Shader", "shaders/final.fsh", b"void main() {}"),
        preset: None,
        options: BTreeMap::new(),
    };
    let pack = PackEntry { enabled: true, content: folder("Demo Pack", "pack.mcmeta", b"{}") };
    let cases = [
        (P::InstallMods, ProfileSpec { mods: vec![mod_entry("demo")], ..plain.clone() }),
        (P::SyncShaders, ProfileSpec { shader: Some(shader), ..plain.clone() }),
        (P::SyncResourcePacks, ProfileSpec { resource_packs: vec![pack], ..plain.clone() }),
        (P::ChangeSettings, spec()),
    ];
    let content = [jar("demo"), b"void main() {}".to_vec(), b"{}".to_vec()];
    for (i, (permission, spec)) in cases.iter().enumerate() {
        for (other, _) in &cases {
            for grant in [Grant::Allow, Grant::Ask, Grant::Deny] {
                // Only `other` is restricted, so it alone decides.
                let name = format!("p{i}{other:?}{grant:?}").to_lowercase();
                let peer = w.peer_with(&name, grants(&[(P::InstallMods, Grant::Allow), (*other, grant)]));
                for bytes in &content {
                    w.send(&peer, bytes).await.unwrap();
                }
                let revision = revision(spec.clone());
                let result = w.worker.activate(&peer, &revision).await;
                let expected = match grant {
                    _ if other != permission => None,
                    Grant::Allow => None,
                    Grant::Ask => Some(ErrorCode::AuthorizationRequired),
                    Grant::Deny => Some(ErrorCode::PermissionDenied),
                };
                assert_eq!(result.err().map(|e| e.code), expected, "{permission:?} with {other:?}={grant:?}");
                let report = w.worker.diff(&peer, &revision).await.unwrap();
                assert_eq!(report.ready, expected.is_none());
            }
        }
    }

    // Submitting is separate from all of these.
    for (grant, expected) in
        [(Grant::Deny, ErrorCode::PermissionDenied), (Grant::Ask, ErrorCode::AuthorizationRequired)]
    {
        let peer =
            w.peer_with(&format!("submit{grant:?}").to_lowercase(), grants(&[(P::SubmitRenders, grant)]));
        let offer = w.job(&peer, &format!("job_{grant:?}"), json!({})).await;
        assert_eq!(code(w.worker.offer(&peer, &offer).await), expected);
        assert_eq!(w.worker.job_status(&peer, &offer.job_id, 1).await.unwrap(), None);
    }
    let nothing = w.peer_with("nothing", Permissions(BTreeMap::new()));
    assert_eq!(code(w.send(&nothing, b"x").await), ErrorCode::PermissionDenied);
    let stranger = Caller::Peer("peer_unknown".into());
    assert_eq!(code(w.worker.info(&stranger).await), ErrorCode::PermissionDenied);
}

fn approvals(e: &Error) -> Vec<Approval> {
    serde_json::from_value(e.details.as_ref().unwrap()["approvals"].clone()).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_jar_needs_approval_for_each_device() {
    let w = World::new().await;
    let (a, b) = (w.peer("a"), w.peer("b"));
    let mut requests = w.worker.approval_requests();
    let revision = with_mod("demo");
    let e = w.worker.activate(&a, &revision).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::AuthorizationRequired);
    let asked = approvals(&e);
    assert_eq!((asked.len(), asked[0].label.as_str(), asked[0].granted), (1, "demo", None));
    assert_eq!(asked[0].digest, revision.spec.mods[0].asset.digest);
    assert_eq!(requests.recv().await.unwrap(), asked[0]);

    // Asking again does not ask twice, and sending the file is not enough.
    w.send(&a, &jar("demo")).await.unwrap();
    assert_eq!(code(w.worker.activate(&a, &revision).await), ErrorCode::AuthorizationRequired);
    assert_eq!(w.store.db.approvals(true).unwrap().len(), 1);
    assert!(requests.try_recv().is_err());

    w.worker.decide_approval(&asked[0].id, false).await.unwrap();
    assert_eq!(code(w.worker.activate(&a, &revision).await), ErrorCode::PermissionDenied);
    w.worker.decide_approval(&asked[0].id, true).await.unwrap();
    w.worker.activate(&a, &revision).await.unwrap();

    // The approval covers neither another JAR nor another device.
    w.send(&a, &jar("other")).await.unwrap();
    assert_eq!(code(w.worker.activate(&a, &with_mod("other")).await), ErrorCode::AuthorizationRequired);
    w.send(&b, &jar("demo")).await.unwrap();
    assert_eq!(code(w.worker.activate(&b, &revision).await), ErrorCode::AuthorizationRequired);
    // The local user needs none.
    w.worker.activate(&Caller::Local, &revision).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn permissions_are_checked_again_at_offer_and_start() {
    let w = World::new().await;
    let a = w.peer("a");
    let revision = with_mod("demo");
    w.send(&a, &jar("demo")).await.unwrap();
    let e = w.worker.activate(&a, &revision).await.unwrap_err();
    let approval = approvals(&e)[0].id.clone();
    w.worker.decide_approval(&approval, true).await.unwrap();
    w.worker.activate(&a, &revision).await.unwrap();

    let blocker = w.job(&Caller::Local, "job_blocker", slow()).await;
    w.worker.offer(&Caller::Local, &blocker).await.unwrap();
    w.job(&a, "unused", json!({})).await;
    w.worker.offer(&a, &offer("job_a", &revision, json!({}))).await.unwrap();

    w.worker.decide_approval(&approval, false).await.unwrap();
    let refused = w.worker.offer(&a, &offer("job_b", &revision, json!({}))).await;
    assert_eq!(code(refused), ErrorCode::PermissionDenied);
    w.worker.cancel(&Caller::Local, &"job_blocker".into(), 1).await.unwrap();
    let status = w.wait(&a, "job_a", JobState::is_terminal).await;
    assert_eq!((status.state, error(&status).code), (JobState::Failed, ErrorCode::PermissionDenied));
    assert!(!w.renderer.started.lock().unwrap().contains(&"job_a".to_owned()));
}

#[tokio::test(flavor = "multi_thread")]
async fn peers_cannot_see_each_other() {
    let w = World::new().await;
    let (a, b) = (w.peer("a"), w.peer("b"));
    w.run(&a, "job_a", json!({})).await;

    let id = JobId::from("job_a");
    assert_eq!(w.worker.job_status(&b, &id, 1).await.unwrap(), None);
    assert_eq!(code(w.worker.cancel(&b, &id, 1).await), ErrorCode::NotFound);
    assert_eq!(code(w.worker.acknowledge(&b, &id, 1).await), ErrorCode::NotFound);
    for kind in [ArtifactKind::Video, ArtifactKind::Log] {
        assert_eq!(code(w.read(&b, "job_a", kind, 0).await), ErrorCode::NotFound);
    }
    let mut updates = w.worker.updates(&b, 0).await.unwrap();
    assert!(timeout(Duration::from_millis(100), updates.next()).await.is_err());

    // An object someone else sent looks absent, and naming it is not enough to use it.
    let wanted = [(Digest::of(REPLAY), REPLAY.len() as u64)];
    assert!(w.worker.missing(&a, &wanted).await.unwrap().is_empty());
    assert_eq!(w.worker.missing(&b, &wanted).await.unwrap()[0].have, 0);
    let revision = revision(spec());
    let stolen = offer("job_b", &revision, json!({}));
    assert_eq!(code(w.worker.offer(&b, &stolen).await), ErrorCode::ProfileMismatch);
    w.worker.activate(&b, &revision).await.unwrap();
    assert_eq!(code(w.worker.offer(&b, &stolen).await), ErrorCode::InputMissing);
    let guess = Box::pin(std::io::Cursor::new(vec![0; REPLAY.len()]));
    let guessed = w.worker.put_blob(&b, &wanted[0].0, wanted[0].1, 0, guess).await;
    assert_eq!(code(guessed), ErrorCode::DigestMismatch);
    assert_eq!(w.worker.missing(&b, &wanted).await.unwrap().len(), 1);

    // Having the data is.
    for content in [REPLAY, CAMERA] {
        w.send(&b, content).await.unwrap();
    }
    w.worker.offer(&b, &stolen).await.unwrap();
    // Job IDs are the controller's, so another device may not reuse one.
    assert_eq!(
        code(w.worker.offer(&b, &offer("job_a", &revision, json!({}))).await),
        ErrorCode::PermissionDenied
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn only_the_sender_resumes_a_transfer() {
    let w = World::new().await;
    let (a, b) = (w.peer("a"), w.peer("b"));
    let data: Vec<u8> = (0..3 << 20).map(|i: u32| (i / 5) as u8).collect();
    let (digest, size) = (Digest::of(&data), data.len() as u64);
    let half = data.len() / 2;
    let part = |range: std::ops::Range<usize>| Box::pin(std::io::Cursor::new(data[range].to_vec()));

    let cut = w.worker.put_blob(&a, &digest, size, 0, part(0..half)).await;
    assert_eq!(code(cut), ErrorCode::TransferInterrupted);
    let wanted = [(digest.clone(), size)];
    assert_eq!(w.worker.missing(&a, &wanted).await.unwrap()[0].have, half as u64);
    assert_eq!(w.worker.missing(&b, &wanted).await.unwrap()[0].have, 0);
    let stolen = w.worker.put_blob(&b, &digest, size, half as u64, part(half..data.len())).await;
    assert_eq!(code(stolen), ErrorCode::TransferInterrupted);

    // Resuming survives a restart of the worker.
    let w = w.crash().await;
    assert_eq!(w.worker.missing(&a, &wanted).await.unwrap()[0].have, half as u64);
    w.worker.put_blob(&a, &digest, size, half as u64, part(half..data.len())).await.unwrap();
    assert!(w.worker.missing(&a, &wanted).await.unwrap().is_empty());
    assert_eq!(w.worker.missing(&b, &wanted).await.unwrap().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_revoked_peer_loses_everything() {
    let w = World::new().await;
    let (a, b) = (w.peer("a"), w.peer("b"));
    let Caller::Peer(id) = &a else { unreachable!() };
    w.run(&a, "job_done", json!({})).await;
    let offer = w.job(&a, "job_active", slow()).await;
    w.worker.offer(&a, &offer).await.unwrap();
    w.wait(&a, "job_active", |s| s == JobState::Rendering).await;
    let queued = w.job(&a, "job_queued", json!({})).await;
    w.worker.offer(&a, &queued).await.unwrap();
    let mut updates = w.worker.updates(&a, 0).await.unwrap();

    w.store.db.revoke_peer(id).unwrap();
    assert_eq!(code(w.worker.info(&a).await), ErrorCode::PeerRevoked);
    assert_eq!(code(w.worker.diff(&a, &revision(spec())).await), ErrorCode::PeerRevoked);
    assert_eq!(code(w.worker.missing(&a, &[]).await), ErrorCode::PeerRevoked);
    assert_eq!(code(w.send(&a, b"x").await), ErrorCode::PeerRevoked);
    assert_eq!(code(w.worker.activate(&a, &revision(spec())).await), ErrorCode::PeerRevoked);
    assert_eq!(code(w.worker.offer(&a, &offer).await), ErrorCode::PeerRevoked);
    assert_eq!(code(w.worker.job_status(&a, &offer.job_id, 1).await), ErrorCode::PeerRevoked);
    assert_eq!(code(w.worker.cancel(&a, &offer.job_id, 1).await), ErrorCode::PeerRevoked);
    assert_eq!(code(w.worker.updates(&a, 0).await), ErrorCode::PeerRevoked);
    assert_eq!(code(w.read(&a, "job_done", ArtifactKind::Video, 0).await), ErrorCode::PeerRevoked);
    assert_eq!(code(w.worker.acknowledge(&a, &offer.job_id, 1).await), ErrorCode::PeerRevoked);

    w.worker.forget_peer(id).await.unwrap();
    // An open stream ends too.
    assert_eq!(code(updates.next().await.unwrap()), ErrorCode::PeerRevoked);
    assert!(updates.next().await.is_none());
    // The queue is free again and nothing is left.
    assert_eq!(w.run(&b, "job_b", json!({})).await.state, JobState::Returning);
    let open = w.store.db.unacknowledged_worker_jobs().unwrap();
    assert_eq!(open.iter().map(|j| j.offer.job_id.as_str()).collect::<Vec<_>>(), ["job_b"]);
    assert_eq!(w.job_dirs().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn limits_apply_before_anything_is_staged() {
    let full = World::with(|c| c.quotas.reserve_bytes = u64::MAX).await;
    let a = full.peer("a");
    assert_eq!(code(full.send(&a, REPLAY).await), ErrorCode::InsufficientDisk);
    assert_eq!(full.worker.info(&a).await.unwrap().free_bytes, 0);
    // Content that got there earlier does not help.
    for content in [REPLAY, CAMERA] {
        full.store.objects.import(content).unwrap();
    }
    let revision = revision(spec());
    full.worker.activate(&Caller::Local, &revision).await.unwrap();
    let e = full.worker.offer(&Caller::Local, &offer("job_a", &revision, json!({}))).await.unwrap_err();
    assert_eq!(
        (e.code, e.retryable, e.available.as_deref()),
        (ErrorCode::InsufficientDisk, false, Some("0 bytes"))
    );
    assert!(full.store.db.unacknowledged_worker_jobs().unwrap().is_empty());

    let w = World::with(|c| {
        c.quotas.max_input_bytes = 100;
        c.limits.max_file_bytes = 1000;
        c.quotas.max_job_bytes = 60;
        c.quotas.max_expanded_bytes = 10;
        c.quotas.max_open_jobs = 1;
    })
    .await;
    let a = w.peer("a");
    assert_eq!(code(w.send(&a, &[0; 1001]).await), ErrorCode::LimitExceeded);
    let first = w.job(&a, "job_a", json!({})).await;
    let mut big = offer("job_big", &revision, json!({}));
    big.inputs.get_mut("replay").unwrap().size = 70;
    assert_eq!(code(w.worker.offer(&a, &big).await), ErrorCode::LimitExceeded);
    w.worker.offer(&a, &first).await.unwrap();
    let second = offer("job_b", &revision, json!({}));
    assert_eq!(code(w.worker.offer(&a, &second).await), ErrorCode::LimitExceeded);

    let w = World::with(|c| c.quotas.max_expanded_bytes = 10).await;
    let a = w.peer("a");
    let mut bomb = w.job(&a, "job_bomb", json!({})).await;
    let archive = jar("demo");
    w.send(&a, &archive).await.unwrap();
    let replay = bomb.inputs.get_mut("replay").unwrap();
    (replay.digest, replay.size) = (Digest::of(&archive), archive.len() as u64);
    assert_eq!(code(w.worker.offer(&a, &bomb).await), ErrorCode::LimitExceeded);

    let mut huge = with_mod("demo");
    huge.spec.mods[0].asset.size = u64::MAX;
    huge.digest = huge.spec.digest();
    assert_eq!(code(w.worker.diff(&a, &huge).await), ErrorCode::LimitExceeded);
}

#[tokio::test(flavor = "multi_thread")]
async fn malformed_offers_are_refused() {
    let w = World::new().await;
    let a = w.peer("a");
    let good = w.job(&a, "job_a", json!({})).await;
    type Change = fn(&mut JobOffer);
    let cases: [(Change, ErrorCode); 9] = [
        (|o| o.job_id = "../../x".into(), ErrorCode::InvalidInput),
        (|o| o.attempt = 0, ErrorCode::InvalidInput),
        (|o| o.inputs.get_mut("replay").unwrap().filename = "../x".into(), ErrorCode::UnsafePath),
        (|o| drop(o.inputs.remove("editor_state")), ErrorCode::InputMissing),
        (|o| drop(o.inputs.insert("extra".into(), o.inputs["replay"].clone())), ErrorCode::InvalidInput),
        (|o| o.manifest.settings.end_tick = 0, ErrorCode::InvalidManifest),
        (|o| o.manifest.settings.encoder = Some("libx264".into()), ErrorCode::UnsupportedSetting),
        (|o| o.manifest.renderer = "other".into(), ErrorCode::ProfileMismatch),
        (
            |o| o.manifest.extensions.get_mut(SIMULATION_EXTENSION).unwrap().version = 2,
            ErrorCode::UnsupportedExtension,
        ),
    ];
    for (change, expected) in cases {
        let mut offer = good.clone();
        change(&mut offer);
        assert_eq!(code(w.worker.offer(&a, &offer).await), expected);
    }
    let mut altered = revision(spec());
    altered.spec.export.bitrate += 1;
    assert_eq!(code(w.worker.activate(&a, &altered).await), ErrorCode::DigestMismatch);
    assert!(w.store.db.unacknowledged_worker_jobs().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn parallel_uploads_share_the_free_space() {
    let w = World::with(|c| {
        // An unlimited size, so that the disk decides.
        c.quotas.max_input_bytes = u64::MAX;
    })
    .await;
    let a = w.peer("a");
    // Two of these do not fit. Nothing near this size is really written.
    let size = w.worker.info(&a).await.unwrap().free_bytes / 3 * 2;
    let (one, two) = (Digest::of(b"one"), Digest::of(b"two"));
    let (mut sender, receiver) = tokio::io::duplex(1);
    let first = w.worker.put_blob(&a, &one, size, 0, Box::pin(receiver));
    let second = async {
        // The buffer holds one byte, so this returns once the upload was admitted.
        sender.write_all(b"xy").await.unwrap();
        let result = w.worker.put_blob(&a, &two, size, 0, Box::pin(tokio::io::empty())).await;
        assert_eq!(code(result), ErrorCode::InsufficientDisk);
        assert!(w.worker.info(&a).await.unwrap().free_bytes < size);
        drop(sender);
    };
    let (first, ()) = tokio::join!(first, second);
    assert_eq!(code(first), ErrorCode::TransferInterrupted);

    // What an ended upload did not use is free again.
    let result = w.worker.put_blob(&a, &two, size, 0, Box::pin(tokio::io::empty())).await;
    assert_eq!(code(result), ErrorCode::TransferInterrupted);
}

#[tokio::test(flavor = "multi_thread")]
async fn activated_revisions_do_not_pile_up() {
    let w = World::new().await;
    let (a, b) = (w.peer("a"), w.peer("b"));
    let kept = |n: u32| {
        let game = GameSettings { render_distance: Some(2 + n), ..Default::default() };
        revision(ProfileSpec { game, ..spec() })
    };
    // One revision has an unfinished job, another one belongs to someone else.
    let blocker = w.job(&Caller::Local, "job_blocker", slow()).await;
    w.worker.offer(&Caller::Local, &blocker).await.unwrap();
    let (used, other) = (kept(0), kept(1));
    w.worker.activate(&a, &used).await.unwrap();
    for content in [REPLAY, CAMERA] {
        w.send(&a, content).await.unwrap();
    }
    w.worker.offer(&a, &offer("job_a", &used, json!({}))).await.unwrap();
    w.worker.activate(&b, &other).await.unwrap();
    let mut last = None;
    for n in 0..40 {
        let text = [("config/demo.txt".to_owned(), n.to_string())].into();
        let revision = revision(ProfileSpec { config_files: text, ..spec() });
        w.worker.activate(&a, &revision).await.unwrap();
        last = Some(revision);
    }
    let known = w.store.db.worker_revisions().unwrap();
    assert!(known.len() < 30, "{} revisions are kept", known.len());
    for revision in [used, other, last.unwrap()] {
        assert!(w.store.db.worker_revision(&revision.digest).unwrap().is_some());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn configuration_text_counts_as_content() {
    let files = |n: usize, bytes: usize| {
        let file = |i| (format!("config/{i}.txt"), "x".repeat(bytes));
        revision(ProfileSpec { config_files: (0..n).map(file).collect(), ..spec() })
    };
    let w = World::new().await;
    let a = w.peer("a");
    w.worker.activate(&a, &files(3, 1 << 20)).await.unwrap();
    assert_eq!(code(w.worker.activate(&a, &files(5, 1 << 20)).await), ErrorCode::LimitExceeded);

    let full = World::with(|c| c.quotas.reserve_bytes = u64::MAX).await;
    let a = full.peer("a");
    assert_eq!(code(full.worker.activate(&a, &files(1, 1)).await), ErrorCode::InsufficientDisk);
}
