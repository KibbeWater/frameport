//! Puts a verified release in place and undoes it if it does not start.
//!
//! `updates/install.json` records an installation from before the first change
//! until the new version confirms that it works. Every step can be repeated,
//! so a crash at any point is resolved by the next start.

use crate::{
    config::updates_dir,
    state::{State, read_json, write_json},
    tree,
};
use frameport_core::{Error, ErrorCode, Result, Stage};
use semver::Version;
use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

/// Starts a new version gets before the previous one comes back.
const MAX_ATTEMPTS: u32 = 2;

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Record {
    pub from: Version,
    pub to: Version,
    pub install_path: PathBuf,
    pub method: Method,
    phase: Phase,
    attempts: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Phase {
    Installing,
    Restoring,
    /// Only leftovers remain to be deleted.
    Done,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum Method {
    /// The bundle trades places with `workspace/<bundle name>`.
    Swap {
        workspace: PathBuf,
        /// Identity of the new bundle. Whichever path has it holds the new
        /// version, so the swap needs no record of its own.
        new_bundle: Option<u64>,
    },
    /// `setup` overwrites the files after `backup` is complete.
    Installer { backup: PathBuf, setup: PathBuf, ready: bool },
}

/// What the process found when it started.
#[derive(Clone, Debug, PartialEq)]
pub enum LaunchState {
    Normal,
    /// First starts of a new version. Call [`Recovery::confirm`] once it
    /// works, before it accepts any new job.
    Trial {
        from: Version,
        attempt: u32,
    },
    /// The previous version and its state are back. Exit now and start the
    /// program at `relaunch`.
    Restored {
        failed: Version,
        restored: Version,
        relaunch: PathBuf,
    },
    /// The update stopped before the new version was in place.
    NotInstalled {
        version: Version,
    },
}

/// Launch check and rollback. Needs only the data directory, so it can run
/// before anything opens the database. One process at a time may use it.
#[derive(Clone, Debug)]
pub struct Recovery {
    data_dir: PathBuf,
}

impl Recovery {
    pub fn new(data_dir: PathBuf) -> Self {
        Self { data_dir }
    }

    fn record_path(&self) -> PathBuf {
        updates_dir(&self.data_dir).join("install.json")
    }

    fn rollback_dir(&self) -> PathBuf {
        updates_dir(&self.data_dir).join("rollback")
    }

    pub(crate) fn state_backup(&self) -> PathBuf {
        self.rollback_dir().join("state")
    }

    pub(crate) fn install_backup(&self) -> PathBuf {
        self.rollback_dir().join("installation")
    }

    fn load(&self) -> Result<Option<Record>> {
        read_json(&self.record_path())
    }

    pub(crate) fn save(&self, record: &Record) -> Result<()> {
        write_json(&self.record_path(), record)
    }

    /// Opens a new record. Refuses while another update awaits its check.
    pub(crate) fn begin(
        &self,
        from: Version,
        to: Version,
        install_path: PathBuf,
        method: Method,
    ) -> Result<Record> {
        if let Some(earlier) = self.load()? {
            if earlier.phase != Phase::Done {
                return Err(Error::new(
                    ErrorCode::InvalidState,
                    Stage::Publish,
                    "The previous update has not finished its launch check. Restart Frameport first.",
                ));
            }
            self.clean(&earlier)?;
        }
        tree::remove(&self.rollback_dir())?;
        fs::create_dir_all(self.state_backup())?;
        let record = Record { from, to, install_path, method, phase: Phase::Installing, attempts: 0 };
        self.save(&record)?;
        Ok(record)
    }

    /// Call first on every start of the service, before opening its database.
    /// `program` is its own file. A copy from another place, such as a
    /// development build, says nothing about the update and leaves it alone.
    pub fn on_start(&self, running: &Version, program: &Path) -> Result<LaunchState> {
        let Some(mut record) = self.load()?.filter(|r| r.is_about(program)) else {
            return Ok(LaunchState::Normal);
        };
        match record.phase {
            Phase::Done => {
                self.clean_or_warn(&record);
                Ok(LaunchState::Normal)
            }
            Phase::Restoring => self.undo(record),
            Phase::Installing if !record.is_new_version_installed(running)? => {
                // The installer may have stopped after some of the files.
                if let Method::Installer { backup, setup, ready: true } = &record.method
                    && *running == record.from
                {
                    if tree::is_running(setup) {
                        return Err(Error::new(
                            ErrorCode::InvalidState,
                            Stage::Preflight,
                            "An update is being installed. Try again in a minute.",
                        )
                        .retryable(true));
                    }
                    tree::mirror(backup, &record.install_path)?;
                }
                let version = record.to.clone();
                self.finish(record)?;
                Ok(LaunchState::NotInstalled { version })
            }
            Phase::Installing if record.attempts >= MAX_ATTEMPTS => self.undo(record),
            Phase::Installing => {
                record.attempts += 1;
                self.save(&record)?;
                Ok(LaunchState::Trial { from: record.from, attempt: record.attempts })
            }
        }
    }

    /// Accepts the new version and deletes the backups.
    pub fn confirm(&self) -> Result<()> {
        match self.load()? {
            Some(record) if record.phase == Phase::Installing => {
                let updates = updates_dir(&self.data_dir);
                let mut state = State::load(&updates)?;
                // It failed before, but the user tried it again.
                if state.failed.take_if(|v| *v == record.to).is_some() {
                    state.save(&updates)?;
                }
                self.finish(record)
            }
            _ => Ok(()),
        }
    }

    /// Whether the version that `program` belongs to still has to confirm.
    pub fn is_unconfirmed(&self, program: &Path) -> Result<bool> {
        Ok(self.load()?.is_some_and(|r| r.phase != Phase::Done && r.is_about(program)))
    }

    /// Whether `version` was the last one to be rolled back here.
    pub fn has_failed(&self, version: &Version) -> Result<bool> {
        Ok(State::load(&updates_dir(&self.data_dir))?.failed.as_ref() == Some(version))
    }

    /// Brings back the previous version and state at once. Use it when the new
    /// service does not even reach [`on_start`](Self::on_start).
    pub fn restore(&self) -> Result<LaunchState> {
        match self.load()? {
            Some(record) if record.phase != Phase::Done => self.undo(record),
            _ => Ok(LaunchState::Normal),
        }
    }

    fn undo(&self, mut record: Record) -> Result<LaunchState> {
        record.phase = Phase::Restoring;
        self.save(&record)?;

        match &record.method {
            Method::Swap { workspace, new_bundle } => {
                if new_bundle.is_some() && tree::identity(&record.install_path)? == *new_bundle {
                    tree::exchange(&record.install_path, &in_workspace(workspace, &record.install_path)?)?;
                }
            }
            Method::Installer { backup, ready, .. } => {
                if *ready {
                    tree::mirror(backup, &record.install_path)?;
                }
            }
        }
        self.restore_state(&self.state_backup(), &self.data_dir)?;

        let updates = updates_dir(&self.data_dir);
        let mut state = State::load(&updates)?;
        state.failed = Some(record.to.clone());
        state.save(&updates)?;

        let restored = LaunchState::Restored {
            failed: record.to.clone(),
            restored: record.from.clone(),
            relaunch: record.install_path.clone(),
        };
        self.finish(record)?;
        Ok(restored)
    }

    fn restore_state(&self, from: &Path, to: &Path) -> Result<()> {
        fs::create_dir_all(to)?;
        for entry in fs::read_dir(from)? {
            let entry = entry?;
            let target = to.join(entry.file_name());
            if entry.file_type()?.is_dir() {
                self.restore_state(&entry.path(), &target)?;
                continue;
            }
            // SQLite would replay the newer version's journal into the backup.
            for journal in ["-wal", "-shm", "-journal"] {
                tree::remove(&tree::with_suffix(&target, journal))?;
            }
            tree::replace(&entry.path(), &target)?;
        }
        Ok(())
    }

    /// The outcome is settled here. Deleting leftovers may fail and is tried
    /// again on the next start.
    pub(crate) fn finish(&self, mut record: Record) -> Result<()> {
        record.phase = Phase::Done;
        self.save(&record)?;
        self.clean_or_warn(&record);
        Ok(())
    }

    fn clean_or_warn(&self, record: &Record) {
        if let Err(error) = self.clean(record) {
            tracing::warn!(kind = %error.kind(), "could not remove old update files yet");
        }
    }

    fn clean(&self, record: &Record) -> io::Result<()> {
        match &record.method {
            Method::Swap { workspace, .. } => tree::remove(workspace)?,
            Method::Installer { .. } if record.install_path.exists() => {
                tree::remove_set_aside(&record.install_path)?;
            }
            Method::Installer { .. } => {}
        }
        tree::remove(&self.rollback_dir())?;
        tree::remove(&self.record_path())
    }
}

impl Record {
    /// Whether `program` is a file of the updated installation.
    fn is_about(&self, program: &Path) -> bool {
        let real = |path: &Path| fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
        real(program).starts_with(real(&self.install_path))
    }

    fn is_new_version_installed(&self, running: &Version) -> Result<bool> {
        Ok(match &self.method {
            Method::Swap { new_bundle, .. } => {
                new_bundle.is_some() && tree::identity(&self.install_path)? == *new_bundle
            }
            Method::Installer { ready, .. } => *ready && *running == self.to,
        })
    }
}

/// Where the bundle's counterpart waits, on the same volume.
pub(crate) fn in_workspace(workspace: &Path, install_path: &Path) -> Result<PathBuf> {
    let name =
        install_path.file_name().ok_or_else(|| Error::internal("The installation folder has no name."))?;
    Ok(workspace.join(name))
}
