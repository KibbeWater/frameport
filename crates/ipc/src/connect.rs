use crate::{Client, Layout, io_error, lock::try_lock, platform::ServiceProcess, unavailable};
use async_trait::async_trait;
use frameport_core::{
    ErrorCode, Result,
    api::{Request, Status},
};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::time::{Instant, sleep, timeout_at};

/// Covers a previous service that is still finishing its shutdown.
pub const START_TIMEOUT: Duration = Duration::from_secs(20);
const POLL: Duration = Duration::from_millis(50);

/// Opens a fresh connection, for clients that outlive one.
#[async_trait]
pub trait Connect: Send + Sync {
    async fn connect(&self) -> Result<Client>;
}

/// The service for one data directory on this machine.
#[derive(Clone, Debug)]
pub struct LocalService {
    layout: Layout,
    executable: Option<PathBuf>,
}

impl LocalService {
    /// Only connects to a service that is already running.
    pub fn running(layout: Layout) -> Self {
        Self { layout, executable: None }
    }
    /// Starts the service with the `frameport` executable when needed.
    pub fn starting(layout: Layout, executable: impl Into<PathBuf>) -> Self {
        Self { layout, executable: Some(executable.into()) }
    }
}

#[async_trait]
impl Connect for LocalService {
    async fn connect(&self) -> Result<Client> {
        match &self.executable {
            Some(executable) => connect_or_start(&self.layout, executable, START_TIMEOUT).await,
            None => Client::connect(&self.layout).await,
        }
    }
}

/// Connects, first running `<executable> service run` in the background if no
/// service holds the lock. Clients that race here start one service.
///
/// `SERVICE_UNAVAILABLE` if it is not ready within `limit`.
pub async fn connect_or_start(layout: &Layout, executable: &Path, limit: Duration) -> Result<Client> {
    match Client::connect(layout).await {
        Err(e) if e.code == ErrorCode::ServiceUnavailable => {}
        other => return other,
    }
    // The service runs in the data directory, where a relative path would break.
    let executable = std::path::absolute(executable)
        .map_err(|e| unavailable(io_error("The service could not be started", &e).message))?;
    layout.create()?;
    let deadline = Instant::now() + limit;
    timeout_at(deadline, start(layout, &executable)).await.unwrap_or_else(|_| {
        Err(unavailable("The Frameport service did not become ready in time. Check its log and try again."))
    })
}

async fn start(layout: &Layout, executable: &Path) -> Result<Client> {
    // Only one client at a time decides whether to start the service.
    let _starting = loop {
        if let Some(lock) = try_lock(&layout.start_lock())? {
            break lock;
        }
        sleep(POLL).await;
    };
    let mut process: Option<ServiceProcess> = None;
    loop {
        match ready(layout).await {
            Err(e) if e.code == ErrorCode::ServiceUnavailable => {}
            other => return other,
        }
        // Held by a service that is starting or shutting down.
        let running = try_lock(&layout.service_lock())?.is_none();
        match &mut process {
            None if !running => {
                let spawned = ServiceProcess::spawn(executable, layout.home())
                    .map_err(|e| unavailable(io_error("The service could not be started", &e).message))?;
                process = Some(spawned);
            }
            None => {}
            Some(child) => {
                let exited =
                    child.has_exited().map_err(|e| io_error("The service could not be checked", &e))?;
                if exited && !running {
                    return Err(unavailable("The Frameport service stopped while starting. Check its log.")
                        .retryable(false));
                }
                if exited {
                    // Another service won the lock. Wait for that one.
                    process = None;
                }
            }
        }
        sleep(POLL).await;
    }
}

/// Connected and answering. A service that answers with an error is ready too.
async fn ready(layout: &Layout) -> Result<Client> {
    let client = Client::connect(layout).await?;
    match client.call::<Status>(Request::Status).await {
        Err(e) if e.code == ErrorCode::ServiceUnavailable => Err(e),
        _ => Ok(client),
    }
}
