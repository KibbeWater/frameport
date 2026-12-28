use crate::{lifecycle::shutdowns, *};

#[tokio::test(flavor = "multi_thread")]
async fn a_result_is_returned_and_kept_until_acknowledged() {
    let w = World::new().await;
    for caller in [Caller::Local, w.peer("a")] {
        let id = if caller == Caller::Local { "job_local" } else { "job_peer" };
        let offer = w.job(&caller, id, json!({})).await;
        let mut updates = w.worker.updates(&caller, 0).await.unwrap();
        let accepted = w.worker.offer(&caller, &offer).await.unwrap();
        assert_eq!(accepted.state, JobState::Preparing);

        let mut stages = Vec::new();
        let mut frames = 0;
        let done = loop {
            let status = timeout(PATIENCE, updates.next()).await.unwrap().unwrap().unwrap();
            if stages.last().is_none_or(|(seq, _)| *seq != status.seq) {
                stages.push((status.seq, status.state));
            }
            frames = frames.max(status.progress.frames_done.unwrap_or(0));
            if status.state == JobState::Returning {
                break status;
            }
        };
        assert!(stages.is_sorted_by(|a, b| a.0 < b.0), "{stages:?}");
        assert_eq!(stages.last().unwrap().1, JobState::Returning);
        assert_eq!(frames, 20);

        let result = done.result.unwrap();
        assert!(result.media.passed && result.media.info.decoded && result.media.info.audio);
        assert_eq!(result.encoder, "simulated-h264");
        assert!(result.timing.export_ms.is_some() && result.timing.total_ms.is_some());
        let video = w.read(&caller, id, ArtifactKind::Video, 0).await.unwrap();
        assert_eq!(Digest::of(&video), result.media.info.digest);
        assert_eq!(w.read(&caller, id, ArtifactKind::Video, 100).await.unwrap(), video[100..]);
        let past_end = w.read(&caller, id, ArtifactKind::Video, video.len() as u64 + 1).await;
        assert_eq!(code(past_end), ErrorCode::InvalidInput);

        let log = w.log(&caller, id).await;
        assert_eq!(log.len() as u64, result.log_bytes);
        assert!(log.contains("Opened <path> as <private>"), "{log}");
        assert!(!log.contains(&*w.dir.path().to_string_lossy()));

        // Only the video and its note are left, and the shared objects are untouched.
        assert!(!w.job_dirs()[0].join("inputs").exists());
        w.store.objects.verify(&Digest::of(REPLAY)).unwrap();

        for _ in 0..2 {
            w.worker.acknowledge(&caller, &id.into(), 1).await.unwrap();
        }
        let status = w.worker.job_status(&caller, &id.into(), 1).await.unwrap().unwrap();
        assert_eq!(status.state, JobState::Completed);
        assert!(w.job_dirs().is_empty());
        assert_eq!(code(w.read(&caller, id, ArtifactKind::Video, 0).await), ErrorCode::InvalidState);
        assert_eq!(w.log(&caller, id).await, log);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn repeating_an_offer_never_starts_it_again() {
    let w = World::new().await;
    let a = w.peer("a");
    let offer = w.job(&a, "job_a", json!({})).await;
    let all = futures::future::join_all((0..8).map(|_| w.worker.offer(&a, &offer))).await;
    assert!(all.into_iter().all(|s| s.unwrap().attempt == 1));
    w.wait(&a, "job_a", |s| s == JobState::Returning).await;
    assert_eq!(w.worker.offer(&a, &offer).await.unwrap().state, JobState::Returning);
    assert_eq!(*w.renderer.started.lock().unwrap(), ["job_a"]);

    let mut other = offer.clone();
    other.manifest.settings.end_tick = 10;
    assert_eq!(code(w.worker.offer(&a, &other).await), ErrorCode::InvalidState);
    // A lost reply is answered even while new work is refused.
    w.worker.set_unavailable(Some("Paused.".into())).await.unwrap();
    w.worker.offer(&a, &offer).await.unwrap();
    other.job_id = "job_b".into();
    let e = w.worker.offer(&a, &other).await.unwrap_err();
    assert_eq!((e.code, e.message.as_str()), (ErrorCode::WorkerUnavailable, "Paused."));
    let info = w.worker.info(&a).await.unwrap();
    assert_eq!((info.accepting_jobs, info.unavailable_reason.as_deref()), (false, Some("Paused.")));
    w.worker.set_unavailable(None).await.unwrap();
    w.worker.offer(&a, &other).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn callers_share_one_queue_in_order() {
    let w = World::new().await;
    let (a, b) = (w.peer("a"), w.peer("b"));
    let mut order = Vec::new();
    for (i, caller) in [&a, &b, &Caller::Local, &a].into_iter().enumerate() {
        let id = format!("job_{i}");
        let offer = w.job(caller, &id, json!({"delay_ms_per_frame": 1})).await;
        w.worker.offer(caller, &offer).await.unwrap();
        order.push(id);
    }
    w.wait(&a, "job_3", |s| s == JobState::Returning).await;
    assert_eq!(*w.renderer.started.lock().unwrap(), order);
}

#[tokio::test(flavor = "multi_thread")]
async fn cancel_works_in_every_stage() {
    let w = World::new().await;
    let a = w.peer("a");
    let cancelled = |status: &WorkerJobStatus| {
        assert_eq!((status.state, error(status).code), (JobState::Cancelled, ErrorCode::Cancelled));
    };

    // Rendering, with another job waiting behind it.
    let first = w.job(&a, "job_render", slow()).await;
    let second = w.job(&a, "job_queue", json!({})).await;
    w.worker.offer(&a, &first).await.unwrap();
    w.wait(&a, "job_render", |s| s == JobState::Rendering).await;
    w.worker.offer(&a, &second).await.unwrap();
    cancelled(&w.worker.cancel(&a, &"job_queue".into(), 1).await.unwrap());
    let status = w.worker.cancel(&a, &"job_render".into(), 1).await.unwrap();
    assert!(matches!(status.state, JobState::Cancelling | JobState::Cancelled));
    cancelled(&w.wait(&a, "job_render", JobState::is_terminal).await);

    // Preparing.
    w.renderer.stuck.store(true, SeqCst);
    let offer = w.job(&a, "job_prepare", json!({})).await;
    w.worker.offer(&a, &offer).await.unwrap();
    while w.renderer.started.lock().unwrap().last().unwrap() != "job_prepare" {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    w.worker.cancel(&a, &"job_prepare".into(), 1).await.unwrap();
    cancelled(&w.wait(&a, "job_prepare", JobState::is_terminal).await);
    w.renderer.stuck.store(false, SeqCst);

    // Validating. The finished video must not turn into a result.
    w.verifier.open.send_replace(false);
    let offer = w.job(&a, "job_validate", json!({})).await;
    w.worker.offer(&a, &offer).await.unwrap();
    w.wait(&a, "job_validate", |s| s == JobState::Validating).await;
    w.worker.cancel(&a, &"job_validate".into(), 1).await.unwrap();
    w.verifier.open.send_replace(true);
    cancelled(&w.wait(&a, "job_validate", JobState::is_terminal).await);

    // Returning.
    w.run(&a, "job_return", json!({})).await;
    cancelled(&w.worker.cancel(&a, &"job_return".into(), 1).await.unwrap());
    assert_eq!(code(w.read(&a, "job_return", ArtifactKind::Video, 0).await), ErrorCode::Cancelled);

    // Again, and after acknowledgement.
    w.worker.acknowledge(&a, &"job_return".into(), 1).await.unwrap();
    cancelled(&w.worker.cancel(&a, &"job_return".into(), 1).await.unwrap());
    assert_eq!(w.renderer.started.lock().unwrap().len(), 4, "the waiting job never started");
    assert!(w.log(&a, "job_render").await.contains("cancelled"));
    w.worker.drain("Checking.").await.unwrap();
    assert!(w.job_dirs().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_renderer_that_ignores_cancellation_is_abandoned() {
    let w = World::new().await;
    w.renderer.deaf.store(true, SeqCst);
    let offer = w.job(&Caller::Local, "job_a", json!({})).await;
    w.worker.offer(&Caller::Local, &offer).await.unwrap();
    w.wait(&Caller::Local, "job_a", |s| s == JobState::Rendering).await;
    w.worker.cancel(&Caller::Local, &"job_a".into(), 1).await.unwrap();
    w.wait(&Caller::Local, "job_a", |s| s == JobState::Cancelled).await;
    w.renderer.deaf.store(false, SeqCst);
    assert_eq!(w.run(&Caller::Local, "job_b", json!({})).await.state, JobState::Returning);
}

#[tokio::test(flavor = "multi_thread")]
async fn bad_output_is_quarantined() {
    let w = World::new().await;
    let a = w.peer("a");
    for (id, simulation) in
        [("job_corrupt", json!({"corrupt_output": true})), ("job_size", json!({"wrong_dimensions": true}))]
    {
        let status = w.run(&a, id, simulation).await;
        assert_eq!((status.state, error(&status).code), (JobState::Failed, ErrorCode::OutputInvalid));
        assert!(!error(&status).retryable && status.result.is_none());
        assert_eq!(code(w.read(&a, id, ArtifactKind::Video, 0).await), ErrorCode::InvalidState);
    }
    w.worker.drain("Checking.").await.unwrap();
    assert_eq!(std::fs::read_dir(w.dir.path().join("jobs/quarantine")).unwrap().count(), 2);
    assert!(w.job_dirs().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn failures_keep_their_reason_and_the_queue_moving() {
    let w = World::new().await;
    let local = Caller::Local;
    let status = w.run(&local, "job_crash", json!({"crash": true})).await;
    assert_eq!(error(&status).code, ErrorCode::RendererCrashed);
    assert!(error(&status).retryable);
    assert!(w.log(&local, "job_crash").await.contains("crashed"));
    let problems = || async { w.worker.info(&local).await.unwrap().renderers[0].problems.len() };
    assert_eq!(problems().await, 1);

    w.renderer.panics.store(true, SeqCst);
    let status = w.run(&local, "job_panic", json!({})).await;
    assert_eq!(error(&status).code, ErrorCode::RendererCrashed);
    w.renderer.panics.store(false, SeqCst);

    let mut offer = w.job(&local, "job_crash", json!({"crash": true, "fail_first_attempts": 1})).await;
    offer.attempt = 2;
    w.worker.offer(&local, &offer).await.unwrap();
    let mut updates = w.worker.updates(&local, status.seq).await.unwrap();
    while updates.next().await.unwrap().unwrap().state != JobState::Returning {}
    assert_eq!(problems().await, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn progress_is_live_but_not_journaled() {
    let w = World::new().await;
    let local = Caller::Local;
    let offer = w.job(&local, "job_a", json!({"delay_ms_per_frame": 20})).await;
    w.worker.offer(&local, &offer).await.unwrap();
    let mut updates = w.worker.updates(&local, 0).await.unwrap();
    let mut seen = Vec::new();
    loop {
        let status = updates.next().await.unwrap().unwrap();
        match status.state {
            JobState::Rendering => seen.push((status.seq, status.progress.frames_done)),
            JobState::Validating | JobState::Returning => break,
            _ => {}
        }
    }
    assert!(seen.len() > 3, "{seen:?}");
    assert!(seen.iter().all(|(seq, _)| *seq == seen[0].0));
    assert!(seen.is_sorted_by_key(|(_, frames)| *frames));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_next_shot_renders_while_a_video_is_checked() {
    let w = World::new().await;
    let local = Caller::Local;
    w.verifier.open.send_replace(false);
    for id in ["job_a", "job_b"] {
        let offer = w.job(&local, id, json!({})).await;
        w.worker.offer(&local, &offer).await.unwrap();
    }
    for id in ["job_a", "job_b"] {
        w.wait(&local, id, |s| s == JobState::Validating).await;
    }
    assert_eq!(*w.worker.outstanding().borrow(), 2);
    w.verifier.open.send_replace(true);
    for id in ["job_a", "job_b"] {
        w.wait(&local, id, |s| s == JobState::Returning).await;
    }
    assert!(w.renderer.spares.lock().unwrap().iter().all(Option::is_none), "they never rendered together");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_renderer_with_room_gets_the_next_shot_early() {
    let w = World::new().await;
    let a = w.peer("a");
    for (id, simulation) in [("job_a", slow()), ("job_b", slow()), ("job_c", json!({}))] {
        let offer = w.job(&a, id, simulation).await;
        w.worker.offer(&a, &offer).await.unwrap();
    }
    w.wait(&a, "job_a", |s| s == JobState::Rendering).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(*w.renderer.started.lock().unwrap(), ["job_a"]);

    w.renderer.room.send_replace(true);
    w.started(2).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(*w.renderer.started.lock().unwrap(), ["job_a", "job_b"], "never more than one ahead");
    assert_eq!(w.state(&a, "job_b").await, JobState::Preparing);
    let spares = w.renderer.spares.lock().unwrap().clone();
    assert_eq!(spares[0], None);
    let spare = spares[1].clone().expect("the second game needs its own directory");
    assert!(spare.is_dir() && spare.starts_with(w.dir.path().join("instances-spare")), "{spare:?}");

    // Each cancellation reaches its own attempt.
    w.worker.cancel(&a, &"job_b".into(), 1).await.unwrap();
    w.wait(&a, "job_b", |s| s == JobState::Cancelled).await;
    assert_eq!(w.state(&a, "job_a").await, JobState::Rendering);
    w.started(3).await;
    w.renderer.room.send_replace(false);
    w.worker.cancel(&a, &"job_a".into(), 1).await.unwrap();
    w.wait(&a, "job_a", |s| s == JobState::Cancelled).await;
    w.wait(&a, "job_c", |s| s == JobState::Returning).await;
    assert_eq!(shutdowns(&w), 0);
    w.worker.drain("Checking.").await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn another_revision_waits_for_the_running_shot() {
    let w = World::new().await;
    let local = Caller::Local;
    let first = w.job(&local, "job_a", slow()).await;
    let mut other = spec();
    other.game.render_distance = Some(12);
    let other = revision(other);
    w.worker.activate(&local, &other).await.unwrap();
    w.renderer.room.send_replace(true);
    w.worker.offer(&local, &first).await.unwrap();
    w.worker.offer(&local, &offer("job_b", &other, json!({}))).await.unwrap();
    w.wait(&local, "job_a", |s| s == JobState::Rendering).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!((w.renderer.started.lock().unwrap().len(), shutdowns(&w)), (1, 0));
    w.worker.cancel(&local, &"job_a".into(), 1).await.unwrap();
    w.wait(&local, "job_b", |s| s == JobState::Returning).await;
    assert_eq!(shutdowns(&w), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn progress_of_two_attempts_stays_apart() {
    let w = World::new().await;
    let local = Caller::Local;
    w.renderer.room.send_replace(true);
    for id in ["job_a", "job_b"] {
        let offer = w.job(&local, id, json!({"delay_ms_per_frame": 10})).await;
        w.worker.offer(&local, &offer).await.unwrap();
    }
    let mut updates = w.worker.updates(&local, 0).await.unwrap();
    let mut done = 0;
    while done < 2 {
        let status = timeout(PATIENCE, updates.next()).await.unwrap().unwrap().unwrap();
        let frames = status.progress.frames_done;
        match status.state {
            JobState::Preparing => assert_eq!(frames, None, "{}", status.job_id),
            JobState::Returning => done += 1,
            _ => {}
        }
    }
}
