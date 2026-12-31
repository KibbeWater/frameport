use crate::fixture::*;
use frameport_core::{
    BatchId, ErrorCode, JobId,
    api::JobFilter,
    event::{Event, EventBody},
    job::{Job, JobState, Progress, WorkerTarget},
};
use frameport_store::Change;

#[test]
fn submission_survives_a_restart() {
    let h = Home::new();
    let shot = h.shot("a", "a");
    let s = h.db.submit("p", &shot).unwrap();
    assert!(!s.existing);
    assert_eq!((s.jobs[0].state, s.jobs[0].attempt, s.jobs[0].cursor), (JobState::Queued, 1, s.cursor));
    assert_eq!(s.events[0].cursor, s.cursor);

    let h = h.reopen();
    let record = h.db.job_record(&s.jobs[0].id).unwrap();
    assert_eq!(record.job, s.jobs[0]);
    assert_eq!((&record.manifest, &record.inputs), (&shot.manifest, &shot.inputs));
    assert_eq!((record.output_dir.as_str(), record.output_label.as_deref()), ("/out", Some("./out")));
    let offer = record.offer();
    assert_eq!(
        (offer.job_id, offer.attempt, offer.input_digest),
        (s.jobs[0].id.clone(), 1, shot.input_digest)
    );
}

#[test]
fn repeating_a_submission_returns_the_same_job() {
    let h = Home::new();
    let first = h.db.submit("p", &h.shot("a", "one")).unwrap();
    let again = h.db.submit("p", &h.shot("a", "one")).unwrap();
    assert!(again.existing && again.events.is_empty());
    assert_eq!(again.jobs, first.jobs);
    assert_eq!(again.cursor, first.cursor);

    let e = h.db.submit("p", &h.shot("a", "two")).unwrap_err();
    assert_eq!(e.code, ErrorCode::ExternalIdConflict);
    assert_eq!(e.details.unwrap()["job_id"], first.jobs[0].id.as_str());

    // The project is the scope.
    assert!(!h.db.submit("other", &h.shot("a", "two")).unwrap().existing);

    // The profile revision is part of the content.
    let mut shot = h.shot("a", "one");
    let mut edited = spec("cinematic");
    edited.export.bitrate += 1;
    shot.profile_revision = h.db.save_profile(&edited).unwrap().digest;
    assert_eq!(h.db.submit("p", &shot).unwrap_err().code, ErrorCode::ExternalIdConflict);
}

#[test]
fn concurrent_identical_submissions_create_one_job() {
    let h = Home::new();
    let shot = h.shot("a", "a");
    let ids: Vec<JobId> = std::thread::scope(|s| {
        let threads: Vec<_> =
            (0..8).map(|_| s.spawn(|| h.db.submit("p", &shot).unwrap().jobs[0].id.clone())).collect();
        threads.into_iter().map(|t| t.join().unwrap()).collect()
    });
    assert!(ids.iter().all(|id| *id == ids[0]));
    assert_eq!(h.db.jobs(&JobFilter::default()).unwrap().len(), 1);
}

#[test]
fn submission_needs_its_inputs_and_profile() {
    let h = Home::new();
    let shot = h.shot("a", "a");
    h.objects.evict(0).unwrap();
    let e = h.db.submit("p", &shot).unwrap_err();
    assert_eq!(e.code, ErrorCode::InputMissing);
    assert_eq!(e.details.unwrap()["inputs"], serde_json::json!(["editor_state", "replay"]));

    let mut shot = h.shot("a", "a");
    shot.profile_revision = shot.input_digest.clone();
    assert_eq!(h.db.submit("p", &shot).unwrap_err().code, ErrorCode::NotFound);
    assert!(h.db.jobs(&JobFilter::default()).unwrap().is_empty());
}

#[test]
fn batches_are_idempotent_and_atomic() {
    let h = Home::new();
    let shots = [h.shot("a", "a"), h.shot("b", "b")];
    let first = h.db.submit_batch("p", "batch", &shots).unwrap();
    assert_eq!(first.jobs.iter().map(|j| j.batch_index).collect::<Vec<_>>(), [0, 1]);
    assert_eq!((first.events.len(), first.cursor), (2, first.events[1].cursor));
    let again = h.db.submit_batch("p", "batch", &shots).unwrap();
    assert!(again.existing);
    assert_eq!((again.batch_id, again.jobs), (first.batch_id, first.jobs.clone()));

    // Changed content, order or length conflicts.
    for other in [
        vec![h.shot("a", "a"), h.shot("b", "changed")],
        vec![h.shot("b", "b"), h.shot("a", "a")],
        vec![h.shot("a", "a")],
    ] {
        let e = h.db.submit_batch("p", "batch", &other).unwrap_err();
        assert_eq!(e.code, ErrorCode::ExternalIdConflict);
    }

    // The second shot exists already, so nothing of the new batch may stay.
    let before = h.db.latest_cursor().unwrap();
    let e = h.db.submit_batch("p", "batch-2", &[h.shot("c", "c"), h.shot("b", "b")]).unwrap_err();
    assert_eq!(e.details.unwrap()["job_id"], first.jobs[1].id.as_str());
    assert_eq!(h.db.jobs(&JobFilter::default()).unwrap().len(), 2);
    assert_eq!(h.db.latest_cursor().unwrap(), before);
    assert!(!h.db.submit_batch("p", "batch-2", &[h.shot("c", "c")]).unwrap().existing);
    assert!(h.db.submit_batch("p", "empty", &[]).is_err());
}

#[test]
fn a_full_run_records_state_attempt_and_receipt() {
    let h = Home::new();
    let job = h.submit("a");
    for state in [JobState::Transferring, JobState::Preparing, JobState::Rendering, JobState::Returning] {
        h.set(&job.id, state);
    }
    h.db.plan_delivery(&job.id, 1, &delivery()).unwrap();
    // A crash here leaves a plan that explains an existing file.
    let h = h.reopen();
    let planned = h.db.deliveries_to("/out", "shot.mp4").unwrap();
    assert_eq!((planned[0].delivery.clone(), planned[0].published_at.clone()), (delivery(), None));

    let (done, events) = h.db.change_job(&job.id, 1, completed()).unwrap();
    assert_eq!((done.state, done.artifacts.clone()), (JobState::Completed, Some(artifacts())));
    assert!(done.started_at.is_some() && done.finished_at.is_some());
    assert_eq!(done.cursor, events[0].cursor);
    assert_eq!(
        events[0].body,
        EventBody::JobCompleted {
            batch_id: None,
            job_id: job.id.clone(),
            attempt: 1,
            artifacts: artifacts()
        }
    );
    assert!(h.db.delivery(&job.id, 1).unwrap().unwrap().published_at.is_some());
    assert!(h.db.plan_delivery(&job.id, 1, &delivery()).is_err());
    assert_eq!(h.db.attempts(&job.id).unwrap()[0].state, JobState::Completed);
}

#[test]
fn illegal_changes_write_nothing() {
    let h = Home::new();
    let job = h.submit("a");
    let before = (h.db.job(&job.id).unwrap(), h.db.latest_cursor().unwrap());
    for change in [
        completed(),
        Change::Retry,
        Change::State(JobState::Completed),
        Change::State(JobState::Failed),
        Change::State(JobState::Cancelled),
    ] {
        let e = h.db.change_job(&job.id, 1, change.clone()).unwrap_err();
        assert_eq!(e.code, ErrorCode::InvalidState, "{change:?}");
    }
    // Repeating the current state is quiet.
    assert!(h.db.change_job(&job.id, 1, Change::State(JobState::Queued)).unwrap().1.is_empty());
    assert_eq!((h.db.job(&job.id).unwrap(), h.db.latest_cursor().unwrap()), before);
    assert!(h.db.delivery(&job.id, 1).unwrap().is_none());
    let unknown = JobId::generate();
    let e = h.db.change_job(&unknown, 1, Change::Retry).unwrap_err();
    assert_eq!(e.code, ErrorCode::NotFound);
}

#[test]
fn late_results_of_an_old_attempt_are_rejected() {
    let h = Home::new();
    let job = h.submit("a");
    h.set(&job.id, JobState::Rendering);
    h.db.set_progress(&job.id, 1, &Progress { frames_done: Some(3), ..Default::default() }).unwrap();
    assert_eq!(h.db.job(&job.id).unwrap().progress.frames_done, Some(3));
    let (failed, _) = h.db.change_job(&job.id, 1, Change::Failed(failure())).unwrap();
    assert_eq!(failed.error, Some(failure()));
    // Terminal jobs need an explicit retry.
    assert!(h.db.change_job(&job.id, 1, Change::State(JobState::Queued)).is_err());

    let (retried, events) = h.db.change_job(&job.id, 1, Change::Retry).unwrap();
    assert_eq!((retried.state, retried.attempt), (JobState::Queued, 2));
    assert!(retried.error.is_none() && retried.started_at.is_none() && retried.finished_at.is_none());
    assert_eq!(retried.progress, Progress::default());
    assert!(matches!(events[0].body, EventBody::JobState { attempt: 2, state: JobState::Queued, .. }));

    let e = h.db.change_job(&job.id, 1, Change::State(JobState::Returning)).unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidState);
    h.db.set_progress(&job.id, 1, &Progress { frames_done: Some(9), ..Default::default() }).unwrap();
    assert_eq!(h.db.job(&job.id).unwrap().progress.frames_done, None);
    let attempts = h.db.attempts(&job.id).unwrap();
    assert_eq!(attempts.iter().map(|a| a.state).collect::<Vec<_>>(), [JobState::Failed, JobState::Queued]);
    assert_eq!(attempts[0].error, Some(failure()));
}

#[test]
fn a_waiting_shot_can_be_taken_back() {
    let h = Home::new();
    let job = h.submit("a");
    // Nothing was offered to a worker yet.
    assert!(h.db.change_job(&job.id, 1, Change::TakeBack).is_err());
    h.set(&job.id, JobState::Preparing);
    let (back, events) = h.db.change_job(&job.id, 1, Change::TakeBack).unwrap();
    assert_eq!((back.state, back.attempt, back.started_at), (JobState::Queued, 2, None));
    assert_eq!(events.len(), 1);
    assert!(matches!(events[0].body, EventBody::JobState { attempt: 2, state: JobState::Queued, .. }));
    let attempts = h.db.attempts(&job.id).unwrap();
    assert_eq!(attempts.iter().map(|a| a.state).collect::<Vec<_>>(), [JobState::Cancelled, JobState::Queued]);
    assert!(attempts[0].finished_at.is_some());

    // A render that began is never thrown away.
    h.set(&job.id, JobState::Rendering);
    assert_eq!(h.db.change_job(&job.id, 2, Change::TakeBack).unwrap_err().code, ErrorCode::InvalidState);
}

#[test]
fn last_member_finishes_the_batch() {
    let h = Home::new();
    let shots = [h.shot("a", "a"), h.shot("b", "b"), h.shot("c", "c")];
    let s = h.db.submit_batch("p", "batch", &shots).unwrap();
    let batch = s.batch_id.unwrap();
    let ids: Vec<JobId> = s.jobs.iter().map(|j| j.id.clone()).collect();
    assert_eq!(h.complete(&ids[0]).len(), 1);
    assert_eq!(h.db.change_job(&ids[1], 1, Change::Failed(failure())).unwrap().1.len(), 1);
    let (_, events) = h.db.change_job(&ids[2], 1, Change::Cancelled(failure())).unwrap();
    let EventBody::BatchFinished { batch_id, summary } = &events[1].body else { panic!("{events:?}") };
    assert_eq!((batch_id, summary.total), (&batch, 3));
    assert_eq!(
        (&summary.completed[..], &summary.failed[..], &summary.cancelled[..]),
        (&ids[..1], &ids[1..2], &ids[2..])
    );

    // Only the failed subset runs again, and the batch finishes again.
    let (jobs, events) = h.db.retry_failed(&batch).unwrap();
    assert_eq!(jobs.iter().map(|j| (&j.id, j.attempt)).collect::<Vec<_>>(), [(&ids[1], 2), (&ids[2], 2)]);
    assert_eq!(events.len(), 2);
    assert_eq!(h.complete(&ids[1]).len(), 1);
    let events = h.complete(&ids[2]);
    let EventBody::BatchFinished { summary, .. } = &events[1].body else { panic!("{events:?}") };
    assert_eq!(summary.completed, ids);
    assert_eq!(h.db.batch_summary(&batch).unwrap(), *summary);
    assert!(h.db.retry_failed(&batch).unwrap().0.is_empty());
    assert_eq!(h.db.retry_failed(&BatchId::generate()).unwrap_err().code, ErrorCode::NotFound);
}

#[test]
fn unfinished_jobs_pin_their_inputs() {
    let h = Home::new();
    let shot = h.shot("a", "a");
    let job = h.db.submit("p", &shot).unwrap().jobs.remove(0);
    h.input("unused", "x");
    let h = h.reopen();
    let info = h.objects.evict(0).unwrap();
    assert_eq!((info.objects, info.pinned_bytes), (2, info.bytes));
    assert!(shot.inputs.values().all(|i| h.has(i)));

    h.db.change_job(&job.id, 1, Change::Failed(failure())).unwrap();
    assert_eq!(h.objects.evict(0).unwrap().objects, 0);
    // Without its inputs the job cannot be retried until they are imported again.
    let e = h.db.change_job(&job.id, 1, Change::Retry).unwrap_err();
    assert_eq!(e.code, ErrorCode::InputMissing);
    assert_eq!(h.db.job(&job.id).unwrap().state, JobState::Failed);
    h.shot("a", "a");
    h.db.change_job(&job.id, 1, Change::Retry).unwrap();
}

#[test]
fn cancelling_depends_on_the_current_state() {
    let h = Home::new();
    let (waiting, running) = (h.submit("a").id, h.submit("b").id);
    h.set(&running, JobState::Transferring);
    let cancel = |id| h.db.cancel_job(id, failure()).unwrap();
    assert_eq!(cancel(&waiting).0.state, JobState::Cancelled);
    let (job, events) = cancel(&running);
    assert_eq!((job.state, events.len()), (JobState::Cancelling, 1), "its worker has to confirm it");
    for id in [&waiting, &running] {
        assert!(cancel(id).1.is_empty(), "repeating it changes nothing");
    }
    let done = h.submit("c").id;
    h.complete(&done);
    assert_eq!(h.db.cancel_job(&done, failure()).unwrap_err().code, ErrorCode::InvalidState);
}

#[test]
fn settling_the_queue_only_moves_waiting_jobs() {
    let h = Home::new();
    let ids: Vec<JobId> = ["a", "b", "c", "d"].iter().map(|n| h.submit(n).id).collect();
    h.set(&ids[0], JobState::Transferring);
    h.db.cancel_job(&ids[1], failure()).unwrap();
    let mut elsewhere = h.shot("e", "e");
    elsewhere.worker = WorkerTarget::Peer("peer_a".into());
    let elsewhere = h.db.submit("p", &elsewhere).unwrap().jobs.remove(0);
    let settle = |connected| -> Vec<_> {
        let jobs = h.db.settle_queue(&WorkerTarget::Local, connected).unwrap();
        jobs.into_iter().map(|j| (j.id, j.state)).collect()
    };
    let expected = |state| {
        vec![(ids[0].clone(), JobState::Transferring), (ids[2].clone(), state), (ids[3].clone(), state)]
    };
    assert_eq!(settle(true), expected(JobState::Queued));
    assert_eq!(settle(false), expected(JobState::WaitingForWorker));
    h.db.set_queue_paused(true).unwrap();
    assert_eq!(settle(true), expected(JobState::Paused));
    let states = [&ids[1], &elsewhere.id].map(|id| h.db.job(id).unwrap().state);
    assert_eq!(states, [JobState::Cancelled, JobState::Queued]);
}

#[test]
fn filters_and_limits_keep_queue_order() {
    let h = Home::new();
    let ids: Vec<JobId> = ["a", "b", "c"].iter().map(|n| h.submit(n).id).collect();
    h.set(&ids[1], JobState::Paused);
    let find = |f: JobFilter| h.db.jobs(&f).unwrap().into_iter().map(|j| j.id).collect::<Vec<_>>();
    assert_eq!(find(JobFilter::default()), ids);
    assert_eq!(find(JobFilter { limit: Some(2), ..Default::default() }), ids[1..]);
    assert_eq!(find(JobFilter { external_id: Some("c".into()), ..Default::default() }), ids[2..]);
    assert_eq!(
        find(JobFilter { states: vec![JobState::Queued, JobState::Failed], ..Default::default() }),
        [ids[0].clone(), ids[2].clone()]
    );
    assert!(find(JobFilter { project: Some("q".into()), ..Default::default() }).is_empty());
}

#[test]
fn connection_state_is_separate_from_job_state() {
    let h = Home::new();
    let p = peer("peer_one");
    h.db.save_peer(&p).unwrap();
    let mut shot = h.shot("a", "a");
    shot.worker = WorkerTarget::Peer(p.id.clone());
    let job = h.db.submit("p", &shot).unwrap().jobs.remove(0);
    assert!(!job.worker_connected && h.submit("local").worker_connected);
    h.db.set_peer_connected(&p.id, true).unwrap();
    assert!(h.db.job(&job.id).unwrap().worker_connected);
    let h = h.reopen();
    assert!(!h.db.job(&job.id).unwrap().worker_connected);
}

#[test]
fn a_failure_is_repeated_completely_or_not_at_all() {
    let h = Home::new();
    let job = h.submit("a").id;
    h.set(&job, JobState::Transferring);
    let repeat = |attempt| h.db.fail_and_retry(&job, attempt, failure(), ("note", &attempt));
    let (repeated, events) = repeat(1).unwrap();
    assert_eq!((repeated.state, repeated.attempt, repeated.error), (JobState::Queued, 2, None));
    assert!(matches!(
        events[..],
        [
            Event { body: EventBody::JobFailed { attempt: 1, .. }, .. },
            Event { body: EventBody::JobState { attempt: 2, .. }, .. }
        ]
    ));

    h.set(&job, JobState::Transferring);
    let before = h.db.latest_cursor().unwrap();
    assert_eq!(repeat(1).unwrap_err().code, ErrorCode::InvalidState, "a late failure");
    h.db.cancel_job(&job, failure()).unwrap();
    assert_eq!(repeat(2).unwrap_err().code, ErrorCode::InvalidState, "the user cancelled it");
    assert_eq!(h.db.job(&job).unwrap().state, JobState::Cancelling);
    assert_eq!(h.db.value::<u32>("note").unwrap(), Some(1));
    assert_eq!(h.db.latest_cursor().unwrap().0, before.0 + 1, "only the cancellation was recorded");
}

fn pool_job(h: &Home, external_id: &str) -> Job {
    let mut shot = h.shot(external_id, external_id);
    shot.worker = WorkerTarget::Pool;
    h.db.submit("p", &shot).unwrap().jobs.remove(0)
}

#[test]
fn one_worker_claims_a_pool_job() {
    let h = Home::new();
    let job = pool_job(&h, "a");
    assert_eq!((job.worker.clone(), job.pool), (WorkerTarget::Pool, true));
    let studio = WorkerTarget::Peer("peer_a".into());
    let attic = WorkerTarget::Peer("peer_b".into());
    for target in [&WorkerTarget::Local, &studio] {
        let waiting = h.db.waiting_for(target).unwrap();
        assert_eq!(waiting.iter().map(|j| &j.id).collect::<Vec<_>>(), [&job.id]);
    }

    let (claimed, event) = h.db.claim_job(&job.id, 1, &studio).unwrap().unwrap();
    assert_eq!(
        (claimed.worker.clone(), claimed.attempt, claimed.state),
        (studio.clone(), 1, JobState::Queued)
    );
    assert!(matches!(event.body, EventBody::JobAssigned { attempt: 1, worker: ref w, .. } if *w == studio));
    // Too late, and an old attempt cannot be claimed either.
    assert_eq!(h.db.claim_job(&job.id, 1, &attic).unwrap(), None);
    assert_eq!(h.db.claim_job(&job.id, 0, &attic).unwrap(), None);
    assert!(h.db.waiting_for(&attic).unwrap().is_empty());
    assert_eq!(h.db.job(&claimed.id).unwrap().worker, studio);
}

#[test]
fn a_released_pool_job_is_a_new_attempt_for_any_worker() {
    let h = Home::new();
    let job = pool_job(&h, "a");
    // Only a job that a worker took can go back.
    assert_eq!(h.db.change_job(&job.id, 1, Change::Release).unwrap_err().code, ErrorCode::InvalidState);
    let studio = WorkerTarget::Peer("peer_a".into());
    h.db.claim_job(&job.id, 1, &studio).unwrap().unwrap();
    h.set(&job.id, JobState::Transferring);

    let (back, events) = h.db.change_job(&job.id, 1, Change::Release).unwrap();
    assert_eq!((back.worker, back.attempt, back.state), (WorkerTarget::Pool, 2, JobState::Queued));
    assert!(matches!(events[0].body, EventBody::JobState { attempt: 2, state: JobState::Queued, .. }));
    let attempts = h.db.attempts(&job.id).unwrap();
    assert_eq!(attempts.iter().map(|a| a.state).collect::<Vec<_>>(), [JobState::Cancelled, JobState::Queued]);

    // Resting in the queue counts as well, but a render that began stays.
    h.db.claim_job(&job.id, 2, &studio).unwrap().unwrap();
    assert_eq!(h.db.change_job(&job.id, 2, Change::Release).unwrap().0.attempt, 3);
    h.db.claim_job(&job.id, 3, &studio).unwrap().unwrap();
    h.set(&job.id, JobState::Rendering);
    assert_eq!(h.db.change_job(&job.id, 3, Change::Release).unwrap_err().code, ErrorCode::InvalidState);
    // A pinned job never goes to the pool.
    let pinned = h.submit("b");
    assert_eq!(h.db.change_job(&pinned.id, 1, Change::Release).unwrap_err().code, ErrorCode::InvalidState);
}

#[test]
fn every_new_attempt_of_a_pool_job_goes_back_to_the_pool() {
    let h = Home::new();
    let job = pool_job(&h, "a");
    let pinned = h.submit("b");
    for (id, worker) in [(&job.id, WorkerTarget::Peer("peer_a".into())), (&pinned.id, WorkerTarget::Local)] {
        if worker != WorkerTarget::Local {
            h.db.claim_job(id, 1, &worker).unwrap().unwrap();
        }
        h.set(id, JobState::Preparing);
        let back = h.db.change_job(id, 1, Change::TakeBack).unwrap().0;
        h.set(id, JobState::Transferring);
        h.db.change_job(id, 2, Change::Failed(failure())).unwrap();
        let retried = h.db.change_job(id, 2, Change::Retry).unwrap().0;
        let expected = if back.pool { WorkerTarget::Pool } else { WorkerTarget::Local };
        assert_eq!((back.worker, retried.worker), (expected.clone(), expected));
    }
}

#[test]
fn unclaimed_pool_jobs_wait_for_any_worker() {
    let h = Home::new();
    let job = pool_job(&h, "a");
    let states =
        |connected| h.db.settle_pool(connected).unwrap().into_iter().map(|j| j.state).collect::<Vec<_>>();
    assert_eq!(states(false), [JobState::WaitingForWorker]);
    assert_eq!(states(true), [JobState::Queued]);
    h.db.claim_job(&job.id, 1, &WorkerTarget::Local).unwrap().unwrap();
    assert!(states(false).is_empty());
}
