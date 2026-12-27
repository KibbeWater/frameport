use frameport_core::{Error, ErrorCode, Result, Stage};
use std::path::Path;

/// Bytes the current user can still write to the volume holding `path`.
pub fn available_space(path: &Path) -> Result<u64> {
    Ok(fs4::available_space(path)?)
}

/// Fails with `INSUFFICIENT_DISK` unless `bytes` fit on the volume holding `path`.
pub fn ensure_space(path: &Path, bytes: u64) -> Result<()> {
    let free = available_space(path)?;
    if free >= bytes {
        return Ok(());
    }
    Err(Error::new(
        ErrorCode::InsufficientDisk,
        Stage::Transfer,
        format!("{bytes} bytes of free disk space are needed, but only {free} are available."),
    )
    .versions(bytes.to_string(), free.to_string()))
}

/// Makes a rename in `dir` survive power loss. NTFS journals renames itself.
pub(crate) fn sync_dir(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    std::fs::File::open(dir)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}
