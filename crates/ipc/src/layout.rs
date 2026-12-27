use crate::{io_error, platform};
use frameport_core::{Digest, Error, Result};
use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
};

/// Overrides the platform's data directory.
pub const HOME_ENV: &str = "FRAMEPORT_HOME";

/// Paths inside the data directory, as listed in `docs/architecture.md`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Layout {
    home: PathBuf,
}

impl Layout {
    /// Uses `FRAMEPORT_HOME`, or the platform default when it is not set.
    pub fn resolve() -> Result<Self> {
        Self::from_env(std::env::var_os(HOME_ENV).as_deref())
    }

    fn from_env(home: Option<&OsStr>) -> Result<Self> {
        match home {
            // Falling back here could point a test at the user's real data.
            Some(home) if home.is_empty() => {
                Err(Error::invalid("FRAMEPORT_HOME is empty. Set it to a directory or unset it."))
            }
            Some(home) => Self::at(home),
            None => directories::ProjectDirs::from("", "", "Frameport")
                .map(|dirs| Self { home: dirs.data_local_dir().to_owned() })
                .ok_or_else(|| {
                    Error::invalid("No home directory was found for this user. Set FRAMEPORT_HOME.")
                }),
        }
    }

    pub fn at(home: impl AsRef<Path>) -> Result<Self> {
        let home = std::path::absolute(home)
            .map_err(|e| io_error("The data directory path could not be resolved", &e))?;
        Ok(Self { home })
    }

    /// Creates every directory. On Unix each one is limited to the current
    /// user. On Windows they inherit the parent's access rules.
    pub fn create(&self) -> Result<()> {
        let dirs = [
            self.home.clone(),
            self.objects(),
            self.staging(),
            self.instances(),
            self.jobs(),
            self.run(),
            self.logs(),
        ];
        for dir in &dirs {
            platform::create_private_dir(dir)
                .map_err(|e| io_error("The Frameport data directory could not be prepared", &e))?;
        }
        Ok(())
    }

    pub fn home(&self) -> &Path {
        &self.home
    }
    pub fn state_db(&self) -> PathBuf {
        self.home.join("state.sqlite")
    }
    pub fn objects(&self) -> PathBuf {
        self.home.join("objects")
    }
    pub fn staging(&self) -> PathBuf {
        self.home.join("staging")
    }
    pub fn instances(&self) -> PathBuf {
        self.home.join("instances")
    }
    pub fn jobs(&self) -> PathBuf {
        self.home.join("jobs")
    }
    pub fn run(&self) -> PathBuf {
        self.home.join("run")
    }
    pub fn logs(&self) -> PathBuf {
        self.home.join("logs")
    }

    pub(crate) fn service_lock(&self) -> PathBuf {
        self.run().join("service.lock")
    }
    /// Held by a client while it starts the service.
    pub(crate) fn start_lock(&self) -> PathBuf {
        self.run().join("start.lock")
    }

    /// Socket path or pipe name for clients in other languages. Ask again for
    /// each connection, because it can change when the directory is created.
    pub fn endpoint(&self) -> PathBuf {
        // Different spellings of one directory must lead to one endpoint.
        let home = std::fs::canonicalize(&self.home).unwrap_or_else(|_| self.home.clone());
        let key = Digest::of(home.as_os_str().as_encoded_bytes());
        platform::endpoint(&home, &key.hex()[..32])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn environment_overrides_the_default() {
        let layout = Layout::from_env(Some(OsStr::new("/data/frameport"))).unwrap();
        assert!(layout.home().is_absolute());
        assert!(layout.state_db().ends_with("frameport/state.sqlite"));
        assert!(Layout::from_env(Some(OsStr::new(""))).is_err());
        assert!(Layout::from_env(None).unwrap().home().is_absolute());
    }

    #[cfg(unix)]
    #[test]
    fn directories_are_private_even_if_they_existed() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("nested/home");
        std::fs::create_dir_all(home.join("logs")).unwrap();
        std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o755)).unwrap();
        let layout = Layout::at(&home).unwrap();
        layout.create().unwrap();
        layout.create().unwrap();
        for dir in [home, layout.logs(), layout.run(), layout.jobs(), layout.objects()] {
            assert_eq!(std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o700);
        }
    }

    #[cfg(unix)]
    #[test]
    fn spellings_of_one_home_share_an_endpoint() {
        let tmp = tempfile::tempdir().unwrap();
        // Long enough to need the short socket directory.
        let real = tmp.path().join("x".repeat(100));
        std::fs::create_dir(&real).unwrap();
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let a = Layout::at(&real).unwrap().endpoint();
        assert_eq!(a, Layout::at(&link).unwrap().endpoint());
        assert!(a.as_os_str().len() < 100);
    }
}
