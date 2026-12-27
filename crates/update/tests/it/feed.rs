//! Metadata, selection and download against a real signed repository.

use crate::support::*;
use frameport_core::{ErrorCode, Timestamp, api::UpdateChannel::*};
use frameport_update::{CheckOutcome, Config, Hold, Release, SystemVerifier, Updater};
use std::{
    fs,
    sync::{Arc, atomic::Ordering},
};

async fn setup() -> (TestRepo, Server, Client) {
    let repo = TestRepo::new().await;
    let server = Server::start(repo.dir.path().join("www")).await;
    let client = Client::new(&repo, &server);
    (repo, server, client)
}

fn available(outcome: CheckOutcome) -> Release {
    match outcome {
        CheckOutcome::Available { release, .. } => *release,
        other => panic!("expected a release, got {other:?}"),
    }
}

fn no_progress(_: u64, _: u64) {}

#[tokio::test]
async fn valid_update_is_offered_and_downloaded() {
    let (repo, server, client) = setup().await;
    repo.publish(1, &[entry("1.0.0"), entry("1.2.0"), entry("1.10.0")]).await;
    let updater = client.updater();
    let release = available(updater.check(Stable).await.unwrap());
    assert_eq!(release.version.to_string(), "1.10.0", "SemVer order, not text order");
    assert_eq!(release.size, entry("1.10.0").content.len() as u64);

    updater.prepare(&release, &no_progress).await.unwrap();
    // The finished file is reused.
    updater.prepare(&release, &no_progress).await.unwrap();
    assert_eq!(server.payload_requests().len(), 1);
    assert!(updater.status().await.unwrap().last_check.is_some());
}

#[tokio::test]
async fn a_check_sends_nothing_about_the_installation() {
    let (repo, server, client) = setup().await;
    repo.publish(1, &[entry("1.1.0")]).await;
    client.updater().check(Beta).await.unwrap();
    let requests = server.requests.lock().unwrap().join("").to_ascii_lowercase();
    assert!(requests.contains("user-agent: frameport\r\n"));
    for secret in ["1.0.0", "windows", "x86_64", "beta", "cookie", std::env::consts::OS] {
        assert!(!requests.contains(secret), "{secret} in {requests}");
    }
}

#[tokio::test]
async fn current_or_older_releases_are_not_offered() {
    let (repo, _server, mut client) = setup().await;
    repo.publish(1, &[entry("1.0.0"), entry("0.9.0")]).await;
    assert_eq!(client.updater().check(Stable).await.unwrap(), CheckOutcome::UpToDate);
    client.config.current_version = "2.0.0".parse().unwrap();
    assert_eq!(client.updater().check(Stable).await.unwrap(), CheckOutcome::UpToDate);
}

#[tokio::test]
async fn other_platforms_are_never_offered() {
    let (repo, _server, client) = setup().await;
    let mut arm = entry("1.1.0");
    arm.arch = "aarch64";
    let mut mac = entry("1.2.0");
    mac.os = "macos";
    repo.publish(1, &[arm, mac]).await;
    assert_eq!(client.updater().check(Stable).await.unwrap(), CheckOutcome::UpToDate);
}

#[tokio::test]
async fn stable_users_never_see_betas() {
    let (repo, _server, client) = setup().await;
    let mut beta = entry("1.3.0-beta.1");
    beta.channel = "beta";
    let mut mislabelled = entry("1.4.0-beta.1");
    mislabelled.channel = "stable";
    let mut final_beta = entry("1.2.5");
    final_beta.channel = "beta";
    repo.publish(1, &[entry("1.2.0"), beta, mislabelled, final_beta]).await;
    let updater = client.updater();
    assert_eq!(available(updater.check(Beta).await.unwrap()).version.to_string(), "1.4.0-beta.1");
    assert_eq!(available(updater.check(Stable).await.unwrap()).version.to_string(), "1.2.0");

    // A newer stable release also reaches beta users.
    repo.publish(2, &[entry("1.4.0")]).await;
    assert_eq!(available(updater.check(Beta).await.unwrap()).version.to_string(), "1.4.0");
}

#[tokio::test]
async fn tampered_payload_is_deleted() {
    let (repo, _server, client) = setup().await;
    repo.publish(1, &[entry("1.1.0")]).await;
    let updater = client.updater();
    let release = available(updater.check(Stable).await.unwrap());
    let path = repo.payload("Frameport-1.1.0-setup.exe");
    let original = fs::read(&path).unwrap();

    let mut flipped = original.clone();
    flipped[1000] ^= 1;
    let longer = [original.clone(), b"extra".to_vec()].concat();
    for bad in [flipped, longer] {
        fs::write(&path, bad).unwrap();
        let e = updater.prepare(&release, &no_progress).await.unwrap_err();
        assert_eq!(e.code, ErrorCode::UpdateRejected);
        assert!(!e.retryable);
    }
    fs::write(&path, original).unwrap();
    updater.prepare(&release, &no_progress).await.unwrap();
}

#[tokio::test]
async fn tampered_metadata_is_rejected() {
    let (repo, _server, client) = setup().await;
    repo.publish(1, &[entry("1.1.0")]).await;
    for file in ["timestamp.json", "1.snapshot.json", "1.targets.json"] {
        let path = repo.metadata().join(file);
        let original = fs::read_to_string(&path).unwrap();
        fs::write(&path, original.replacen("\"version\": 1", "\"version\": 2", 1)).unwrap();
        let e = client.updater().check(Stable).await.unwrap_err();
        assert_eq!(e.code, ErrorCode::UpdateRejected, "{file}");
        fs::write(&path, original).unwrap();
    }
    available(client.updater().check(Stable).await.unwrap());
}

#[tokio::test]
async fn expired_metadata_is_rejected() {
    let (repo, _server, client) = setup().await;
    repo.publish_until(1, &[entry("1.1.0")], jiff::Timestamp::now() - DAY).await;
    let e = client.updater().check(Stable).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::UpdateRejected);
    assert!(e.message.contains("expired"), "{}", e.message);
}

#[tokio::test]
async fn an_offer_expires_with_its_metadata() {
    let (repo, _server, client) = setup().await;
    let soon = jiff::Timestamp::now() + jiff::SignedDuration::from_millis(1500);
    repo.publish_until(1, &[entry("1.1.0")], soon).await;
    let updater = client.updater();
    let release = available(updater.check(Stable).await.unwrap());
    while jiff::Timestamp::now() <= soon {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    let e = updater.prepare(&release, &no_progress).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::UpdateRejected);
}

/// Copies the folder, so an attacker can replay it later.
fn snapshot_of(repo: &TestRepo) -> tempfile::TempDir {
    let copy = tempfile::tempdir().unwrap();
    for entry in fs::read_dir(repo.metadata()).unwrap() {
        let entry = entry.unwrap();
        fs::copy(entry.path(), copy.path().join(entry.file_name())).unwrap();
    }
    copy
}

fn replay(repo: &TestRepo, copy: &tempfile::TempDir) {
    fs::remove_dir_all(repo.metadata()).unwrap();
    fs::create_dir_all(repo.metadata()).unwrap();
    for entry in fs::read_dir(copy.path()).unwrap() {
        let entry = entry.unwrap();
        fs::copy(entry.path(), repo.metadata().join(entry.file_name())).unwrap();
    }
}

#[tokio::test]
async fn replayed_metadata_is_rejected() {
    let (repo, _server, client) = setup().await;
    repo.publish(1, &[entry("1.1.0")]).await;
    let old = snapshot_of(&repo);
    repo.publish(2, &[entry("1.2.0")]).await;
    available(client.updater().check(Stable).await.unwrap());

    replay(&repo, &old);
    let e = client.updater().check(Stable).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::UpdateRejected);
    assert!(e.message.contains("older"), "{}", e.message);
}

#[tokio::test]
async fn an_older_release_in_newer_metadata_is_rejected() {
    let (repo, _server, client) = setup().await;
    repo.publish(1, &[entry("1.2.0")]).await;
    available(client.updater().check(Stable).await.unwrap());
    repo.publish(2, &[entry("1.1.0")]).await;
    let e = client.updater().check(Stable).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::UpdateRejected);
    assert!(e.message.contains("1.1.0"), "{}", e.message);
}

#[tokio::test]
async fn rotated_keys_are_followed_from_the_pinned_root() {
    let (mut repo, _server, client) = setup().await;
    repo.publish(5, &[entry("1.1.0")]).await;
    available(client.updater().check(Stable).await.unwrap());

    let (old_root, old_online) = (repo.root_key.clone(), repo.online_key.clone());
    repo.root_key = repo.new_key("root-2");
    repo.online_key = repo.new_key("online-2");
    repo.write_root(2, &[&old_root, &repo.root_key], &repo.root_key, &repo.online_key).await;
    // Fresh online keys may start again at a lower metadata version.
    repo.publish(1, &[entry("1.2.0")]).await;
    let first = snapshot_of(&repo);
    assert_eq!(available(client.updater().check(Stable).await.unwrap()).version.to_string(), "1.2.0");

    // Rollback protection still works once the pinned root is out of date.
    repo.publish(2, &[entry("1.3.0")]).await;
    let second = snapshot_of(&repo);
    available(client.updater().check(Stable).await.unwrap());
    replay(&repo, &first);
    assert_eq!(client.updater().check(Stable).await.unwrap_err().code, ErrorCode::UpdateRejected);
    replay(&repo, &second);

    // Metadata from the retired key no longer counts.
    let new_online = std::mem::replace(&mut repo.online_key, old_online);
    let root_two = repo.root(2);
    fs::remove_file(repo.metadata().join("2.root.json")).unwrap();
    repo.publish(9, &[entry("6.6.6")]).await;
    assert_eq!(
        client.updater().check(Stable).await.unwrap_err().code,
        ErrorCode::UpdateRejected,
        "hiding the newer root is a rollback"
    );
    fs::write(repo.metadata().join("2.root.json"), root_two).unwrap();
    assert_eq!(client.updater().check(Stable).await.unwrap_err().code, ErrorCode::UpdateRejected);

    // A root that the previous root did not sign is refused.
    repo.online_key = new_online;
    replay(&repo, &second);
    let rogue = repo.new_key("rogue");
    repo.write_root(3, &[&rogue], &rogue, &rogue).await;
    assert_eq!(client.updater().check(Stable).await.unwrap_err().code, ErrorCode::UpdateRejected);
}

#[tokio::test]
async fn interrupted_download_resumes() {
    let (repo, server, client) = setup().await;
    repo.publish(1, &[entry("1.1.0")]).await;
    let updater = client.updater();
    let release = available(updater.check(Stable).await.unwrap());

    server.cut_payloads.store(true, Ordering::SeqCst);
    let e = updater.prepare(&release, &no_progress).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::TransferInterrupted);
    assert!(e.retryable);

    server.cut_payloads.store(false, Ordering::SeqCst);
    // A new process continues, too.
    client.updater().prepare(&release, &no_progress).await.unwrap();
    let requests = server.payload_requests();
    assert_eq!(requests.len(), 2);
    let half = release.size / 2;
    assert!(requests[1].to_ascii_lowercase().contains(&format!("range: bytes={half}-")), "{requests:?}");
}

#[tokio::test]
async fn offline_checks_are_quiet() {
    let (repo, server, client) = setup().await;
    repo.publish(1, &[entry("1.1.0")]).await;
    let mut offline = client.config.clone();
    // Port 1 on loopback refuses connections.
    let feed = offline.feed.as_mut().unwrap();
    feed.metadata_url.set_port(Some(1)).unwrap();
    let updater = Updater::new(offline, client.verifier.clone()).unwrap();
    assert_eq!(updater.check(Stable).await.unwrap(), CheckOutcome::Offline);
    assert_eq!(updater.status().await.unwrap().last_check, None);
    assert!(server.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn an_incomplete_repository_is_an_error() {
    let (_repo, _server, client) = setup().await;
    let e = client.updater().check(Stable).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::ServiceUnavailable);
}

#[tokio::test]
async fn unconfigured_builds_contact_nobody() {
    let home = tempfile::tempdir().unwrap();
    let config =
        Config::embedded(home.path().into(), "1.0.0".parse().unwrap(), &std::env::current_exe().unwrap())
            .unwrap();
    assert!(config.feed.is_none(), "the test build must not embed a root");
    let updater = Updater::new(config, Arc::new(SystemVerifier::embedded())).unwrap();
    assert_eq!(updater.check(Stable).await.unwrap(), CheckOutcome::NotConfigured);
    assert!(!updater.status().await.unwrap().configured);
    assert_eq!(fs::read_dir(home.path()).unwrap().count(), 0);
}

#[tokio::test]
async fn deferral_survives_a_restart_and_ends() {
    let (repo, _server, client) = setup().await;
    repo.publish(1, &[entry("1.1.0")]).await;
    let release = available(client.updater().check(Stable).await.unwrap());
    let hold = |outcome| match outcome {
        CheckOutcome::Available { hold, .. } => hold,
        other => panic!("{other:?}"),
    };
    let now = Timestamp::now().unix_millis().unwrap();
    let later = Timestamp::from_unix_millis(now + 60_000);
    client.updater().defer(release.version.clone(), later.clone()).await.unwrap();
    assert_eq!(
        hold(client.updater().check(Stable).await.unwrap()),
        Some(Hold::Deferred { until: later.clone() })
    );
    client.updater().defer(release.version.clone(), Timestamp::from_unix_millis(now - 1)).await.unwrap();
    assert_eq!(hold(client.updater().check(Stable).await.unwrap()), None);

    client.updater().defer(release.version, later).await.unwrap();
    repo.publish(2, &[entry("1.2.0")]).await;
    assert_eq!(hold(client.updater().check(Stable).await.unwrap()), None, "a newer release is not deferred");
}

#[tokio::test]
async fn key_rotation_recovers_from_an_inflated_version() {
    let (mut repo, _server, client) = setup().await;
    // A thief with the online key signs a release that no real one can exceed.
    repo.publish(u64::from(u32::MAX), &[entry("999.0.0")]).await;
    available(client.updater().check(Stable).await.unwrap());
    repo.online_key = repo.new_key("online-2");
    repo.write_root(2, &[&repo.root_key], &repo.root_key, &repo.online_key).await;
    repo.publish(1, &[entry("1.1.0")]).await;
    assert_eq!(available(client.updater().check(Stable).await.unwrap()).version.to_string(), "1.1.0");
}
