//! Shots that go to whichever worker of the network is free.

use super::{
    remote::{Cable, OPEN, pair_through_cable, renderer},
    *,
};
use frameport_core::{
    api::WorkerEntry,
    job::WorkerTarget,
    peer::{Grant, PeerRecord, Permission},
};
use std::collections::HashSet;

/// A desk that does not render, and two computers that do.
struct Trio {
    desk: Device,
    studio: Device,
    attic: Device,
    cables: Vec<Cable>,
}

impl Trio {
    async fn new() -> Self {
        let (desk, studio, attic) = tokio::join!(
            Device::with(Settings { simulated_renderer: false, ..settings("Desk") }),
            Device::with(renderer("Studio")),
            Device::with(renderer("Attic")),
        );
        let cables = vec![pair_through_cable(&desk, &studio).await, pair_through_cable(&desk, &attic).await];
        let trio = Self { desk, studio, attic, cables };
        trio.connected(&["Studio", "Attic"]).await;
        trio
    }

    /// Waits until exactly these workers are connected.
    async fn connected(&self, names: &[&str]) {
        soon(async {
            loop {
                let workers: Vec<WorkerEntry> = self.desk.call(Request::WorkersList).await;
                let remote = workers.iter().filter(|w| w.connected && w.target != WorkerTarget::Local);
                let connected: Vec<_> = remote.map(|w| w.name.as_str()).collect();
                if names.iter().all(|n| connected.contains(n)) && connected.len() == names.len() {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await;
    }

    async fn submit(&self, id: &str, shots: Vec<ShotManifest>, worker: Option<&str>) -> Vec<Job> {
        let batch = SubmitBatch { worker: worker.map(Into::into), ..self.desk.batch(id, shots) };
        let submitted: Submitted = self.desk.call(Request::SubmitBatch(Box::new(batch))).await;
        submitted.jobs
    }

    async fn peer(&self, name: &str) -> WorkerTarget {
        let known: Vec<PeerRecord> = self.desk.call(Request::DevicesList).await;
        WorkerTarget::Peer(known.into_iter().find(|p| p.name == name).unwrap().id)
    }

    /// Where each job was rendered.
    async fn workers_of(&self, jobs: &[Job]) -> HashSet<WorkerTarget> {
        let mut used = HashSet::new();
        for job in jobs {
            let done = self.desk.completes(&job.id).await;
            assert!(done.pool);
            used.insert(done.worker);
        }
        used
    }
}

fn slow(name: &str) -> ShotManifest {
    simulated(name, json!({"delay_ms_per_frame": 25}))
}

#[tokio::test]
async fn shots_without_a_worker_spread_over_the_network() {
    let trio = Trio::new().await;
    let shots = ["a", "b", "c", "d"].map(slow).to_vec();
    let jobs = trio.submit("spread", shots, None).await;
    assert!(jobs.iter().all(|j| j.pool && j.worker == WorkerTarget::Pool));
    let used = trio.workers_of(&jobs).await;
    let expected = HashSet::from([trio.peer("Studio").await, trio.peer("Attic").await]);
    assert_eq!(used, expected);
    assert_eq!(trio.desk.delivered().len(), 12);
    assert!(trio.studio.delivered().is_empty() && trio.attic.delivered().is_empty());
    trio.desk.settles().await;
}

#[tokio::test]
async fn a_worker_that_is_away_leaves_its_shots_to_the_others() {
    let trio = Trio::new().await;
    trio.cables[1].allow(0);
    trio.connected(&["Studio"]).await;
    let jobs = trio.submit("away", vec![shot("a"), shot("b")], Some("any")).await;
    assert_eq!(trio.workers_of(&jobs).await, HashSet::from([trio.peer("Studio").await]));
    trio.cables[1].allow(OPEN);
}

#[tokio::test]
async fn a_shot_that_one_worker_refuses_goes_to_another() {
    let trio = Trio::new().await;
    let desk_on_attic = trio.attic.call::<Vec<PeerRecord>>(Request::DevicesList).await.remove(0);
    let mut permissions = desk_on_attic.permissions.clone();
    permissions.0.insert(Permission::SubmitRenders, Grant::Deny);
    let request = Request::DevicesSetPermissions { peer_id: desk_on_attic.id, permissions };
    let _: PeerRecord = trio.attic.call(request).await;

    let jobs = trio.submit("refused", ["a", "b", "c"].map(slow).to_vec(), Some("any")).await;
    assert_eq!(trio.workers_of(&jobs).await, HashSet::from([trio.peer("Studio").await]));
    assert!(trio.attic.delivered().is_empty());
}

#[tokio::test]
async fn a_shot_that_no_worker_takes_fails() {
    let trio = Trio::new().await;
    for worker in [&trio.studio, &trio.attic] {
        let desk = worker.call::<Vec<PeerRecord>>(Request::DevicesList).await.remove(0);
        let mut permissions = desk.permissions.clone();
        permissions.0.insert(Permission::SubmitRenders, Grant::Deny);
        let _: PeerRecord =
            worker.call(Request::DevicesSetPermissions { peer_id: desk.id, permissions }).await;
    }
    let jobs = trio.submit("nobody", vec![shot("a")], Some("any")).await;
    assert_eq!(trio.desk.fails(&jobs[0].id).await.code, ErrorCode::PermissionDenied);
}

#[tokio::test]
async fn a_named_worker_still_gets_the_shot() {
    let trio = Trio::new().await;
    let jobs = trio.submit("named", vec![shot("a"), shot("b")], Some("Attic")).await;
    assert!(jobs.iter().all(|j| !j.pool));
    for job in jobs {
        assert_eq!(trio.desk.completes(&job.id).await.worker, trio.peer("Attic").await);
    }
}

#[tokio::test]
async fn a_worker_lost_before_it_accepted_gives_the_shot_back_to_the_pool() {
    let trio = Trio::new().await;
    let size: usize = 8 << 20;
    let replay: Vec<u8> =
        (0..size as u64 / 8).flat_map(|n| n.wrapping_mul(0x9E37_79B9).to_le_bytes()).collect();
    std::fs::write(trio.desk.files().join("replay.zip"), &replay).unwrap();
    // Only the attic can take it, and its connection breaks during the upload.
    trio.cables[0].allow(0);
    trio.connected(&["Attic"]).await;
    trio.cables[1].allow(size as u64 / 4);
    let job = trio.submit("lost", vec![shot("a")], Some("any")).await.remove(0);
    trio.connected(&[]).await;
    let waiting = trio.desk.reaches(&job.id, JobState::WaitingForWorker).await;
    assert_eq!((waiting.worker, waiting.attempt), (WorkerTarget::Pool, 2));

    trio.cables[0].allow(OPEN);
    let done = trio.desk.completes(&job.id).await;
    assert_eq!((done.worker, done.attempt), (trio.peer("Studio").await, 2));
    assert_eq!(trio.desk.renders_started(&job.id), 1);
    trio.cables[1].allow(OPEN);
}
