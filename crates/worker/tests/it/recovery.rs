use crate::*;

#[tokio::test(flavor = "multi_thread")]
async fn an_interrupted_render_fails_and_is_not_repeated() {
    let w = World::new().await;
    let a = w.peer("a");
    let first = w.job(&a, "job_active", slow()).await;
    let second = w.job(&a, "job_queued", json!({})).await;
    w.worker.offer(&a, &first).await.unwrap();
    w.worker.offer(&a, &second).await.unwrap();
    let before = w.wait(&a, "job_active", |s| s == JobState::Rendering).await;
    // Give the log time to reach the disk.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let leftover = w.job_dirs()[0].clone();
    // A partial file without a note from the renderer proves nothing.
    std::fs::write(leftover.join("output.mp4"), b"partial").unwrap();

    let w = w.crash().await;
    for offer in [&first, &second] {
        let status = w.worker.offer(&a, offer).await.unwrap();
        assert_eq!((status.state, error(&status).code), (JobState::Failed, ErrorCode::RendererCrashed));
        assert!(error(&status).retryable && status.seq > before.seq);
    }
    assert!(w.renderer.started.lock().unwrap().is_empty());
    let log = w.log(&a, "job_active").await;
    assert!(log.contains("Simulating") && log.contains("Retry the shot"), "{log}");
    assert!(w.job_dirs().is_empty());

    let mut retry = first.clone();
    retry.attempt = 2;
    retry.manifest.extensions.get_mut(SIMULATION_EXTENSION).unwrap().data = json!({});
    w.worker.offer(&a, &retry).await.unwrap();
    w.wait(&a, "job_active", |s| s == JobState::Returning).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_finished_video_survives_a_crash() {
    let w = World::new().await;
    let a = w.peer("a");
    w.run(&a, "job_kept", json!({})).await;
    let kept = w.read(&a, "job_kept", ArtifactKind::Video, 0).await.unwrap();

    // The render is over, its check is not.
    let unchecked = async |w: World, id: &str, simulation: Value| {
        w.verifier.open.send_replace(false);
        let offer = w.job(&a, id, simulation).await;
        w.worker.offer(&a, &offer).await.unwrap();
        w.wait(&a, id, |s| s == JobState::Validating).await;
        w.crash().await
    };
    let w = unchecked(w, "job_good", json!({})).await;
    let result = w.wait(&a, "job_good", |s| s == JobState::Returning).await.result.unwrap();
    assert_eq!(result.encoder, "simulated-h264");
    let video = w.read(&a, "job_good", ArtifactKind::Video, 0).await.unwrap();
    assert_eq!(Digest::of(&video), result.media.info.digest);
    assert_eq!(w.log(&a, "job_good").await.len() as u64, result.log_bytes);
    // An older result is still there and unchanged.
    assert_eq!(w.read(&a, "job_kept", ArtifactKind::Video, 0).await.unwrap(), kept);
    assert!(w.renderer.started.lock().unwrap().is_empty());

    // The new frame total survives too.
    let w = unchecked(w, "job_slow", json!({"speed": 0.5})).await;
    let result = w.wait(&a, "job_slow", |s| s == JobState::Returning).await.result.unwrap();
    assert_eq!((result.frames, result.media.info.frames), (Some(40), Some(40)));

    let w = unchecked(w, "job_bad", json!({"wrong_dimensions": true})).await;
    let status = w.wait(&a, "job_bad", JobState::is_terminal).await;
    assert_eq!(error(&status).code, ErrorCode::OutputInvalid);
    assert_eq!(std::fs::read_dir(w.dir.path().join("jobs/quarantine")).unwrap().count(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_database_write_does_not_cost_the_video() {
    let w = World::new().await;
    let a = w.peer("a");
    let db = rusqlite::Connection::open(w.dir.path().join("state.sqlite")).unwrap();
    db.busy_timeout(PATIENCE).unwrap();
    db.execute_batch(
        "CREATE TRIGGER broken BEFORE UPDATE ON worker_jobs WHEN NEW.state IN ('rendering', 'validating')
         BEGIN SELECT RAISE(FAIL, 'broken'); END",
    )
    .unwrap();
    let status = w.run(&a, "job_a", json!({})).await;
    assert_eq!(status.state, JobState::Returning, "{:?}", status.error);
    assert!(!w.read(&a, "job_a", ArtifactKind::Video, 0).await.unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lost_result_is_reported() {
    let w = World::new().await;
    let a = w.peer("a");
    w.run(&a, "job_a", json!({})).await;
    w.worker.drain("Checking.").await.unwrap();
    std::fs::remove_file(w.job_dirs()[0].join("output.mp4")).unwrap();
    let w = w.crash().await;
    let status = w.wait(&a, "job_a", JobState::is_terminal).await;
    assert_eq!((status.state, error(&status).code), (JobState::Failed, ErrorCode::OutputInvalid));
    assert!(error(&status).retryable);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_requested_cancellation_is_completed_after_a_crash() {
    let w = World::new().await;
    let local = Caller::Local;
    w.renderer.deaf.store(true, SeqCst);
    let offer = w.job(&local, "job_a", json!({})).await;
    w.worker.offer(&local, &offer).await.unwrap();
    w.wait(&local, "job_a", |s| s == JobState::Rendering).await;
    let status = w.worker.cancel(&local, &"job_a".into(), 1).await.unwrap();
    assert_eq!(status.state, JobState::Cancelling);
    let w = w.crash().await;
    let status = w.worker.job_status(&local, &"job_a".into(), 1).await.unwrap().unwrap();
    assert_eq!(status.state, JobState::Cancelled);
}
