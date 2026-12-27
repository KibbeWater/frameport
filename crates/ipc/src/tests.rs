//! Transport behaviour from both ends of a connection.

use crate::{
    Client, Connect, Follow, Handler, InstanceLock, Layout, Retry, Server, Update, WatchEvents,
    frame::{FrameReader, MAX_FRAME_BYTES},
    server::serve_connection,
    testing::{FakeHandler, FakeService, job},
};
use async_trait::async_trait;
use frameport_core::{
    Cursor, EVENT_VERSION, Error, ErrorCode, Result, Timestamp,
    api::{Request, ResponseBody, ResponseFrame, Status, WatchRequest, WatchSnapshot},
    event::{Event, EventBody},
    job::{Artifacts, Job, JobState, Progress},
};
use futures::StreamExt;
use serde_json::{Value, json};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering::SeqCst},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncWriteExt, DuplexStream, ReadHalf, WriteHalf},
    sync::{Notify, oneshot},
    time::{sleep, timeout},
};
use tokio_util::sync::CancellationToken;

fn queue_event(n: u64) -> Event {
    Event {
        schema_version: EVENT_VERSION,
        cursor: Cursor(n),
        at: Timestamp::from_unix_millis(0),
        body: EventBody::QueueChanged { paused: false },
    }
}

fn state(id: &str, state: JobState) -> EventBody {
    EventBody::JobState { batch_id: None, job_id: id.into(), attempt: 1, state }
}

fn completed(id: &str) -> EventBody {
    let artifacts =
        Artifacts { video: format!("{id}.mp4"), report: format!("{id}.json"), log: None, files: Vec::new() };
    EventBody::JobCompleted { batch_id: None, job_id: id.into(), attempt: 1, artifacts }
}

/// Speaks the wire format directly.
struct Raw {
    reader: FrameReader<ReadHalf<DuplexStream>>,
    writer: WriteHalf<DuplexStream>,
}

impl Raw {
    fn new(stream: DuplexStream) -> Self {
        let (read, writer) = tokio::io::split(stream);
        Self { reader: FrameReader::new(read), writer }
    }
    fn connect(handler: Arc<dyn Handler>) -> Self {
        let (client, server) = tokio::io::duplex(1024);
        tokio::spawn(serve_connection(server, handler, CancellationToken::new()));
        Self::new(client)
    }
    async fn send(&mut self, line: &str) {
        self.writer.write_all(format!("{line}\n").as_bytes()).await.unwrap();
    }
    async fn receive(&mut self) -> Option<ResponseFrame> {
        let line = self.reader.next().await.unwrap()?;
        Some(serde_json::from_slice(&line).unwrap())
    }
    async fn error(&mut self, id: u64) -> Error {
        match self.receive().await.unwrap() {
            ResponseFrame { id: got, body: ResponseBody::Error(e) } if got == id => e,
            other => panic!("expected an error for {id}, got {other:?}"),
        }
    }
}

/// `queue.pause` waits for `release`, `queue.resume` panics, `watch` never stops.
#[derive(Default)]
struct Probe {
    started: Notify,
    release: Notify,
    finished: AtomicBool,
    produced: Arc<AtomicU64>,
    watch_dropped: Arc<Notify>,
    /// Pause before each event.
    interval: Duration,
}

struct NotifyOnDrop(Arc<Notify>);
impl Drop for NotifyOnDrop {
    fn drop(&mut self) {
        self.0.notify_one();
    }
}

#[async_trait]
impl Handler for Probe {
    async fn call(&self, request: Request) -> Result<Value> {
        match request {
            Request::QueuePause => {
                self.started.notify_one();
                self.release.notified().await;
                self.finished.store(true, SeqCst);
                Ok(json!({}))
            }
            Request::QueueResume => panic!("scripted"),
            Request::SupportPreview => Ok(json!("x".repeat(MAX_FRAME_BYTES))),
            _ => Ok(json!("ok")),
        }
    }
    async fn watch(&self, _: WatchRequest) -> Result<(WatchSnapshot, WatchEvents)> {
        let guard = NotifyOnDrop(self.watch_dropped.clone());
        let (produced, interval) = (self.produced.clone(), self.interval);
        let events = futures::stream::unfold((guard, produced), move |(guard, produced)| async move {
            sleep(interval).await;
            let n = produced.fetch_add(1, SeqCst) + 1;
            Some((Ok(queue_event(n)), (guard, produced)))
        });
        Ok((WatchSnapshot { cursor: Cursor(0), jobs: vec![] }, events.boxed()))
    }
}

async fn client(handler: Arc<dyn Handler>) -> Client {
    FakeService::new(handler).connect().await.unwrap()
}

#[tokio::test]
async fn typed_calls_and_errors() {
    let fake = FakeHandler::new();
    fake.put_job(job("job_1", JobState::Rendering));
    let client = client(fake.clone()).await;
    let got: Job = client.call(Request::JobsGet { job_id: "job_1".into() }).await.unwrap();
    assert_eq!(got.state, JobState::Rendering);
    let status: Status = client.call(Request::Status).await.unwrap();
    assert_eq!(status.active.len(), 1);
    let missing = client.call::<Job>(Request::JobsGet { job_id: "job_2".into() }).await.unwrap_err();
    assert_eq!(missing.code, ErrorCode::NotFound);

    fake.respond("queue.pause", Err::<(), _>(Error::invalid("always")));
    fake.respond_once("queue.pause", Ok(json!({"unexpected": 1})));
    let wrong_shape = client.call::<Status>(Request::QueuePause).await.unwrap_err();
    assert_eq!(wrong_shape.code, ErrorCode::ProtocolMismatch);
    let scripted = client.call::<Status>(Request::QueuePause).await.unwrap_err();
    assert_eq!(scripted.message, "always");
    assert_eq!(fake.requests().len(), 5);
}

#[tokio::test]
async fn a_slow_call_does_not_block_others() {
    let probe = Arc::new(Probe::default());
    let client = client(probe.clone()).await;
    let slow = tokio::spawn({
        let client = client.clone();
        async move { client.call::<Value>(Request::QueuePause).await }
    });
    probe.started.notified().await;
    assert_eq!(client.call::<Value>(Request::Status).await.unwrap(), "ok");
    probe.release.notify_one();
    slow.await.unwrap().unwrap();
}

#[tokio::test]
async fn handler_panics_and_oversized_results_become_errors() {
    let client = client(Arc::new(Probe::default())).await;
    let panicked = client.call::<Value>(Request::QueueResume).await.unwrap_err();
    assert_eq!(panicked.code, ErrorCode::Internal);
    let large = client.call::<Value>(Request::SupportPreview).await.unwrap_err();
    assert_eq!(large.code, ErrorCode::LimitExceeded);
    assert_eq!(client.call::<Value>(Request::Status).await.unwrap(), "ok");
}

#[tokio::test]
async fn bad_requests_are_answered_by_kind() {
    let mut raw = Raw::connect(FakeHandler::new());
    raw.send(r#"{"api_version":99,"id":1,"method":"from.the.future","extra":true}"#).await;
    let e = raw.error(1).await;
    assert_eq!(
        (e.code, e.required.as_deref(), e.available.as_deref()),
        (ErrorCode::ProtocolMismatch, Some("1"), Some("99"))
    );
    raw.send(r#"{"api_version":1,"id":2,"method":"from.the.future"}"#).await;
    assert_eq!(raw.error(2).await.code, ErrorCode::UnsupportedVersion);
    raw.send(r#"{"api_version":1,"id":3,"method":"jobs.get","params":{"job_id":["/secret/path"]}}"#).await;
    let e = raw.error(3).await;
    assert_eq!(e.code, ErrorCode::InvalidInput);
    assert!(!e.message.contains("secret"));
    raw.send(r#"{"api_version":1,"id":4,"method":"status"}"#).await;
    assert!(matches!(raw.receive().await.unwrap(), ResponseFrame { id: 4, body: ResponseBody::Result(_) }));
    raw.send("not json").await;
    assert_eq!(raw.error(0).await.code, ErrorCode::ProtocolMismatch);
    assert!(raw.receive().await.is_none());
}

#[tokio::test]
async fn an_oversized_request_closes_the_connection() {
    let raw = Raw::connect(FakeHandler::new());
    let Raw { mut reader, mut writer } = raw;
    let flood = tokio::spawn(async move { writer.write_all(&vec![b'x'; 2 * MAX_FRAME_BYTES]).await });
    let line = reader.next().await.unwrap().unwrap();
    let frame: ResponseFrame = serde_json::from_slice(&line).unwrap();
    assert!(
        matches!(frame, ResponseFrame { id: 0, body: ResponseBody::Error(e) } if e.code == ErrorCode::LimitExceeded)
    );
    assert!(reader.next().await.unwrap().is_none());
    drop(reader);
    assert!(flood.await.unwrap().is_err());
}

#[tokio::test]
async fn a_half_closed_client_still_gets_its_answer() {
    let mut raw = Raw::connect(FakeHandler::new());
    raw.send(r#"{"api_version":1,"id":1,"method":"jobs.list","params":{}}"#).await;
    raw.writer.shutdown().await.unwrap();
    assert!(matches!(raw.receive().await.unwrap().body, ResponseBody::Result(_)));
    assert!(raw.receive().await.is_none());
}

#[tokio::test]
async fn calls_finish_after_the_client_leaves() {
    let probe = Arc::new(Probe::default());
    let client = client(probe.clone()).await;
    let call = tokio::spawn(async move { client.call::<Value>(Request::QueuePause).await });
    probe.started.notified().await;
    call.abort();
    let _ = call.await;
    probe.release.notify_one();
    timeout(Duration::from_secs(5), async {
        while !probe.finished.load(SeqCst) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test(start_paused = true)]
async fn quiet_watches_send_heartbeats() {
    let probe = Arc::new(Probe { interval: Duration::from_secs(40), ..Probe::default() });
    let mut raw = Raw::connect(probe);
    let begun = tokio::time::Instant::now();
    raw.send(r#"{"api_version":1,"id":1,"method":"watch","params":{}}"#).await;
    let mut kinds = vec![];
    for _ in 0..4 {
        kinds.push(raw.receive().await.unwrap().body);
    }
    assert!(matches!(
        kinds[..],
        [ResponseBody::Snapshot(_), ResponseBody::Heartbeat, ResponseBody::Heartbeat, ResponseBody::Event(_)]
    ));
    assert_eq!(begun.elapsed().as_secs(), 40);
}

#[tokio::test(start_paused = true)]
async fn a_client_that_stops_reading_holds_back_the_watch_and_is_dropped() {
    let probe = Arc::new(Probe::default());
    let mut raw = Raw::connect(probe.clone());
    raw.send(r#"{"api_version":1,"id":1,"method":"watch","params":{}}"#).await;
    sleep(Duration::from_secs(20)).await;
    let produced = probe.produced.load(SeqCst);
    assert!(produced < 100, "{produced} events were produced for a stalled client");
    sleep(Duration::from_secs(5)).await;
    assert_eq!(probe.produced.load(SeqCst), produced);
    timeout(Duration::from_secs(30), probe.watch_dropped.notified()).await.unwrap();
}

#[tokio::test]
async fn dropping_a_watch_cancels_only_that_watch() {
    let probe = Arc::new(Probe { interval: Duration::from_millis(1), ..Probe::default() });
    let client = client(probe.clone()).await;
    let (_, mut kept) = client.watch(WatchRequest::default()).await.unwrap();
    let (_, dropped) = client.watch(WatchRequest::default()).await.unwrap();
    drop(dropped);
    timeout(Duration::from_secs(5), probe.watch_dropped.notified()).await.unwrap();
    kept.next().await.unwrap().unwrap();
    assert_eq!(client.call::<Value>(Request::Status).await.unwrap(), "ok");
    // The connection stays open for the watch and closes with it.
    drop(client);
    kept.next().await.unwrap().unwrap();
    drop(kept);
    timeout(Duration::from_secs(5), probe.watch_dropped.notified()).await.unwrap();
}

#[tokio::test]
async fn an_unread_watch_fails_without_blocking_calls() {
    let client = client(Arc::new(Probe::default())).await;
    let (_, mut watch) = client.watch(WatchRequest::default()).await.unwrap();
    let mut received = 0;
    while client.connection_is_watching() {
        assert_eq!(client.call::<Value>(Request::Status).await.unwrap(), "ok");
        sleep(Duration::from_millis(5)).await;
    }
    let error = loop {
        match watch.next().await.unwrap() {
            Ok(event) => {
                received += 1;
                assert_eq!(event.cursor, Cursor(received));
            }
            Err(e) => break e,
        }
    };
    assert!(received > 1000);
    assert_eq!(error.code, ErrorCode::StreamError);
    assert!(watch.next().await.is_none());
}

#[tokio::test(start_paused = true)]
async fn lost_connections_map_to_the_right_codes() {
    let (near, far) = tokio::io::duplex(1024);
    let client = Client::from_stream(near);
    let mut service = Raw::new(far);
    let (watching, ()) = tokio::join!(client.watch(WatchRequest::default()), async {
        service.reader.next().await.unwrap();
        service.send(r#"{"id":1,"kind":"snapshot","data":{"cursor":"evt_1","jobs":[]}}"#).await;
    });
    let (_, mut watch) = watching.unwrap();
    // Silent for longer than any healthy service: no heartbeat arrives.
    let call = client.call::<Value>(Request::Status);
    let (event, call) = tokio::join!(watch.next(), call);
    assert_eq!(event.unwrap().unwrap_err().code, ErrorCode::StreamError);
    assert_eq!(call.unwrap_err().code, ErrorCode::ServiceUnavailable);
    assert!(!client.is_connected());
    let after = client.watch(WatchRequest::default()).await.err().unwrap();
    assert_eq!(after.code, ErrorCode::ServiceUnavailable);
}

#[tokio::test(start_paused = true)]
async fn a_long_call_may_be_silent() {
    let probe = Arc::new(Probe::default());
    let client = client(probe.clone()).await;
    let (result, ()) = tokio::join!(client.call::<Value>(Request::QueuePause), async {
        sleep(Duration::from_secs(600)).await;
        probe.release.notify_one();
    });
    result.unwrap();
}

#[tokio::test]
async fn an_unknown_event_fails_only_its_watch() {
    let (near, far) = tokio::io::duplex(1024);
    let client = Client::from_stream(near);
    let mut service = Raw::new(far);
    let (watching, ()) = tokio::join!(client.watch(WatchRequest::default()), async {
        service.send(r#"{"id":1,"kind":"snapshot","data":{"cursor":"evt_1","jobs":[]}}"#).await;
        service.send(r#"{"id":1,"kind":"event","data":{"type":"job.teleported"}}"#).await;
    });
    let error = watching.unwrap().1.next().await.unwrap().unwrap_err();
    assert_eq!((error.code, error.retryable), (ErrorCode::ProtocolMismatch, false));
    assert!(client.is_connected());
}

/// Real endpoint, real lock.
async fn serve(
    layout: &Layout,
    handler: Arc<dyn Handler>,
) -> (tokio::task::JoinHandle<()>, oneshot::Sender<()>) {
    let lock = InstanceLock::acquire(layout).await.unwrap();
    let server = Server::bind(&lock).unwrap();
    let (stop, stopped) = oneshot::channel::<()>();
    let task = tokio::spawn(async move { server.run(handler, async { drop(stopped.await) }).await });
    (task, stop)
}

#[tokio::test]
async fn shutdown_finishes_calls_and_ends_watches() {
    let tmp = tempfile::tempdir().unwrap();
    let layout = Layout::at(tmp.path()).unwrap();
    assert_eq!(Client::connect(&layout).await.err().unwrap().code, ErrorCode::ServiceUnavailable);
    let probe = Arc::new(Probe { interval: Duration::from_secs(60), ..Probe::default() });
    let (server, stop) = serve(&layout, probe.clone()).await;
    let client = Client::connect(&layout).await.unwrap();
    let (_, mut watch) = client.watch(WatchRequest::default()).await.unwrap();
    let call = tokio::spawn(async move { client.call::<Value>(Request::QueuePause).await });
    probe.started.notified().await;
    stop.send(()).unwrap();
    let ended = watch.next().await.unwrap().unwrap_err();
    assert_eq!((ended.code, ended.retryable), (ErrorCode::StreamError, true));
    probe.release.notify_one();
    call.await.unwrap().unwrap();
    server.await.unwrap();
    assert_eq!(Client::connect(&layout).await.err().unwrap().code, ErrorCode::ServiceUnavailable);
    InstanceLock::acquire(&layout).await.unwrap();
}

#[tokio::test]
async fn a_long_home_path_still_connects() {
    let tmp = tempfile::tempdir().unwrap();
    let layout = Layout::at(tmp.path().join("long".repeat(40))).unwrap();
    let (server, stop) = serve(&layout, FakeHandler::new()).await;
    let client = Client::connect(&layout).await.unwrap();
    client.call::<Status>(Request::Status).await.unwrap();
    stop.send(()).unwrap();
    server.await.unwrap();
    #[cfg(unix)]
    assert!(!layout.endpoint().parent().unwrap().exists());
}

fn follow(service: &Arc<FakeService>, request: WatchRequest) -> Follow {
    Follow::new(service.clone(), request)
}

async fn event(follow: &mut Follow) -> Event {
    match follow.next().await {
        Some(Ok(Update::Event(event))) => event,
        other => panic!("expected an event, got {other:?}"),
    }
}

#[tokio::test(start_paused = true)]
async fn follow_resumes_from_the_last_event_without_polling() {
    let fake = FakeHandler::new();
    fake.put_job(job("job_1", JobState::Queued));
    let service = FakeService::new(fake.clone());
    let request = WatchRequest { job_id: Some("job_1".into()), progress: true, ..Default::default() };
    let mut watch = follow(&service, request);
    assert!(matches!(watch.next().await, Some(Ok(Update::Snapshot(s))) if s.jobs.len() == 1));
    fake.push(state("job_1", JobState::Rendering));
    assert_eq!(event(&mut watch).await.cursor, Cursor(1));
    fake.push(EventBody::QueueChanged { paused: true });
    // Its cursor is that of an event this watch does not include.
    let progress = EventBody::JobProgress {
        batch_id: None,
        job_id: "job_1".into(),
        attempt: 1,
        state: JobState::Rendering,
        progress: Progress::default(),
    };
    fake.push(progress);
    assert_eq!(event(&mut watch).await.cursor, Cursor(2));
    assert_eq!(watch.cursor(), Some(Cursor(1)));

    service.stop();
    assert!(
        matches!(watch.next().await, Some(Ok(Update::Disconnected(e))) if e.code == ErrorCode::StreamError)
    );
    // Giving up on `next` during the outage loses nothing.
    assert!(timeout(Duration::from_secs(60), watch.next()).await.is_err());
    fake.push(state("job_1", JobState::Returning));
    fake.push(completed("job_1"));
    service.start();
    assert!(matches!(watch.next().await, Some(Ok(Update::Reconnected))));
    // The progress sent before the outage has cursor 2, so it is replayed too.
    let mut cursors = vec![];
    while let Some(update) = watch.next().await {
        if let Update::Event(e) = update.unwrap()
            && !matches!(e.body, EventBody::JobProgress { .. })
        {
            cursors.push(e.cursor.0);
        }
    }
    assert_eq!(cursors, [3, 4]);
    assert!(fake.requests().iter().all(|r| matches!(r, Request::Watch(_))));
}

#[tokio::test(start_paused = true)]
async fn follow_lists_finished_shots_once_when_the_snapshot_repeats() {
    let fake = FakeHandler::new();
    for id in ["job_1", "job_2", "job_3"] {
        let mut member = job(id, JobState::Rendering);
        member.batch_id = Some("batch_1".into());
        fake.put_job(member);
    }
    let finish = |id: &str| {
        let EventBody::JobCompleted { job_id, attempt, artifacts, .. } = completed(id) else {
            unreachable!()
        };
        fake.push(EventBody::JobCompleted { batch_id: Some("batch_1".into()), job_id, attempt, artifacts })
    };
    finish("job_1");
    let service = FakeService::new(fake.clone());
    let request =
        WatchRequest { batch_id: Some("batch_1".into()), terminal_only: true, ..Default::default() };
    let mut watch = follow(&service, request);
    assert!(matches!(watch.next().await, Some(Ok(Update::Snapshot(_)))));
    // Until the finished shot has been listed, resuming would miss it.
    assert_eq!(watch.cursor(), None);
    assert_eq!(event(&mut watch).await.cursor, Cursor(1));
    assert_eq!(watch.cursor(), Some(Cursor(1)));

    fake.break_watches();
    assert!(matches!(watch.next().await, Some(Ok(Update::Disconnected(_)))));
    finish("job_2");
    assert!(matches!(watch.next().await, Some(Ok(Update::Snapshot(s))) if s.cursor == Cursor(2)));
    assert_eq!(watch.cursor(), None);
    assert_eq!(event(&mut watch).await.cursor, Cursor(2));
    assert_eq!(watch.cursor(), Some(Cursor(2)));
    finish("job_3");
    fake.push(EventBody::BatchFinished { batch_id: "batch_1".into(), summary: Default::default() });
    assert_eq!(event(&mut watch).await.cursor, Cursor(3));
    assert_eq!(event(&mut watch).await.cursor, Cursor(4));
    assert!(watch.next().await.is_none());
}

#[tokio::test(start_paused = true)]
async fn follow_reports_an_expired_cursor() {
    let fake = FakeHandler::new();
    fake.expire_before(Cursor(10));
    let service = FakeService::new(fake.clone());
    let mut watch = follow(&service, WatchRequest { after: Some(Cursor(3)), ..Default::default() });
    assert_eq!(watch.next().await.unwrap().unwrap_err().code, ErrorCode::CursorExpired);
    assert!(watch.next().await.is_none());
    assert_eq!(fake.requests().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn follow_gives_up_after_the_limit() {
    let fake = FakeHandler::new();
    fake.put_job(job("job_1", JobState::Rendering));
    let service = FakeService::new(fake.clone());
    let limit = Duration::from_secs(30);
    let retry = Retry { give_up_after: Some(limit), ..Retry::default() };
    let mut watch = follow(&service, WatchRequest::default()).retry(retry);
    watch.next().await.unwrap().unwrap();
    fake.push(state("job_1", JobState::Validating));
    event(&mut watch).await;
    service.stop();
    let begun = tokio::time::Instant::now();
    assert!(matches!(watch.next().await, Some(Ok(Update::Disconnected(_)))));
    let error = watch.next().await.unwrap().unwrap_err();
    assert_eq!(error.code, ErrorCode::StreamError);
    assert_eq!(error.details.unwrap()["cursor"], "evt_1");
    assert!(begun.elapsed() <= limit && begun.elapsed() >= limit / 2);

    // A service that was never there keeps its own code.
    let mut absent = follow(&service, WatchRequest::default()).retry(retry);
    assert!(matches!(absent.next().await, Some(Ok(Update::Disconnected(_)))));
    assert_eq!(absent.next().await.unwrap().unwrap_err().code, ErrorCode::ServiceUnavailable);
}

#[tokio::test(start_paused = true)]
async fn a_service_that_accepts_and_fails_counts_as_one_outage() {
    let fake = FakeHandler::new();
    let service = FakeService::new(fake.clone());
    let retry = Retry { give_up_after: Some(Duration::from_secs(5)), ..Retry::default() };
    let mut watch = follow(&service, WatchRequest::default()).retry(retry);
    let mut openings = 0;
    let error = loop {
        match watch.next().await.unwrap() {
            Ok(Update::Snapshot(_)) => {
                openings += 1;
                fake.break_watches();
            }
            Ok(_) => {}
            Err(e) => break e,
        }
    };
    assert_eq!(error.code, ErrorCode::StreamError);
    assert!((3..10).contains(&openings), "{openings}");
}
