//! Starts real background processes: this binary, run as `<self> service run`.

use async_trait::async_trait;
use frameport_core::{
    ErrorCode, Result,
    api::{Empty, Request, Status, StopMode, WatchRequest, WatchSnapshot},
};
use frameport_ipc::{
    Client, Handler, InstanceLock, Layout, Server, WatchEvents, connect_or_start, testing::FakeHandler,
};
use serde_json::{Value, json};
use std::{io::Write, path::Path, sync::Arc, time::Duration};
use tokio::{sync::Notify, time::sleep};

const LIMIT: Duration = Duration::from_secs(20);

struct Service {
    fake: Arc<FakeHandler>,
    stop: Arc<Notify>,
}

#[async_trait]
impl Handler for Service {
    async fn call(&self, request: Request) -> Result<Value> {
        if let Request::ServiceStop { .. } = request {
            self.stop.notify_one();
            return Ok(json!({}));
        }
        self.fake.call(request).await
    }
    async fn watch(&self, request: WatchRequest) -> Result<(WatchSnapshot, WatchEvents)> {
        self.fake.watch(request).await
    }
}

/// Files in the home directory choose how it misbehaves.
async fn service() {
    let layout = Layout::resolve().unwrap();
    let started = layout.home().join("started");
    let mut log = std::fs::File::options().create(true).append(true).open(started).unwrap();
    writeln!(log, "{}", std::process::id()).unwrap();
    if layout.home().join("crash").exists() {
        std::process::exit(1);
    }
    let Ok(lock) = InstanceLock::acquire(&layout).await else { return };
    // Wide enough for racing clients to see the lock without a socket.
    sleep(Duration::from_millis(100)).await;
    let server = Server::bind(&lock).unwrap();
    let stop = Arc::new(Notify::new());
    let handler = Arc::new(Service { fake: FakeHandler::new(), stop: stop.clone() });
    let shutdown = async {
        // Never outlives a failed test by much.
        let _ = tokio::time::timeout(Duration::from_secs(60), stop.notified()).await;
    };
    server.run(handler, shutdown).await;
}

fn starts(layout: &Layout) -> Vec<u32> {
    let text = std::fs::read_to_string(layout.home().join("started")).unwrap_or_default();
    text.lines().map(|l| l.parse().unwrap()).collect()
}

fn home() -> (tempfile::TempDir, Layout) {
    let tmp = tempfile::tempdir().unwrap();
    let layout = Layout::at(tmp.path().join("home")).unwrap();
    layout.create().unwrap();
    (tmp, layout)
}

async fn stop(client: &Client) {
    client.call::<Empty>(Request::ServiceStop { mode: StopMode::Now }).await.unwrap();
}

async fn racing_clients_share_one_service(exe: &Path) {
    let (_tmp, layout) = home();
    let clients = futures::future::join_all((0..8).map(|_| connect_or_start(&layout, exe, LIMIT))).await;
    for client in &clients {
        client.as_ref().unwrap().call::<Status>(Request::Status).await.unwrap();
    }
    let pids = starts(&layout);
    assert_eq!(pids.len(), 1);
    #[cfg(unix)]
    {
        let pid = rustix::process::Pid::from_raw(pids[0] as i32).unwrap();
        assert_eq!(rustix::process::getsid(Some(pid)).unwrap(), pid, "not in its own session");
    }
    stop(clients[0].as_ref().unwrap()).await;
}

async fn a_stopping_service_is_replaced(exe: &Path) {
    let (_tmp, layout) = home();
    // Holds the lock without answering, like a service that is shutting down.
    let old = InstanceLock::acquire(&layout).await.unwrap();
    let (client, ()) = tokio::join!(connect_or_start(&layout, exe, LIMIT), async {
        sleep(Duration::from_millis(400)).await;
        assert!(starts(&layout).is_empty());
        drop(old);
    });
    assert_eq!(starts(&layout).len(), 1);
    stop(&client.unwrap()).await;
}

#[cfg(unix)]
async fn a_killed_service_is_replaced(exe: &Path) {
    let (_tmp, layout) = home();
    let first = connect_or_start(&layout, exe, LIMIT).await.unwrap();
    let pid = rustix::process::Pid::from_raw(starts(&layout)[0] as i32).unwrap();
    rustix::process::kill_process(pid, rustix::process::Signal::KILL).unwrap();
    let lost = async {
        while first.is_connected() {
            sleep(Duration::from_millis(5)).await;
        }
    };
    tokio::time::timeout(LIMIT, lost).await.unwrap();
    assert!(layout.endpoint().exists(), "the crash should leave a stale socket");
    let second = connect_or_start(&layout, exe, LIMIT).await.unwrap();
    assert_eq!(starts(&layout).len(), 2);
    stop(&second).await;
}

async fn failures_are_reported(exe: &Path) {
    let (_tmp, layout) = home();
    std::fs::write(layout.home().join("crash"), "").unwrap();
    let error = connect_or_start(&layout, exe, LIMIT).await.err().unwrap();
    assert_eq!((error.code, error.retryable), (ErrorCode::ServiceUnavailable, false));
    assert_eq!(starts(&layout).len(), 1);

    let missing = layout.home().join("missing");
    let error = connect_or_start(&layout, &missing, LIMIT).await.err().unwrap();
    assert_eq!(error.code, ErrorCode::ServiceUnavailable);
    assert!(!error.message.contains(layout.home().to_str().unwrap()));

    let _held = InstanceLock::acquire(&layout).await.unwrap();
    let error = connect_or_start(&layout, exe, Duration::from_millis(200)).await.err().unwrap();
    assert_eq!((error.code, error.retryable), (ErrorCode::ServiceUnavailable, true));
}

#[tokio::main]
async fn main() {
    if std::env::args().skip(1).eq(["service", "run"]) {
        return service().await;
    }
    let exe = std::env::current_exe().unwrap();
    racing_clients_share_one_service(&exe).await;
    a_stopping_service_is_replaced(&exe).await;
    #[cfg(unix)]
    a_killed_service_is_replaced(&exe).await;
    failures_are_reported(&exe).await;
    println!("start: all scenarios passed");
}
