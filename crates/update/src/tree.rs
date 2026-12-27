//! File tree operations behind installation and recovery.

#[cfg(not(unix))]
use frameport_core::Error;
use frameport_core::Result;
use std::{ffi::OsString, fs, io, path::Path};

/// Suffix of files that a running program still holds open. Windows can
/// rename such a file but not delete it.
const SET_ASIDE: &str = ".frameport-old";

pub(crate) fn remove(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
        Ok(meta) if meta.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
    }
}

/// Copies files, folders, permissions and symbolic links.
pub(crate) fn copy(from: &Path, to: &Path) -> Result<()> {
    let meta = fs::symlink_metadata(from)?;
    if meta.is_symlink() {
        return copy_link(from, to);
    }
    if !meta.is_dir() {
        fs::copy(from, to)?;
        return Ok(());
    }
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        copy(&entry.path(), &to.join(entry.file_name()))?;
    }
    fs::set_permissions(to, meta.permissions())?;
    Ok(())
}

#[cfg(unix)]
fn copy_link(from: &Path, to: &Path) -> Result<()> {
    Ok(std::os::unix::fs::symlink(fs::read_link(from)?, to)?)
}

#[cfg(not(unix))]
fn copy_link(_: &Path, _: &Path) -> Result<()> {
    Err(Error::internal("The installation contains a symbolic link, which cannot be backed up."))
}

/// Swaps two folders in one step, so `a` exists at every moment.
#[cfg(unix)]
pub(crate) fn exchange(a: &Path, b: &Path) -> Result<()> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};
    renameat_with(CWD, a, CWD, b, RenameFlags::EXCHANGE).map_err(|e| io::Error::from(e).into())
}

#[cfg(not(unix))]
pub(crate) fn exchange(_: &Path, _: &Path) -> Result<()> {
    Err(Error::internal("Folders cannot be swapped in one step on this system."))
}

/// Identifies a folder across renames. `None` if it does not exist.
#[cfg(unix)]
pub(crate) fn identity(path: &Path) -> Result<Option<u64>> {
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(Some(std::os::unix::fs::MetadataExt::ino(&meta))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

#[cfg(not(unix))]
pub(crate) fn identity(_: &Path) -> Result<Option<u64>> {
    Ok(None)
}

/// Whether a process runs from `program`. Windows does not open such a file
/// for writing. Elsewhere nothing is installed by another program.
#[cfg(windows)]
pub(crate) fn is_running(program: &Path) -> bool {
    const ERROR_SHARING_VIOLATION: i32 = 32;
    let opened = fs::OpenOptions::new().write(true).open(program);
    opened.is_err_and(|e| e.raw_os_error() == Some(ERROR_SHARING_VIOLATION))
}

#[cfg(not(windows))]
pub(crate) fn is_running(_: &Path) -> bool {
    false
}

/// Makes `to` contain exactly the files of `from`, even while a program in
/// `to` is running. Safe to repeat after a crash.
pub(crate) fn mirror(from: &Path, to: &Path) -> Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(to)? {
        let entry = entry?;
        if !is_set_aside(&entry.file_name()) && !fs::exists(from.join(entry.file_name()))? {
            set_aside(&entry.path())?;
        }
    }
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let (source, target) = (entry.path(), to.join(entry.file_name()));
        if entry.file_type()?.is_dir() {
            if target.is_file() {
                set_aside(&target)?;
            }
            mirror(&source, &target)?;
        } else if !same_content(&source, &target)? {
            if fs::exists(&target)? {
                set_aside(&target)?;
            }
            replace(&source, &target)?;
        }
    }
    Ok(())
}

/// Copies next to the target first, so the target is never half written.
pub(crate) fn replace(from: &Path, to: &Path) -> Result<()> {
    let temporary = with_suffix(to, ".frameport-new");
    remove(&temporary)?;
    let mut file = fs::File::create(&temporary)?;
    io::copy(&mut fs::File::open(from)?, &mut file)?;
    file.sync_all()?;
    drop(file);
    fs::set_permissions(&temporary, fs::metadata(from)?.permissions())?;
    fs::rename(&temporary, to)?;
    Ok(())
}

pub(crate) fn with_suffix(path: &Path, suffix: &str) -> std::path::PathBuf {
    let mut name = OsString::from(path);
    name.push(suffix);
    name.into()
}

fn is_set_aside(name: &std::ffi::OsStr) -> bool {
    name.to_string_lossy().ends_with(SET_ASIDE)
}

fn set_aside(path: &Path) -> Result<()> {
    if remove(path).is_ok() {
        return Ok(());
    }
    let aside = with_suffix(path, SET_ASIDE);
    remove(&aside)?;
    fs::rename(path, aside)?;
    Ok(())
}

/// Deletes what `mirror` had to leave behind.
pub(crate) fn remove_set_aside(dir: &Path) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if is_set_aside(&entry.file_name()) {
            remove(&entry.path())?;
        } else if entry.file_type()?.is_dir() {
            remove_set_aside(&entry.path())?;
        }
    }
    Ok(())
}

fn same_content(a: &Path, b: &Path) -> Result<bool> {
    let size = |p: &Path| fs::metadata(p).ok().filter(fs::Metadata::is_file).map(|m| m.len());
    if size(a).is_none() || size(a) != size(b) {
        return Ok(false);
    }
    Ok(fs::read(a)? == fs::read(b)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mirror_restores_changed_missing_and_extra_files() {
        let dir = tempfile::tempdir().unwrap();
        let (from, to) = (dir.path().join("from"), dir.path().join("to"));
        fs::create_dir_all(from.join("lib")).unwrap();
        fs::write(from.join("app.exe"), "old").unwrap();
        fs::write(from.join("lib/a.dll"), "a1").unwrap();
        fs::write(from.join("same.txt"), "same").unwrap();
        fs::create_dir_all(to.join("extra")).unwrap();
        fs::write(to.join("app.exe"), "new").unwrap();
        fs::write(to.join("same.txt"), "same").unwrap();
        fs::write(to.join("lib"), "a file where a folder belongs").unwrap();
        fs::write(to.join("extra/b.dll"), "b").unwrap();
        fs::write(to.join("held.exe.frameport-old"), "held").unwrap();

        for _ in 0..2 {
            mirror(&from, &to).unwrap();
            assert_eq!(fs::read_to_string(to.join("app.exe")).unwrap(), "old");
            assert_eq!(fs::read_to_string(to.join("lib/a.dll")).unwrap(), "a1");
            assert!(!to.join("extra").exists());
        }
        remove_set_aside(&to).unwrap();
        assert_eq!(fs::read_dir(&to).unwrap().count(), 3);
    }
}
