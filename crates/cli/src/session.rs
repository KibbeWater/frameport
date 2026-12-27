//! Access to the background service.

use crate::test_identity;
use frameport_core::{Error, Result};
use frameport_ipc::{Client, Layout, START_TIMEOUT, connect_or_start};

#[derive(Clone)]
pub struct Session {
    layout: Layout,
}

impl Session {
    pub fn resolve() -> Result<Self> {
        test_identity::check()?;
        Ok(Self { layout: Layout::resolve()? })
    }

    pub fn layout(&self) -> &Layout {
        &self.layout
    }

    /// Starts the service with this executable when it is not running.
    pub async fn client(&self) -> Result<Client> {
        let executable = std::env::current_exe()
            .map_err(|e| Error::internal(format!("This executable could not be located: {}.", e.kind())))?;
        connect_or_start(&self.layout, &executable, START_TIMEOUT).await
    }
}
