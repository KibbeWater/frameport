//! Hosts the service in this process.

use crate::{session::Session, test_identity};
use frameport_core::Result;
use frameport_service::RunOptions;

/// A service in the background has no terminal, so its log is the only place
/// where a failed start can be seen.
pub async fn run(session: &Session) -> Result<()> {
    let mut options = RunOptions::default();
    test_identity::apply(&mut options);
    let result = frameport_service::run(session.layout().clone(), options).await;
    if let Err(error) = &result {
        tracing::error!(code = ?error.code, "the service stopped: {error}");
    }
    result
}
