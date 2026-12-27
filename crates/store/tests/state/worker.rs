use crate::fixture::*;
use frameport_core::{
    ErrorCode, PeerId, Timestamp,
    job::{JobState, Progress},
    peer::Caller,
};
use frameport_store::{LogRole, WorkerUpdate};

fn update(state: JobState) -> WorkerUpdate {
    WorkerUpdate { state, progress: Progress::default(), error: None, result: None }
}

fn caller(id: &str) -> Caller {
    Caller::Peer(PeerId(id.into()))
}

#[test]
fn acceptance_is_journaled_once() {
    let h = Home::new();
    let offer = offer(&h.shot("a", "a"), 1);
    let me = caller("peer_one");
    let (status, new) = h.db.accept_offer(&me, &offer).unwrap();
    assert!(new && status.state == JobState::Preparing);
    h.db.update_worker_job(&offer.job_id, 1, update(JobState::Rendering)).unwrap();

    // The acknowledgement was lost and both sides restarted.
    let h = h.reopen();
    let (status, new) = h.db.accept_offer(&me, &offer).unwrap();
    assert!(!new && status.state == JobState::Rendering);
    assert_eq!(h.db.unacknowledged_worker_jobs().unwrap()[0].offer, offer);

    let mut changed = offer.clone();
    changed.manifest.settings.end_tick += 1;
    assert_eq!(h.db.accept_offer(&me, &changed).unwrap_err().code, ErrorCode::InvalidState);
    assert_eq!(h.db.accept_offer(&caller("peer_two"), &offer).unwrap_err().code, ErrorCode::PermissionDenied);
}

#[test]
fn offers_need_inputs_and_the_newest_attempt() {
    let h = Home::new();
    let shot = h.shot("a", "a");
    h.objects.evict(0).unwrap();
    assert_eq!(
        h.db.accept_offer(&Caller::Local, &offer(&shot, 1)).unwrap_err().code,
        ErrorCode::InputMissing
    );
    let shot = h.shot("a", "a");
    h.db.accept_offer(&Caller::Local, &offer(&shot, 2)).unwrap();
    assert_eq!(
        h.db.accept_offer(&Caller::Local, &offer(&shot, 1)).unwrap_err().code,
        ErrorCode::InvalidState
    );
}

#[test]
fn updates_replay_per_caller_in_sequence_order() {
    let h = Home::new();
    let (one, two) = (caller("peer_one"), caller("peer_two"));
    let (a, b, c) = (offer(&h.shot("a", "a"), 1), offer(&h.shot("b", "b"), 1), offer(&h.shot("c", "c"), 1));
    h.db.accept_offer(&one, &a).unwrap();
    h.db.accept_offer(&two, &b).unwrap();
    h.db.accept_offer(&one, &c).unwrap();
    let last = h.db.update_worker_job(&a.job_id, 1, update(JobState::Rendering)).unwrap();
    assert_eq!(last.seq, 4);
    assert_eq!(*h.db.worker_seq_updates().borrow(), 4);
    let seqs = |who: &Caller, after| {
        h.db.worker_statuses_after(who, after).unwrap().into_iter().map(|s| s.seq).collect::<Vec<_>>()
    };
    assert_eq!(seqs(&one, 0), [3, 4]);
    assert_eq!(seqs(&one, 3), [4]);
    assert_eq!(seqs(&two, 0), [2]);
    assert!(seqs(&two, u64::MAX).is_empty());
    assert!(h.db.worker_status(&two, &a.job_id, 1).unwrap().is_none());
    assert!(h.db.worker_status(&one, &a.job_id, 2).unwrap().is_none());
}

#[test]
fn results_stay_pinned_until_acknowledged() {
    let h = Home::new();
    let shot = h.shot("a", "a");
    let o = offer(&shot, 1);
    let me = caller("peer_one");
    h.db.accept_offer(&me, &o).unwrap();
    let video = h.input("video", "out.mp4");
    assert!(h.db.acknowledge(&me, &o.job_id, 1).is_err());
    assert!(h.db.update_worker_job(&o.job_id, 1, update(JobState::Returning)).is_err());
    assert!(h.db.update_worker_job(&o.job_id, 1, update(JobState::Completed)).is_err());
    let returning =
        WorkerUpdate { result: Some(worker_result(video.digest.clone())), ..update(JobState::Returning) };
    h.db.update_worker_job(&o.job_id, 1, returning).unwrap();
    // Going back is not possible.
    assert!(h.db.update_worker_job(&o.job_id, 1, update(JobState::Rendering)).is_err());

    let h = h.reopen();
    h.objects.evict(0).unwrap();
    assert!(h.has(&video) && shot.inputs.values().all(|i| h.has(i)));

    assert_eq!(h.db.acknowledge(&caller("peer_two"), &o.job_id, 1).unwrap_err().code, ErrorCode::NotFound);
    let done = h.db.acknowledge(&me, &o.job_id, 1).unwrap();
    assert!(done.state == JobState::Completed && done.result.is_some());
    assert_eq!(h.db.acknowledge(&me, &o.job_id, 1).unwrap(), done);
    assert!(h.db.unacknowledged_worker_jobs().unwrap().is_empty());
    assert_eq!(h.objects.evict(0).unwrap().objects, 0);
}

#[test]
fn pruning_forgets_only_acknowledged_attempts() {
    let h = Home::new();
    let (a, b) = (offer(&h.shot("a", "a"), 1), offer(&h.shot("b", "b"), 1));
    for o in [&a, &b] {
        h.db.accept_offer(&Caller::Local, o).unwrap();
        h.db.append_log(LogRole::Worker, &o.job_id, 1, "line\n").unwrap();
        let failed = WorkerUpdate { error: Some(failure()), ..update(JobState::Failed) };
        h.db.update_worker_job(&o.job_id, 1, failed).unwrap();
    }
    h.db.acknowledge(&Caller::Local, &a.job_id, 1).unwrap();
    let future = Timestamp::from_unix_millis(4_000_000_000_000);
    assert!(h.db.prune_worker_jobs(&Timestamp::from_unix_millis(0)).unwrap().is_empty());
    assert_eq!(h.db.prune_worker_jobs(&future).unwrap(), [(a.job_id.clone(), 1)]);
    assert!(h.db.worker_job(&a.job_id, 1).unwrap().is_none());
    assert!(h.db.logs(LogRole::Worker, &a.job_id, None).unwrap().is_empty());
    assert!(h.db.worker_job(&b.job_id, 1).unwrap().is_some());
    // Sequence numbers keep rising after pruning.
    let c = offer(&h.shot("c", "c"), 1);
    assert_eq!(h.db.accept_offer(&Caller::Local, &c).unwrap().0.seq, 5);
}
