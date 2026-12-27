//! Puts finished files in place without ever replacing one.

use frameport_core::{Error, ErrorCode, Result, Stage};
use std::{
    fs::{self, File},
    io::{self, ErrorKind, Write},
    path::Path,
};

pub(crate) fn failed(error: &io::Error) -> Error {
    let code = match error.kind() {
        ErrorKind::StorageFull | ErrorKind::QuotaExceeded => ErrorCode::InsufficientDisk,
        _ => ErrorCode::DeliveryFailed,
    };
    let message = format!(
        "The finished files could not be written to the output directory: {}. Check that it exists and has \
         free space, then retry the shot.",
        error.kind()
    );
    Error::new(code, Stage::Publish, message)
}

pub(crate) fn occupied(name: &str) -> Error {
    Error::new(
        ErrorCode::DestinationExists,
        Stage::Publish,
        format!(
            "'{name}' already exists in the output directory and was left alone. Move it away and retry, or \
             submit the shot with a new filename."
        ),
    )
}

/// Moves `temp` to `target` in one step. Fails with `AlreadyExists` if
/// anything is there.
pub(crate) fn move_new(temp: &Path, target: &Path) -> io::Result<()> {
    match platform::rename_new(temp, target) {
        Err(e) if e.kind() == ErrorKind::Unsupported => {}
        done => return done,
    }
    // Some network and removable file systems only have one of these.
    match fs::hard_link(temp, target) {
        Ok(()) => {
            let _ = fs::remove_file(temp);
            Ok(())
        }
        Err(e) if e.kind() == ErrorKind::AlreadyExists => Err(e),
        Err(_) => {
            // The empty file claims the name, so the rename replaces nothing of value.
            File::create_new(target)?;
            fs::rename(temp, target).inspect_err(|_| drop(fs::remove_file(target)))
        }
    }
}

/// The same for a directory.
pub(crate) fn move_new_dir(temp: &Path, target: &Path) -> io::Result<()> {
    match platform::rename_new(temp, target) {
        Err(e) if e.kind() == ErrorKind::Unsupported => {}
        done => return done,
    }
    // An empty directory claims the name and may be replaced by another one.
    fs::create_dir(target)?;
    fs::rename(temp, target).inspect_err(|_| drop(fs::remove_dir(target)))
}

/// Publishes a small file. One with the same content counts as published.
pub(crate) fn write_new(dir: &Path, name: &str, temp: &Path, content: &[u8]) -> Result<()> {
    let target = dir.join(name);
    if holds(&target, content) {
        return Ok(());
    }
    let written = || -> io::Result<()> {
        let mut file = File::create(temp)?;
        file.write_all(content)?;
        file.sync_all()?;
        move_new(temp, &target)
    };
    written().map_err(|e| {
        let _ = fs::remove_file(temp);
        if e.kind() == ErrorKind::AlreadyExists { occupied(name) } else { failed(&e) }
    })
}

/// Whether the file has exactly this content.
pub(crate) fn holds(path: &Path, content: &[u8]) -> bool {
    fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() == content.len() as u64)
        && fs::read(path).is_ok_and(|found| found == content)
}

/// Whether anything has this name, including a dangling link.
pub(crate) fn is_taken(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

/// Makes a rename in `dir` survive a power loss.
pub(crate) fn sync_dir(dir: &Path) -> io::Result<()> {
    // Windows moves with write-through instead and cannot open directories this way.
    if cfg!(unix) { File::open(dir)?.sync_all() } else { Ok(()) }
}

#[cfg(unix)]
mod platform {
    use rustix::{
        fs::{CWD, RenameFlags, renameat_with},
        io::Errno,
    };
    use std::{io, path::Path};

    pub fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
        renameat_with(CWD, from, CWD, to, RenameFlags::NOREPLACE).map_err(|e| {
            // File systems without the flag answer in different ways.
            let unsupported = [Errno::NOTSUP, Errno::OPNOTSUPP, Errno::INVAL, Errno::NOSYS].contains(&e);
            if unsupported { io::ErrorKind::Unsupported.into() } else { e.into() }
        })
    }
}

#[cfg(windows)]
mod platform {
    use std::{io, os::windows::ffi::OsStrExt, path::Path};
    use windows_sys::Win32::Storage::FileSystem::{MOVEFILE_WRITE_THROUGH, MoveFileExW};

    fn wide(path: &Path) -> io::Result<Vec<u16>> {
        // Resolving the directory gives a form without the 260 character limit.
        let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
            return Err(io::ErrorKind::InvalidInput.into());
        };
        Ok(std::fs::canonicalize(dir)?.join(name).as_os_str().encode_wide().chain([0]).collect())
    }

    #[allow(unsafe_code)]
    pub fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
        let (from, to) = (wide(from)?, wide(to)?);
        // SAFETY: both strings end with a zero and outlive the call.
        let moved = unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), MOVEFILE_WRITE_THROUGH) };
        if moved == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_move_never_replaces() {
        let dir = tempfile::tempdir().unwrap();
        let (temp, target) = (dir.path().join("temp"), dir.path().join("take.mp4"));
        fs::write(&temp, "new").unwrap();
        fs::write(&target, "old").unwrap();
        assert_eq!(move_new(&temp, &target).unwrap_err().kind(), ErrorKind::AlreadyExists);
        assert_eq!((fs::read(&temp).unwrap(), fs::read(&target).unwrap()), (b"new".into(), b"old".into()));
        fs::remove_file(&target).unwrap();
        move_new(&temp, &target).unwrap();
        assert!(!temp.exists());
        assert_eq!(fs::read(&target).unwrap(), b"new");
    }

    #[test]
    fn a_directory_never_replaces_either() {
        let dir = tempfile::tempdir().unwrap();
        let (temp, target) = (dir.path().join("temp"), dir.path().join("take.files"));
        for path in [&temp, &target] {
            fs::create_dir(path).unwrap();
            fs::write(path.join("camera.json"), path.file_name().unwrap().to_str().unwrap()).unwrap();
        }
        assert_eq!(move_new_dir(&temp, &target).unwrap_err().kind(), ErrorKind::AlreadyExists);
        assert_eq!(fs::read(target.join("camera.json")).unwrap(), b"take.files");
        fs::remove_dir_all(&target).unwrap();
        move_new_dir(&temp, &target).unwrap();
        assert_eq!(fs::read(target.join("camera.json")).unwrap(), b"temp");
        assert!(!temp.exists());
    }

    #[test]
    fn small_files_are_published_once() {
        let dir = tempfile::tempdir().unwrap();
        let temp = dir.path().join("temp");
        write_new(dir.path(), "a.json", &temp, b"{}").unwrap();
        write_new(dir.path(), "a.json", &temp, b"{}").unwrap();
        let error = write_new(dir.path(), "a.json", &temp, b"[]").unwrap_err();
        assert_eq!(error.code, ErrorCode::DestinationExists);
        assert_eq!(fs::read(dir.path().join("a.json")).unwrap(), b"{}");
        assert!(!temp.exists());
    }
}
