//! Data directory layout and the local API transport.
//!
//! The service holds an [`InstanceLock`], binds a [`Server`] and runs it with a
//! [`Handler`]. Clients use [`Client::connect`] or [`connect_or_start`].
//! [`Follow`] is the watch that survives a lost connection.

mod client;
mod connect;
mod follow;
mod frame;
mod layout;
mod lock;
mod platform;
mod server;
#[cfg(any(test, feature = "testing"))]
pub mod testing;
#[cfg(test)]
mod tests;

pub use client::{Client, WatchStream};
pub use connect::{Connect, LocalService, START_TIMEOUT, connect_or_start};
pub use follow::{Follow, Retry, Update};
pub use frame::MAX_FRAME_BYTES;
pub use layout::{HOME_ENV, Layout};
pub use lock::InstanceLock;
pub use server::{Handler, Server, WatchEvents};

use frameport_core::{Error, ErrorCode, Stage};

/// The service could not be reached, or the connection dropped during a call.
fn unavailable(message: impl Into<String>) -> Error {
    Error::new(ErrorCode::ServiceUnavailable, Stage::Request, message)
}

fn protocol(message: impl Into<String>) -> Error {
    Error::new(ErrorCode::ProtocolMismatch, Stage::Request, message)
}

/// Adds what was being attempted. `io::ErrorKind` text carries no path.
fn io_error(what: &str, e: &std::io::Error) -> Error {
    let mut error = Error::from(std::io::Error::from(e.kind()));
    error.message = format!("{what}: {}.", e.kind());
    error
}
