use super::*;
use frameport_core::{
    api::{OverallState, PairingSession, Status, WorkerEntry},
    manifest::ValidationReport,
    peer::{Approval, Grant, PeerRecord, Permission},
};
use std::{
    net::SocketAddr,
    sync::atomic::{AtomicU64, Ordering::SeqCst},
};
use tokio::net::UdpSocket;
use tokio_util::task::AbortOnDropHandle;

/// Stands between two devices and can cut the connection.
pub(super) struct Cable {
    address: SocketAddr,
    /// Bytes that may still pass towards the worker.
    budget: Arc<AtomicU64>,
    /// Bytes that may still pass towards the controller.
    returns: Arc<AtomicU64>,
    _task: AbortOnDropHandle<()>,
}

pub(super) const OPEN: u64 = u64::MAX / 2;

impl Cable {
    async fn to(port: u16) -> Self {
        let near = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let far = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        far.connect(("127.0.0.1", port)).await.unwrap();
        let address = near.local_addr().unwrap();
        let budget = Arc::new(AtomicU64::new(OPEN));
        let returns = Arc::new(AtomicU64::new(OPEN));
        let (left, left_back) = (budget.clone(), returns.clone());
        let task = tokio::spawn(async move {
            let (mut out, mut back) = (vec![0; 65_536], vec![0; 65_536]);
            let mut client = None;
            loop {
                tokio::select! {
                    Ok((n, from)) = near.recv_from(&mut out) => {
                        client = Some(from);
                        let take = |b: u64| b.checked_sub(n as u64);
                        if left.try_update(SeqCst, SeqCst, take).is_ok() {
                            let _ = far.send(&out[..n]).await;
                        } else {
                            left.store(0, SeqCst);
                        }
                    }
                    Ok(n) = far.recv(&mut back) => {
                        let take = |b: u64| b.checked_sub(n as u64);
                        if left_back.try_update(SeqCst, SeqCst, take).is_err() {
                            left_back.store(0, SeqCst);
                            left.store(0, SeqCst);
                        }
                        if let Some(client) = client && left.load(SeqCst) > 0 {
                            let _ = near.send_to(&back[..n], client).await;
                        }
                    }
                }
            }
        });
        Self { address, budget, returns, _task: AbortOnDropHandle::new(task) }
    }

    pub(super) fn allow(&self, bytes: u64) {
        self.budget.store(bytes, SeqCst);
    }

    async fn is_cut(&self) {
        soon(async {
            while self.budget.load(SeqCst) > 0 {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        })
        .await;
    }
}

struct Pair {
    desk: Device,
    studio: Device,
    cable: Cable,
}

/// A device that only renders.
pub(super) fn renderer(name: &str) -> Settings {
    Settings { roles: Roles { controller: false, worker: true }, ..settings(name) }
}

/// Pairs `desk` with `worker`, which shows the code. Calls go through a cable.
pub(super) async fn pair_through_cable(desk: &Device, worker: &Device) -> Cable {
    let session: PairingSession = worker.call(Request::DevicesPairListen).await;
    let port = session.addresses[0].rsplit(':').next().unwrap().parse().unwrap();
    let cable = Cable::to(port).await;
    let connect = Request::DevicesPairConnect { address: cable.address.to_string(), code: session.code };
    let peer: PeerRecord = desk.call(connect).await;
    let name: Settings = worker.call(Request::SettingsGet).await;
    assert_eq!(peer.name, name.device_name);
    cable
}

impl Pair {
    async fn new() -> Self {
        let (desk, studio) = tokio::join!(
            Device::with(Settings { simulated_renderer: false, ..settings("Desk") }),
            Device::with(renderer("Studio"))
        );
        let cable = pair_through_cable(&desk, &studio).await;
        let pair = Self { desk, studio, cable };
        pair.connects(true).await;
        pair
    }

    /// Revokes the pairing on both sides.
    async fn part(&self) {
        for device in [&self.desk, &self.studio] {
            let known: Vec<PeerRecord> = device.call(Request::DevicesList).await;
            let _: Empty = device.call(Request::DevicesRevoke { peer_id: known[0].id.clone() }).await;
        }
    }

    async fn connects(&self, wanted: bool) {
        soon(async {
            loop {
                let workers: Vec<WorkerEntry> = self.desk.call(Request::WorkersList).await;
                if workers.iter().any(|w| w.name == "Studio" && w.connected == wanted) {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await;
    }

    async fn submit(&self, manifest: ShotManifest) -> Job {
        let request = SubmitShot { worker: Some("Studio".into()), ..self.desk.request(manifest) };
        self.desk.try_submit(request).await.unwrap().jobs.remove(0)
    }

    /// Attempts the worker ever accepted.
    fn renders_started(&self, id: &JobId) -> usize {
        self.desk.states(id).iter().filter(|s| **s == JobState::Rendering).count()
    }
}

#[tokio::test]
async fn a_paired_device_renders_and_the_result_comes_back() {
    let pair = Pair::new().await;
    let job = pair.submit(shot("intro")).await;
    pair.desk.completes(&job.id).await;
    assert_eq!(pair.desk.delivered(), three("intro"));
    assert!(pair.studio.delivered().is_empty());
    pair.desk.settles().await;
}

/// The desk's jobs are not in the studio's queue, but they keep it busy.
#[tokio::test]
async fn a_worker_reports_what_it_does_for_others() {
    let pair = Pair::new().await;
    let status = || pair.studio.call::<Status>(Request::Status);
    assert_eq!(status().await.hosted, 0);
    let (_, mut events) = pair.studio.client.watch(watch_all()).await.unwrap();
    let mut announced = async |wanted: u32| {
        soon(async {
            loop {
                if let EventBody::HostedChanged { hosted } = events.next().await.unwrap().unwrap().body {
                    return assert_eq!(hosted, wanted);
                }
            }
        })
        .await;
    };

    let job = pair.submit(endless("intro")).await;
    pair.desk.reaches(&job.id, JobState::Rendering).await;
    announced(1).await;
    let busy = status().await;
    assert_eq!((busy.state, busy.hosted, busy.active.len()), (OverallState::Active, 1, 0));
    let desk: Status = pair.desk.call(Request::Status).await;
    assert_eq!((desk.hosted, desk.active), (0, vec![job.id.clone()]));

    let _: Job = pair.desk.call(Request::JobsCancel { job_id: job.id }).await;
    announced(0).await;
    assert_eq!(status().await.hosted, 0);
}

#[tokio::test]
async fn a_dropped_connection_does_not_disturb_the_render() {
    let pair = Pair::new().await;
    let job = pair.submit(simulated("intro", json!({"delay_ms_per_frame": 60}))).await;
    pair.desk.reaches(&job.id, JobState::Rendering).await;
    pair.cable.allow(0);
    pair.connects(false).await;
    assert_eq!(pair.desk.job(&job.id).await.state, JobState::Rendering);
    pair.cable.allow(OPEN);
    let done = pair.desk.completes(&job.id).await;
    assert_eq!((done.attempt, pair.renders_started(&job.id)), (1, 1));
    assert_eq!(pair.desk.delivered(), three("intro"));
}

#[tokio::test]
async fn an_interrupted_upload_continues_where_it_stopped() {
    let pair = Pair::new().await;
    let size: usize = 24 << 20;
    let replay: Vec<u8> =
        (0..size as u64 / 8).flat_map(|n| n.wrapping_mul(0x9E37_79B9_7F4A_7C15).to_le_bytes()).collect();
    std::fs::write(pair.desk.files().join("replay.zip"), &replay).unwrap();
    pair.cable.allow(size as u64 / 2);
    let job = pair.submit(shot("intro")).await;
    pair.cable.is_cut().await;
    pair.connects(false).await;
    pair.cable.allow(OPEN);
    assert_eq!(pair.desk.completes(&job.id).await.attempt, 1);
    let sent = OPEN - pair.cable.budget.load(SeqCst);
    assert!(sent < size as u64 * 3 / 4, "{sent} bytes were sent after the interruption");
}

#[tokio::test]
async fn further_files_come_back_from_a_paired_device() {
    let pair = Pair::new().await;
    let mut tracked = shot("intro");
    tracked.settings.camera_track = true;
    let job = pair.submit(tracked).await;
    let done = pair.desk.completes(&job.id).await;
    assert_eq!(done.artifacts.unwrap().files.len(), 1);
    assert_eq!(names(&pair.desk.renders().join("intro.files")), ["camera.json"]);
}

#[tokio::test]
async fn an_interrupted_download_continues_where_it_stopped() {
    let pair = Pair::new().await;
    let mut long = shot("intro");
    // Almost 5 MB of video. Everything before it is small.
    (long.settings.fps, long.settings.end_tick) = (60.0, 4_000);
    pair.cable.returns.store(5 << 19, SeqCst);
    let job = pair.submit(long).await;
    pair.cable.is_cut().await;
    pair.connects(false).await;
    assert_eq!(pair.desk.job(&job.id).await.state, JobState::Returning);
    pair.cable.returns.store(OPEN, SeqCst);
    pair.cable.allow(OPEN);
    let done = pair.desk.completes(&job.id).await;
    assert_eq!((done.attempt, pair.renders_started(&job.id)), (1, 1));
    let size = std::fs::metadata(pair.desk.renders().join("intro.mp4")).unwrap().len();
    let returned = OPEN - pair.cable.returns.load(SeqCst);
    assert!(returned < size * 3 / 4, "{returned} of {size} bytes came after the interruption");
}

#[tokio::test]
async fn a_shot_waits_for_an_offline_worker_and_survives_restarts() {
    let pair = Pair::new().await;
    pair.cable.allow(0);
    pair.connects(false).await;
    let job = pair.submit(shot("intro")).await;
    pair.desk.reaches(&job.id, JobState::WaitingForWorker).await;
    let Pair { desk, studio, cable } = pair;
    let desk = desk.crash().await;
    assert_eq!(desk.job(&job.id).await.state, JobState::WaitingForWorker);
    cable.allow(OPEN);
    desk.completes(&job.id).await;
    drop(studio);
}

#[tokio::test]
async fn a_controller_that_crashed_finds_its_render_again() {
    let pair = Pair::new().await;
    let job = pair.submit(simulated("intro", json!({"delay_ms_per_frame": 30}))).await;
    pair.desk.reaches(&job.id, JobState::Rendering).await;
    let Pair { desk, studio, cable } = pair;
    let desk = desk.crash().await;
    assert_eq!(desk.completes(&job.id).await.attempt, 1);
    assert_eq!(desk.delivered(), three("intro"));
    drop((studio, cable));
}

#[tokio::test]
async fn a_revoked_controller_loses_access_and_its_shots_fail() {
    let pair = Pair::new().await;
    let running = pair.submit(endless("a")).await;
    let waiting = pair.submit(shot("b")).await;
    pair.desk.reaches(&running.id, JobState::Rendering).await;
    let devices: Vec<PeerRecord> = pair.studio.call(Request::DevicesList).await;
    let _: Empty = pair.studio.call(Request::DevicesRevoke { peer_id: devices[0].id.clone() }).await;
    for id in [&running.id, &waiting.id] {
        assert_eq!(pair.desk.fails(id).await.code, ErrorCode::PeerRevoked);
    }
    // The worker stops what nobody may collect any more.
    soon(async {
        while pair.studio.service.inner().local.outstanding() > 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    let status: Status = pair.desk.call(Request::Status).await;
    assert!(status.problems.iter().any(|e| e.code == ErrorCode::PeerRevoked));
}

#[tokio::test]
async fn revoking_a_worker_ends_its_shots() {
    let pair = Pair::new().await;
    let job = pair.submit(endless("a")).await;
    pair.desk.reaches(&job.id, JobState::Rendering).await;
    let devices: Vec<PeerRecord> = pair.desk.call(Request::DevicesList).await;
    let _: Empty = pair.desk.call(Request::DevicesRevoke { peer_id: devices[0].id.clone() }).await;
    assert_eq!(pair.desk.fails(&job.id).await.code, ErrorCode::PeerRevoked);
    let refused = SubmitShot { worker: Some("Studio".into()), ..pair.desk.request(shot("b")) };
    assert_eq!(code(pair.desk.try_submit(refused).await), ErrorCode::PeerRevoked);
}

#[tokio::test]
async fn the_next_shot_is_sent_during_a_render() {
    let pair = Pair::new().await;
    let running = pair.submit(endless("a")).await;
    std::fs::write(pair.desk.files().join("replay.zip"), b"another synthetic replay").unwrap();
    let next = pair.submit(shot("b")).await;
    pair.desk.reaches(&running.id, JobState::Rendering).await;
    let digest = frameport_core::Digest::of(b"another synthetic replay");
    soon(async {
        while !pair.studio.store().objects.contains(&digest, 24).unwrap() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    pair.desk.reaches(&next.id, JobState::Preparing).await;
    let third = pair.submit(shot("c")).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(pair.desk.job(&third.id).await.state, JobState::Queued, "only one shot goes ahead");
    let _: Job = pair.desk.call(Request::JobsCancel { job_id: running.id }).await;
    pair.desk.completes(&next.id).await;
    pair.desk.completes(&third.id).await;
}

#[tokio::test]
async fn pausing_takes_back_the_shot_that_was_sent_early() {
    let pair = Pair::new().await;
    let running = pair.submit(endless("a")).await;
    let next = pair.submit(shot("b")).await;
    pair.desk.reaches(&running.id, JobState::Rendering).await;
    pair.desk.reaches(&next.id, JobState::Preparing).await;
    let _: Status = pair.desk.call(Request::QueuePause).await;
    pair.desk.reaches(&next.id, JobState::Paused).await;
    assert_eq!(pair.desk.job(&running.id).await.state, JobState::Rendering, "the current shot goes on");
    let _: Job = pair.desk.call(Request::JobsCancel { job_id: running.id.clone() }).await;
    pair.desk.outcome(&running.id).await;
    let _: Status = pair.desk.call(Request::QueueResume).await;
    pair.desk.completes(&next.id).await;
}

#[tokio::test]
async fn a_shot_can_be_sent_as_soon_as_pairing_is_done() {
    let pair = Pair::new().await;
    pair.part().await;
    let session: PairingSession = pair.studio.call(Request::DevicesPairListen).await;
    let held = pair.studio.service.inner().network.hold().await;
    let address = pair.cable.address.to_string();
    let connect = pair.desk.call(Request::DevicesPairConnect { address, code: session.code });
    tokio::pin!(connect);
    let early = timeout(Duration::from_millis(500), &mut connect).await;
    assert!(early.is_err(), "pairing is done before the worker trusts this device");
    drop(held);
    let _: PeerRecord = connect.await;
    let job = pair.submit(shot("intro")).await;
    pair.desk.completes(&job.id).await;
}

#[tokio::test]
async fn a_worker_that_was_revoked_here_is_no_problem_any_more() {
    let pair = Pair::new().await;
    let known: Vec<PeerRecord> = pair.studio.call(Request::DevicesList).await;
    let _: Empty = pair.studio.call(Request::DevicesRevoke { peer_id: known[0].id.clone() }).await;
    let network = &pair.desk.service.inner().network;
    let error = soon(async {
        loop {
            if let Some(error) = network.problems().pop() {
                return error;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    assert_eq!(error.code, ErrorCode::PeerRevoked);

    let known: Vec<PeerRecord> = pair.desk.call(Request::DevicesList).await;
    let studio = known[0].id.clone();
    let _: Empty = pair.desk.call(Request::DevicesRevoke { peer_id: studio.clone() }).await;
    assert_eq!(network.problems(), []);
    // A shot that still ran there makes its connection report the end late.
    network.worker_changed(&studio, false, Some(error));
    assert_eq!(network.problems(), []);
}

#[tokio::test]
async fn both_sides_announce_a_pairing() {
    let pair = Pair::new().await;
    pair.part().await;
    let sides = [(&pair.studio, "Desk"), (&pair.desk, "Studio")];
    let mut streams = Vec::new();
    for (device, _) in sides {
        streams.push(soon(device.client.watch(watch_all())).await.unwrap().1);
    }
    let session: PairingSession = pair.studio.call(Request::DevicesPairListen).await;
    let address = pair.cable.address.to_string();
    let _: PeerRecord = pair.desk.call(Request::DevicesPairConnect { address, code: session.code }).await;
    for ((device, other), mut events) in sides.into_iter().zip(streams) {
        let paired = soon(async {
            loop {
                if let EventBody::DevicePaired { peer_id, name } = events.next().await.unwrap().unwrap().body
                {
                    return (peer_id, name);
                }
            }
        })
        .await;
        let known: Vec<PeerRecord> = device.call(Request::DevicesList).await;
        assert!(!known[0].revoked);
        assert_eq!(paired, (known[0].id.clone(), other.to_owned()));
    }
}

#[tokio::test]
async fn validate_predicts_what_happens_to_the_shot() {
    let pair = Pair::new().await;
    let me = pair.studio.call::<Vec<PeerRecord>>(Request::DevicesList).await.remove(0);
    let validate = async || {
        let request = SubmitShot { worker: Some("Studio".into()), ..pair.desk.request(shot("take")) };
        let report: ValidationReport = pair.desk.call(Request::Validate(Box::new(request))).await;
        report
    };
    let allow = async |grant| {
        let mut permissions = me.permissions.clone();
        permissions.0.insert(Permission::SubmitRenders, grant);
        let request = Request::DevicesSetPermissions { peer_id: me.id.clone(), permissions };
        let _: PeerRecord = pair.studio.call(request).await;
    };
    let report = validate().await;
    let asks = |r: &ValidationReport| r.warnings.iter().any(|w| w.contains("has to approve this shot"));
    assert!(report.valid && !asks(&report), "{report:?}");

    // Submitting is the only way to ask, so this is no error.
    allow(Grant::Ask).await;
    let report = validate().await;
    assert!(report.valid && asks(&report), "{report:?}");
    assert!(
        pair.studio.call::<Vec<Approval>>(Request::ApprovalsList { pending_only: true }).await.is_empty()
    );

    allow(Grant::Deny).await;
    let report = validate().await;
    assert_eq!(report.errors.iter().map(|e| e.code).collect::<Vec<_>>(), [ErrorCode::PermissionDenied]);
}
