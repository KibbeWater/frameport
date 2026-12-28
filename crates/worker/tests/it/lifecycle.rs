use crate::*;
use frameport_core::api::StopMode;

pub fn shutdowns(w: &World) -> usize {
    w.renderer.shutdowns.load(SeqCst)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_warm_renderer_stops_when_idle() {
    let w = World::with(|c| c.idle_timeout = Duration::from_millis(300)).await;
    w.run(&Caller::Local, "job_a", json!({})).await;
    assert_eq!(shutdowns(&w), 0);
    let stopped = async {
        while shutdowns(&w) == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    timeout(PATIENCE, stopped).await.unwrap();
    // It is stopped once, not after every further timeout.
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert_eq!(shutdowns(&w), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_revision_restarts_the_renderer() {
    let w = World::new().await;
    let local = Caller::Local;
    w.run(&local, "job_a", json!({})).await;
    w.run(&local, "job_b", json!({})).await;
    assert_eq!(shutdowns(&w), 0, "the same revision stays warm");

    let mut spec = spec();
    spec.game.render_distance = Some(12);
    let next = revision(spec);
    w.worker.activate(&local, &next).await.unwrap();
    // Jobs accepted for the old revision still use it.
    w.run(&local, "job_c", json!({})).await;
    w.worker.offer(&local, &offer("job_d", &next, json!({}))).await.unwrap();
    w.wait(&local, "job_d", |s| s == JobState::Returning).await;
    assert!(shutdowns(&w) >= 1);
    assert!(w.log(&local, "job_d").await.contains("environment changed"));
}

#[tokio::test(flavor = "multi_thread")]
async fn drain_finishes_accepted_jobs() {
    let w = World::new().await;
    let local = Caller::Local;
    for id in ["job_a", "job_b"] {
        let offer = w.job(&local, id, json!({"delay_ms_per_frame": 2})).await;
        w.worker.offer(&local, &offer).await.unwrap();
    }
    w.worker.drain("Updating.").await.unwrap();
    for id in ["job_a", "job_b"] {
        let status = w.worker.job_status(&local, &id.into(), 1).await.unwrap().unwrap();
        assert_eq!(status.state, JobState::Returning);
    }
    let late = w.job(&local, "job_c", json!({})).await;
    assert_eq!(code(w.worker.offer(&local, &late).await), ErrorCode::WorkerUnavailable);
}

#[tokio::test(flavor = "multi_thread")]
async fn stopping_leaves_every_attempt_decided() {
    for (mode, active) in [(StopMode::Drain, JobState::Returning), (StopMode::Now, JobState::Failed)] {
        let w = World::new().await;
        let local = Caller::Local;
        let delay = if mode == StopMode::Drain { 20 } else { 60_000 };
        let first = w.job(&local, "job_a", json!({"delay_ms_per_frame": delay})).await;
        let second = w.job(&local, "job_b", json!({})).await;
        w.worker.offer(&local, &first).await.unwrap();
        w.worker.offer(&local, &second).await.unwrap();
        w.wait(&local, "job_a", |s| s == JobState::Rendering).await;
        let mut updates = w.worker.updates(&local, 0).await.unwrap();
        w.worker.stop(mode).await.unwrap();
        w.worker.stop(mode).await.unwrap();

        // The stream still delivers the outcomes before it ends.
        let mut last = BTreeMap::new();
        let end = loop {
            match updates.next().await.unwrap() {
                Ok(status) => drop(last.insert(status.job_id.to_string(), status)),
                Err(e) => break e,
            }
        };
        assert_eq!(end.code, ErrorCode::WorkerUnavailable);
        assert_eq!(last["job_a"].state, active);
        assert_eq!(last["job_b"].state, JobState::Failed);
        assert!(error(&last["job_b"]).retryable);
        assert_eq!(shutdowns(&w), 1);
        assert!(!w.renderer.started.lock().unwrap().contains(&"job_b".to_owned()));
    }
}
