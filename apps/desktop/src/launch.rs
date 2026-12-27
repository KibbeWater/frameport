//! The app's part in the launch check after an update. The service checks
//! itself, see `docs/updates.md`. The app helps when the service does not get
//! that far, and gives way when the previous version came back.

use frameport_core::{Error, Result};
use frameport_ipc::{InstanceLock, Layout};
use frameport_update::{Recovery, locate_installation};
use semver::Version;
use std::{
    path::PathBuf,
    sync::atomic::{AtomicBool, Ordering},
};

pub struct LaunchCheck {
    recovery: Recovery,
    /// This app's own file and version.
    program: PathBuf,
    version: Version,
    /// Set from the start if the user put a failed version back by hand.
    gave_way: AtomicBool,
}

impl LaunchCheck {
    pub fn new(layout: &Layout, program: PathBuf, version: Version) -> Self {
        let recovery = Recovery::new(layout.home().to_owned());
        let check = Self { recovery, program, version, gave_way: AtomicBool::new(false) };
        check.gave_way.store(check.is_rolled_back(), Ordering::SeqCst);
        check
    }

    /// Whether this version was just installed and has not worked yet.
    pub fn is_pending(&self) -> bool {
        self.recovery.is_unconfirmed(&self.program).unwrap_or_else(|error| {
            tracing::warn!(%error, "the update record could not be read");
            false
        })
    }

    fn is_rolled_back(&self) -> bool {
        !self.is_pending() && self.recovery.has_failed(&self.version).unwrap_or(false)
    }

    /// Brings the previous version back. Fails while a service is running.
    pub async fn undo(&self, layout: &Layout) -> Result<()> {
        let lock = InstanceLock::acquire(layout).await?;
        let recovery = self.recovery.clone();
        let restored = tokio::task::spawn_blocking(move || recovery.restore()).await;
        drop(lock);
        restored.map_err(|_| Error::internal("The previous version could not be restored."))??;
        Ok(())
    }

    /// What to start instead of this app, once, after it was rolled back.
    pub fn replacement(&self) -> Option<PathBuf> {
        if !self.is_rolled_back() || self.gave_way.swap(true, Ordering::SeqCst) {
            return None;
        }
        // macOS opens a bundle, Windows a program.
        let bundle = locate_installation(&self.program, "macos").filter(|_| cfg!(target_os = "macos"));
        Some(bundle.unwrap_or_else(|| self.program.clone()))
    }
}
