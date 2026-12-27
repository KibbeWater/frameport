use crate::{Layout, io_error};
use frameport_core::{Error, ErrorCode, Result, Stage};
use std::{
    fs::{File, TryLockError},
    path::Path,
    sync::Arc,
    time::Duration,
};

/// Proof that this process is the only service for a data directory.
///
/// The operating system releases it if the process dies. Clones share it, and
/// it is released when the last one is dropped.
#[derive(Clone, Debug)]
pub struct InstanceLock {
    _file: Arc<File>,
    layout: Layout,
}

impl InstanceLock {
    /// Creates the data directory if needed. Fails with `INVALID_STATE` when
    /// another service holds the lock.
    pub async fn acquire(layout: &Layout) -> Result<Self> {
        layout.create()?;
        // A client checking the lock holds it for an instant, so ask again.
        for _ in 0..20 {
            if let Some(file) = try_lock(&layout.service_lock())? {
                return Ok(Self { _file: Arc::new(file), layout: layout.clone() });
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        Err(Error::new(
            ErrorCode::InvalidState,
            Stage::Request,
            "The Frameport service is already running for this data directory.",
        ))
    }

    pub fn layout(&self) -> &Layout {
        &self.layout
    }
}

/// `None` when another process holds it.
pub(crate) fn try_lock(path: &Path) -> Result<Option<File>> {
    let failed = |e| io_error("The service lock could not be opened", &e);
    let file = File::options().create(true).truncate(false).write(true).open(path).map_err(failed)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) => Err(failed(e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn only_one_holder() {
        let tmp = tempfile::tempdir().unwrap();
        let layout = Layout::at(tmp.path()).unwrap();
        let lock = InstanceLock::acquire(&layout).await.unwrap();
        let clone = lock.clone();
        drop(lock);
        assert_eq!(InstanceLock::acquire(&layout).await.unwrap_err().code, ErrorCode::InvalidState);
        drop(clone);
        InstanceLock::acquire(&layout).await.unwrap();
    }

    #[tokio::test]
    async fn a_passing_probe_does_not_stop_the_service() {
        let tmp = tempfile::tempdir().unwrap();
        let layout = Layout::at(tmp.path()).unwrap();
        layout.create().unwrap();
        let probe = try_lock(&layout.service_lock()).unwrap().unwrap();
        let (lock, ()) = tokio::join!(InstanceLock::acquire(&layout), async {
            tokio::time::sleep(Duration::from_millis(40)).await;
            drop(probe);
        });
        lock.unwrap();
    }
}
