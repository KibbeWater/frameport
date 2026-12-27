//! Runs renders on this machine for the local controller and for paired peers.
//!
//! [`WorkerRuntime`] implements [`WorkerEndpoint`]. It checks permissions,
//! stages profiles, renders one accepted attempt at a time and keeps each
//! result until the controller acknowledges it.
//!
//! [`WorkerEndpoint`]: frameport_core::traits::WorkerEndpoint

mod access;
mod config;
mod environment;
mod execute;
mod jobdir;
mod ledger;
mod log;
mod offer;
mod recover;
mod runtime;
mod upload;

pub use config::{Quotas, WorkerConfig};
pub use log::Sanitizer;
pub use runtime::WorkerRuntime;

use frameport_core::{Error, ErrorCode, Result, Stage};
use std::sync::{Mutex, MutexGuard, PoisonError};

/// Runs work that touches the disk or the database.
async fn blocking<T: Send + 'static>(work: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(work)
        .await
        .unwrap_or_else(|_| Err(Error::internal("A worker task stopped unexpectedly.")))
}

/// Every critical section leaves its data consistent, so a panic elsewhere is harmless.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn preflight(code: ErrorCode, message: impl Into<String>) -> Error {
    Error::new(code, Stage::Preflight, message)
}

fn cancelled_error() -> Error {
    Error::new(ErrorCode::Cancelled, Stage::Render, "The render was cancelled.")
}
