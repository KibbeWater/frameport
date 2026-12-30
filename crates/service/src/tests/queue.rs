use super::*;

#[tokio::test]
async fn a_submitted_shot_is_rendered_and_delivered() {
    let desk = Device::new().await;
    let submitted = desk.try_submit(desk.request(shot("intro"))).await.unwrap();
    assert!(!submitted.existing);
    let id = &submitted.jobs[0].id;
    let job = desk.completes(id).await;

    let path = |name| Path::new("renders").join(name).to_str().unwrap().to_owned();
    let artifacts = Artifacts {
        video: path("intro.mp4"),
        report: path("intro.json"),
        log: Some(path("intro.log")),
        files: Vec::new(),
    };
    assert_eq!(job.artifacts, Some(artifacts));
    assert_eq!(desk.delivered(), three("intro"));
    use JobState::*;
    let expected = [Transferring, Preparing, Rendering, Validating, Returning, Completed];
    let states = desk.states(id);
    let order: Vec<_> = expected.iter().filter(|s| states.contains(s)).collect();
    assert_eq!(states.iter().filter(|s| expected.contains(s)).collect::<Vec<_>>(), order);
    assert!(states.ends_with(&[Returning, Completed]), "{states:?}");

    let report = report(&desk.renders(), "intro");
    assert_eq!(report.job_id, *id);
    assert_eq!(report.manifest, shot("intro"));
    assert!(report.media.passed);
    let video = std::fs::read(desk.renders().join("intro.mp4")).unwrap();
    assert_eq!(report.media.info.digest, frameport_core::Digest::of(&video));
    assert!(report.timing.total_ms.is_some());
    desk.settles().await;
}

#[tokio::test]
async fn submitting_again_returns_the_same_job() {
    let desk = Device::new().await;
    let first = desk.submit(shot("intro")).await;
    desk.completes(&first.id).await;

    // The same content under another path is still the same shot.
    std::fs::copy(desk.files().join("replay.zip"), desk.files().join("moved.zip")).unwrap();
    let mut moved = shot("intro");
    moved.inputs.replay = "moved.zip".into();
    for manifest in [shot("intro"), moved] {
        let again = desk.try_submit(desk.request(manifest)).await.unwrap();
        assert!(again.existing);
        assert_eq!(again.jobs[0].id, first.id);
        assert_eq!(again.jobs[0].state, JobState::Completed);
    }

    let mut other = shot("intro");
    other.settings.end_tick = 30;
    assert_eq!(code(desk.try_submit(desk.request(other)).await), ErrorCode::ExternalIdConflict);
    std::fs::write(desk.files().join("camera.json"), b"{\"fov\":70}").unwrap();
    assert_eq!(code(desk.try_submit(desk.request(shot("intro"))).await), ErrorCode::ExternalIdConflict);

    let mut elsewhere = desk.request(shot("intro"));
    elsewhere.project = Some("another".into());
    elsewhere.output_dir = Some(desk.dir.path().join("more").to_str().unwrap().into());
    assert!(!desk.try_submit(elsewhere).await.unwrap().existing);
    std::fs::write(desk.files().join("camera.json"), b"{}").unwrap();
    let mut moved = desk.request(shot("intro"));
    moved.output_dir = Some(desk.dir.path().join("third").to_str().unwrap().into());
    let again = desk.try_submit(moved).await.unwrap();
    assert!(again.existing && again.warnings.len() == 1, "{:?}", again.warnings);
}

#[tokio::test]
async fn concurrent_identical_submissions_make_one_job() {
    let desk = Device::new().await;
    let calls = (0..8).map(|_| desk.try_submit(desk.request(shot("intro"))));
    let results = futures::future::join_all(calls).await;
    let ids: std::collections::HashSet<_> =
        results.iter().map(|r| r.as_ref().unwrap().jobs[0].id.clone()).collect();
    assert_eq!(ids.len(), 1);
    assert_eq!(results.iter().filter(|r| !r.as_ref().unwrap().existing).count(), 1);
}

#[tokio::test]
async fn unsafe_and_missing_inputs_are_refused() {
    let desk = Device::new().await;
    std::fs::write(desk.dir.path().join("outside.zip"), b"private").unwrap();
    let with = |replay: &str| {
        let mut manifest = shot("intro");
        manifest.inputs.replay = replay.into();
        desk.request(manifest)
    };
    assert_eq!(code(desk.try_submit(with("nowhere.zip")).await), ErrorCode::InputMissing);
    assert!(desk.try_submit(with("../outside.zip")).await.is_err());
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("../outside.zip", desk.files().join("link.zip")).unwrap();
        assert_eq!(code(desk.try_submit(with("link.zip")).await), ErrorCode::UnsafePath);
    }
    // Naming the file in full says that it is intended.
    let absolute = desk.dir.path().join("outside.zip");
    let job = desk.try_submit(with(absolute.to_str().unwrap())).await.unwrap().jobs.remove(0);
    desk.completes(&job.id).await;
    let none: Vec<Job> = desk.call(Request::JobsList(JobFilter::default())).await;
    assert_eq!(none.len(), 1, "a refused shot leaves no job");
}

#[tokio::test]
async fn files_in_the_way_are_found_before_rendering() {
    let desk = Device::new().await;
    std::fs::create_dir(desk.renders()).unwrap();
    std::fs::write(desk.renders().join("intro.log"), b"mine").unwrap();
    assert_eq!(code(desk.try_submit(desk.request(shot("intro"))).await), ErrorCode::DestinationExists);

    let running = desk.submit(endless("other")).await;
    let mut same_file = shot("third");
    same_file.output.filename = "OTHER.mp4".into();
    assert_eq!(code(desk.try_submit(desk.request(same_file)).await), ErrorCode::DestinationExists);
    let _: Job = desk.call(Request::JobsCancel { job_id: running.id }).await;
}

#[tokio::test]
async fn a_batch_keeps_its_good_shots_and_retries_the_failed_ones() {
    let desk = Device::new().await;
    let shots = vec![
        shot("a"),
        // Not retryable, so only the user can start it again.
        simulated(
            "b",
            json!({"fail_at_stage": "render", "code": "OUTPUT_INVALID", "fail_first_attempts": 1}),
        ),
        shot("c"),
    ];
    let batch = desk.submit_batch("pack", shots.clone()).await;
    let batch_id = batch.batch_id.clone().unwrap();
    let events = desk.events(watch_batch(&batch_id)).await;
    let Some(EventBody::BatchFinished { summary, .. }) = events.last().map(|e| e.body.clone()) else {
        panic!("the batch summary comes last")
    };
    let ids: Vec<_> = batch.jobs.iter().map(|j| j.id.clone()).collect();
    assert_eq!(summary.completed, [ids[0].clone(), ids[2].clone()]);
    assert_eq!(summary.failed, [ids[1].clone()]);
    // Sent in batch order, one after the other. Rendering is only recorded when
    // the scheduler looks while it lasts, so a short render can skip it.
    let sent: Vec<_> = events
        .iter()
        .filter(|e| matches!(e.body, EventBody::JobState { state: JobState::Transferring, .. }))
        .map(|e| e.body.job_id().unwrap().clone())
        .collect();
    assert_eq!(sent, ids);
    let good = std::fs::metadata(desk.renders().join("a.mp4")).unwrap().modified().unwrap();

    let retried: Vec<Job> = desk.call(Request::BatchesRetryFailed { batch_id: batch_id.clone() }).await;
    assert_eq!(retried.iter().map(|j| &j.id).collect::<Vec<_>>(), [&ids[1]]);
    assert_eq!(desk.completes(&ids[1]).await.attempt, 2);
    assert_eq!(desk.job(&ids[0]).await.attempt, 1);
    assert_eq!(std::fs::metadata(desk.renders().join("a.mp4")).unwrap().modified().unwrap(), good);
    assert!(desk.submit_batch("pack", shots).await.existing);
}

#[tokio::test]
async fn retryable_failures_are_repeated_within_the_limit() {
    let desk = Device::new().await;
    let recovers = desk.submit(simulated("a", json!({"crash": true, "fail_first_attempts": 2}))).await;
    let request = WatchRequest { job_id: Some(recovers.id.clone()), ..watch_all() };
    let events = desk.events(request).await;
    assert!(
        !events.iter().any(|e| matches!(e.body, EventBody::JobFailed { .. })),
        "no final failure is shown"
    );
    assert_eq!(desk.job(&recovers.id).await.attempt, 3);

    let gives_up = desk.submit(simulated("b", json!({"crash": true}))).await;
    assert_eq!(desk.fails(&gives_up.id).await.code, ErrorCode::RendererCrashed);
    assert_eq!(desk.job(&gives_up.id).await.attempt, 3, "two retries by default");
    let logs: Vec<frameport_core::api::AttemptLog> =
        desk.call(Request::JobsLogs { job_id: gives_up.id.clone(), attempt: None }).await;
    assert_eq!(logs.iter().map(|l| l.attempt).collect::<Vec<_>>(), [1, 2, 3]);

    // The user's own retry starts counting again.
    let _: Job = desk.call(Request::JobsRetry { job_id: gives_up.id.clone() }).await;
    desk.fails(&gives_up.id).await;
    assert_eq!(desk.job(&gives_up.id).await.attempt, 6);
}

#[tokio::test]
async fn a_shot_that_cannot_be_repeated_fails_for_everyone() {
    let desk = Device::new().await;
    desk.break_writes("INSERT ON attempts", "NEW.attempt = 2");
    let batch = desk.submit_batch("pack", vec![simulated("a", json!({"crash": true}))]).await;
    let job = &batch.jobs[0].id;
    let events = desk.events(watch_batch(batch.batch_id.as_ref().unwrap())).await;
    let ends: Vec<_> = events.iter().filter(|e| e.body.is_terminal()).map(|e| &e.body).collect();
    assert!(
        matches!(ends[..], [EventBody::JobFailed { attempt: 1, .. }, EventBody::BatchFinished { .. }]),
        "{ends:?}"
    );
    assert_eq!(desk.fails(job).await.code, ErrorCode::RendererCrashed);
    desk.repair_writes();
    let _: Job = desk.call(Request::JobsRetry { job_id: job.clone() }).await;
    desk.fails(job).await;
    assert_eq!(desk.job(job).await.attempt, 4, "two automatic retries after the user's own");
}

#[tokio::test]
async fn pausing_lets_the_current_shot_finish() {
    let desk = Device::new().await;
    let batch =
        desk.submit_batch("pack", vec![simulated("a", json!({"delay_ms_per_frame": 10})), shot("b")]).await;
    desk.reaches(&batch.jobs[0].id, JobState::Rendering).await;
    let status: frameport_core::api::Status = desk.call(Request::QueuePause).await;
    assert!(status.queue_paused);
    desk.completes(&batch.jobs[0].id).await;
    desk.reaches(&batch.jobs[1].id, JobState::Paused).await;

    // Also across a restart.
    let desk = desk.restart(StopMode::Drain).await;
    assert_eq!(desk.job(&batch.jobs[1].id).await.state, JobState::Paused);
    let _: frameport_core::api::Status = desk.call(Request::QueueResume).await;
    desk.completes(&batch.jobs[1].id).await;
}

#[tokio::test]
async fn cancelling_waiting_and_running_shots() {
    let desk = Device::new().await;
    let batch = desk.submit_batch("pack", vec![endless("a"), shot("b"), shot("c")]).await;
    let [a, b, c] = [0, 1, 2].map(|n| batch.jobs[n].id.clone());
    desk.reaches(&a, JobState::Rendering).await;
    let waiting: Job = desk.call(Request::JobsCancel { job_id: b.clone() }).await;
    // The worker may have it already, to load it early.
    assert!(matches!(waiting.state, JobState::Cancelled | JobState::Cancelling), "{:?}", waiting.state);
    assert_eq!(desk.outcome(&b).await.state, JobState::Cancelled);
    assert_eq!(desk.renders_started(&b), 0);
    let running: Job = desk.call(Request::JobsCancel { job_id: a.clone() }).await;
    assert_eq!(running.state, JobState::Cancelling);
    assert_eq!(desk.outcome(&a).await.state, JobState::Cancelled);
    desk.completes(&c).await;
    assert_eq!(desk.delivered(), three("c"));
    let again: Result<Job> = desk.try_call(Request::JobsCancel { job_id: c }).await;
    assert_eq!(code(again), ErrorCode::InvalidState);
    desk.settles().await;
}

#[tokio::test]
async fn a_shot_cancelled_while_its_worker_is_asked_is_not_offered() {
    let desk = Device::new().await;
    desk.stop_at(Step::Chosen);
    let job = desk.submit(shot("a")).await;
    desk.stops_at(Step::Chosen).await;
    let cancelled: Job = desk.call(Request::JobsCancel { job_id: job.id.clone() }).await;
    assert_eq!(cancelled.state, JobState::Cancelled);
    desk.go_on();
    // The lane works in order, so it is done with the first shot after this.
    let next = desk.submit(shot("b")).await;
    desk.completes(&next.id).await;
    assert_eq!(desk.on_worker(&job.id, 1), None);
    assert_eq!(desk.job(&job.id).await.state, JobState::Cancelled);
    assert_eq!(desk.delivered(), three("b"));
}

#[tokio::test]
async fn a_shot_that_is_cancelled_and_retried_renders_once() {
    let desk = Device::new().await;
    desk.stop_at(Step::Chosen);
    let job = desk.submit(shot("a")).await;
    desk.stops_at(Step::Chosen).await;
    let _: Job = desk.call(Request::JobsCancel { job_id: job.id.clone() }).await;
    let _: Job = desk.call(Request::JobsRetry { job_id: job.id.clone() }).await;
    desk.go_on();
    assert_eq!(desk.completes(&job.id).await.attempt, 2);
    assert_eq!((desk.on_worker(&job.id, 1), desk.renders_started(&job.id)), (None, 1));
}

#[tokio::test]
async fn a_shot_paused_while_its_worker_is_asked_waits() {
    let desk = Device::new().await;
    desk.stop_at(Step::Chosen);
    let job = desk.submit(shot("a")).await;
    desk.stops_at(Step::Chosen).await;
    let _: frameport_core::api::Status = desk.call(Request::QueuePause).await;
    desk.reaches(&job.id, JobState::Paused).await;
    desk.go_on();
    // Returns when the lane has finished what it was doing.
    let desk = desk.restart(StopMode::Drain).await;
    assert_eq!(desk.job(&job.id).await.state, JobState::Paused);
    assert_eq!(desk.on_worker(&job.id, 1), None);
    let _: frameport_core::api::Status = desk.call(Request::QueueResume).await;
    assert_eq!(desk.completes(&job.id).await.attempt, 1);
}

#[tokio::test]
async fn a_running_render_survives_a_restart_as_a_new_attempt() {
    let desk = Device::new().await;
    // The first attempt never ends, so only the restart can end it.
    let job = desk.submit(endless("a")).await;
    desk.reaches(&job.id, JobState::Rendering).await;
    let desk = desk.crash().await;
    // The local worker reports what the crash did to its attempt.
    let job = soon(async {
        loop {
            let now = desk.job(&job.id).await;
            if now.attempt == 2 && now.state == JobState::Rendering {
                return now;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    let _: Job = desk.call(Request::JobsCancel { job_id: job.id.clone() }).await;
    assert_eq!(desk.outcome(&job.id).await.state, JobState::Cancelled);
}

#[tokio::test]
async fn a_renderer_can_be_turned_on_while_running() {
    let mut without = settings("Desk");
    without.simulated_renderer = false;
    let desk = Device::with(without).await;
    let refused = desk.try_submit(desk.request(shot("a"))).await;
    assert_eq!(code(refused), ErrorCode::RendererUnavailable);
    let _: Settings = desk.call(Request::SettingsSet(Box::new(settings("Desk")))).await;
    let job = desk.submit(shot("a")).await;
    desk.completes(&job.id).await;
}

#[tokio::test]
async fn an_unknown_outcome_is_never_repeated_automatically() {
    let desk = Device::new().await;
    let _: frameport_core::api::Status = desk.call(Request::QueuePause).await;
    let job = desk.submit(shot("a")).await;
    // As if the worker lost its records while it rendered.
    for state in [JobState::Queued, JobState::Transferring, JobState::Preparing, JobState::Rendering] {
        desk.store().db.change_job(&job.id, 1, frameport_store::Change::State(state)).unwrap();
    }
    let desk = desk.crash().await;
    assert_eq!(desk.fails(&job.id).await.code, ErrorCode::OutcomeUnknown);
    assert_eq!(desk.job(&job.id).await.attempt, 1);
    let _: Job = desk.call(Request::JobsRetry { job_id: job.id.clone() }).await;
    let _: frameport_core::api::Status = desk.call(Request::QueueResume).await;
    assert_eq!(desk.completes(&job.id).await.attempt, 2);
}

#[tokio::test]
async fn a_failed_database_write_does_not_end_a_render() {
    let desk = Device::new().await;
    desk.break_writes("UPDATE ON jobs", "NEW.state = 'rendering'");
    let job = desk.submit(simulated("a", json!({"delay_ms_per_frame": 20}))).await;
    assert_eq!(desk.completes(&job.id).await.attempt, 1);
}
