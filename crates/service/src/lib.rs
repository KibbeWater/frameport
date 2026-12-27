//! The controller, and the process that connects every part of Frameport.
//!
//! [`run`] hosts one service for a data directory until it is asked to stop.
//! [`Service`] is the same thing for programs that manage its lifetime
//! themselves. Clients reach both through `frameport-ipc`.

mod attempts;
mod delivery;
mod handler;
mod launch;
mod logging;
mod peers;
mod progress;
mod publish;
mod scheduler;
mod service;
mod signals;
mod submit;
mod support;
mod transfer;
mod watch;
mod workers;

#[cfg(test)]
mod tests;

pub use service::{NotStarted, RunOptions, Service, Stopper};

use frameport_core::{Error, ErrorCode, Result, api::StopMode, peer::Caller};
use frameport_ipc::Layout;
use std::sync::{Mutex, MutexGuard, PoisonError};

/// This device as a controller. Remote workers know it by its certificate.
const SELF: &Caller = &Caller::Local;

/// Runs the service in this process. Returns once a client, the system or the
/// terminal asked it to stop and everything is closed.
///
/// Fails with `INVALID_STATE` if the data directory already has a service.
/// Logs to `logs/` unless the program installed its own logger before.
///
/// If an update has to be undone, the previous version takes over: in this
/// process on Unix, in a new one on Windows. A version that was installed by
/// hand takes over in the same way, after the active shots.
pub async fn run(home: Layout, options: RunOptions) -> Result<()> {
    home.create()?;
    logging::init(&home);
    let program = options.program.clone();
    let service = match Service::start(home.clone(), options).await {
        Ok(service) => service,
        Err(NotStarted::Failed(error)) => return Err(error),
        Err(NotStarted::StartAgain) => return launch::again(&home, program.as_deref()).await,
    };
    tracing::info!(version = env!("CARGO_PKG_VERSION"), "the service is ready");
    let stop = service.stopper();
    let watcher = tokio::spawn(async move {
        match signals::stop_requested().await {
            // Remote renders continue, and the next start picks everything up again.
            Ok(()) => stop.request(StopMode::Now),
            Err(e) => tracing::warn!(kind = %e.kind(), "stop signals are not handled"),
        }
    });
    let new_version = tokio::spawn({
        let (stop, program) = (service.stopper(), program.clone());
        async move {
            let Some(program) = program else { return };
            launch::replaced(&program).await;
            tracing::info!("another version was installed, it takes over after the active shots");
            stop.request(StopMode::Drain);
        }
    });
    service.wait().await;
    watcher.abort();
    new_version.abort();
    tracing::info!("the service has stopped");
    // It only ends by itself when it asked for the stop.
    if program.is_some() && new_version.await.is_ok() {
        return launch::again(&home, program.as_deref()).await;
    }
    Ok(())
}

/// Runs work that touches the disk or the database.
async fn blocking<T: Send + 'static>(work: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(work)
        .await
        .unwrap_or_else(|_| Err(Error::internal("A service task stopped unexpectedly.")))
}

/// Every critical section leaves its data consistent, so a panic elsewhere is harmless.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether the error says nothing about the outcome on the worker.
fn is_interruption(error: &Error) -> bool {
    use ErrorCode as C;
    matches!(
        error.code,
        C::WorkerUnavailable | C::TransferInterrupted | C::StreamError | C::ServiceUnavailable | C::Timeout
    )
}
