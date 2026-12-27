//! A child process ends in the middle of its work, without running destructors.

use crate::fixture::*;
use frameport_core::{Digest, api::JobFilter, job::JobState};
use frameport_store::Store;

const CHILD_HOME: &str = "FRAMEPORT_TEST_CRASH_HOME";
const CHILD_EXIT: i32 = 42;
const SIZE: usize = 40 * 1024 * 1024;

fn blob() -> Vec<u8> {
    (0..SIZE).map(|i| (i / 7) as u8).collect()
}

/// Does nothing unless started by the test below.
#[test]
fn crash_child() {
    let Some(home) = std::env::var_os(CHILD_HOME) else { return };
    let store = Store::open(home.as_ref()).unwrap();
    let (replay, _) = store.objects.import(&b"replay"[..]).unwrap();
    let revision = store.db.save_profile(&spec("cinematic")).unwrap();
    let shot = frameport_store::NewJob {
        manifest: manifest("a"),
        inputs: [(
            "replay".to_owned(),
            frameport_core::job::InputRef { digest: replay, size: 6, filename: "replay.zip".into() },
        )]
        .into(),
        input_digest: Digest::of(b"a"),
        profile_revision: revision.digest,
        worker: frameport_core::job::WorkerTarget::Local,
        output_dir: "/out".into(),
        output_label: None,
    };
    store.db.submit("p", &shot).unwrap();
    let blob = blob();
    let mut staged = store.objects.stage(&Digest::of(&blob), SIZE as u64, 0).unwrap();
    for chunk in blob[..SIZE - 1].chunks(1024 * 1024) {
        staged.write(chunk).unwrap();
    }
    // Like a kill, this drops nothing. Unlike `abort`, it leaves no system crash report.
    std::process::exit(CHILD_EXIT);
}

#[test]
fn state_survives_a_killed_process() {
    let dir = tempfile::tempdir().unwrap();
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "crash::crash_child"])
        .env(CHILD_HOME, dir.path())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(CHILD_EXIT));

    let h = Home::at(dir);
    let jobs = h.db.jobs(&JobFilter::default()).unwrap();
    assert_eq!((jobs.len(), jobs[0].state), (1, JobState::Queued));
    // The queued input is still pinned.
    assert_eq!(h.objects.evict(0).unwrap().objects, 1);

    let blob = blob();
    let digest = Digest::of(&blob);
    let have = h.objects.missing(&[(digest.clone(), SIZE as u64)]).unwrap()[0].have;
    assert_eq!(have, 32 * 1024 * 1024, "the last checkpoint is the resume point");
    h.objects.receive(&digest, SIZE as u64, have, &blob[have as usize..]).unwrap();
    h.objects.verify(&digest).unwrap();
}
