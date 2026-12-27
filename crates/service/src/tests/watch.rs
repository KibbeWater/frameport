use super::*;
use frameport_core::Cursor;
use frameport_store::EventFilter;

fn journal(desk: &Device, after: Cursor, batch: &BatchId) -> Vec<Event> {
    let filter = EventFilter { batch_id: Some(batch.clone()), ..Default::default() };
    desk.store().db.events_after(after, &filter, 10_000).unwrap().events
}

#[tokio::test]
async fn watchers_that_join_at_any_time_miss_and_repeat_nothing() {
    let desk = Device::new().await;
    let batch = desk.submit_batch("pack", (0..6).map(|n| shot(&format!("s{n}"))).collect()).await;
    let id = batch.batch_id.unwrap();
    let watchers = (0..40).map(|n| {
        let (desk, id) = (&desk, &id);
        async move {
            tokio::time::sleep(Duration::from_millis(n * 7)).await;
            let (snapshot, mut events) = desk.client.watch(watch_batch(id)).await.unwrap();
            let mut seen = Vec::new();
            while let Some(event) = soon(events.next()).await {
                seen.push(event.unwrap());
                if n % 5 == 0 {
                    // A slow reader gets the rest from the journal.
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            }
            (snapshot, seen)
        }
    });
    for (snapshot, seen) in futures::future::join_all(watchers).await {
        let live: Vec<_> = seen.iter().filter(|e| e.cursor > snapshot.cursor).cloned().collect();
        assert_eq!(live, journal(&desk, snapshot.cursor, &id));
        let earlier: Vec<_> = seen.iter().filter(|e| e.cursor <= snapshot.cursor).collect();
        let finished = snapshot.jobs.iter().filter(|j| j.state.is_terminal()).count();
        let jobs = earlier.iter().filter(|e| e.body.job_id().is_some()).count();
        assert_eq!(jobs, finished, "finished shots are reported once");
        assert!(matches!(seen.last().unwrap().body, EventBody::BatchFinished { .. }));
    }
}

#[tokio::test]
async fn a_cursor_resumes_exactly() {
    let desk = Device::new().await;
    let batch = desk.submit_batch("pack", vec![shot("a"), shot("b")]).await;
    let id = batch.batch_id.unwrap();
    desk.events(watch_batch(&id)).await;
    let all = journal(&desk, Cursor(0), &id);
    for (n, event) in all.iter().enumerate() {
        let request = WatchRequest { after: Some(event.cursor), ..watch_batch(&id) };
        assert_eq!(desk.events(request).await, all[n + 1..]);
    }
    let terminal = WatchRequest { terminal_only: true, after: Some(Cursor(0)), ..watch_batch(&id) };
    assert_eq!(desk.events(terminal).await.len(), 3);
    let nobody = WatchRequest { job_id: Some(JobId("job_none".into())), ..watch_all() };
    assert_eq!(code(desk.client.watch(nobody).await), ErrorCode::NotFound);
}

#[tokio::test]
async fn progress_is_only_sent_on_request() {
    let desk = Device::new().await;
    let job = desk.submit(simulated("a", json!({"delay_ms_per_frame": 60}))).await;
    let request = |progress| WatchRequest { job_id: Some(job.id.clone()), progress, ..watch_all() };
    let (with, without) = tokio::join!(desk.events(request(true)), desk.events(request(false)));
    let is_progress = |e: &&Event| matches!(e.body, EventBody::JobProgress { .. });
    let told = with.iter().filter(is_progress).count();
    assert!((1..=6).contains(&told), "{told} reports in about a second");
    assert_eq!(without.iter().filter(is_progress).count(), 0);
    assert!(with.is_sorted_by_key(|e| e.cursor));
}
