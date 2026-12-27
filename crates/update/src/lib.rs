//! Automatic updates with signed metadata (TUF) and a pinned trust root.
//!
//! The order is always the same: [`Updater::check`], [`Updater::prepare`],
//! [`Updater::apply`], a restart, then [`Recovery::on_start`] and
//! [`Recovery::confirm`] in the new version. `docs/updates.md` describes the
//! trust model.

mod config;
mod download;
mod feed;
mod install;
mod state;
mod transport;
mod tree;
mod verify;

pub use config::{Config, Feed, locate_installation};
pub use download::Progress;
pub use feed::Release;
pub use install::{LaunchState, Recovery};
pub use state::Deferral;
pub use verify::{PlatformVerifier, SystemVerifier};

use async_trait::async_trait;
use frameport_core::{Error, ErrorCode, Result, Stage, Timestamp, api::UpdateChannel};
use install::{Method, in_workspace};
use semver::Version;
use serde::Serialize;
use state::State;
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
};
use tokio::{process::Command, sync::Mutex, task::spawn_blocking};
use transport::Http;

/// Work that an update must not interrupt.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Activity {
    pub renders: u32,
    pub transfers: u32,
    pub pending_deliveries: u32,
}

/// Keeps new work from starting for as long as it exists.
pub type IdlePermit = Box<dyn Send>;

#[async_trait]
pub trait IdleGate: Send + Sync {
    /// Succeeds only when nothing in [`Activity`] is pending. From then until
    /// the permit is dropped, the service must not start any.
    async fn try_idle(&self) -> Result<std::result::Result<IdlePermit, Activity>>;
}

/// Copies the service's state before the installation changes.
#[async_trait]
pub trait StateBackup: Send + Sync {
    /// Writes files into the empty folder `into`. A rollback puts each one at
    /// the same relative path in the data directory. SQLite databases must be
    /// written as one consistent file, for example with `VACUUM INTO`.
    async fn back_up(&self, into: &Path) -> Result<()>;
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum CheckOutcome {
    /// This build has no trust root or update address. Nothing was contacted.
    NotConfigured,
    /// The server could not be reached. Not an error to show.
    Offline,
    UpToDate,
    Available {
        release: Box<Release>,
        /// Set when the update must not proceed on its own. The user can still
        /// ask for it.
        hold: Option<Hold>,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum Hold {
    Deferred {
        until: Timestamp,
    },
    /// This version was rolled back here because it did not start.
    FailedLaunch,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Status {
    pub configured: bool,
    pub current_version: Version,
    pub last_check: Option<Timestamp>,
    pub deferral: Option<Deferral>,
    pub failed_version: Option<Version>,
}

/// A downloaded, verified release that is ready to install.
#[derive(Debug)]
pub struct InstallPlan {
    release: Release,
    /// Unpacked `.app` bundle on macOS, installer on Windows.
    payload: PathBuf,
}

impl InstallPlan {
    pub fn release(&self) -> &Release {
        &self.release
    }
}

pub enum ApplyOutcome {
    /// Nothing changed. Try the same plan again later.
    Busy(Activity),
    Applied(Applied),
}

/// The new version is in place or its installer is running. Exit soon, and
/// keep `permit` until then.
pub struct Applied {
    pub permit: IdlePermit,
    /// Program to start after this process exits. `None` when the installer
    /// does it.
    pub relaunch: Option<PathBuf>,
}

pub struct Updater {
    config: Config,
    http: Http,
    verifier: Arc<dyn PlatformVerifier>,
    /// Serializes every change below `updates/`.
    lock: Mutex<()>,
}

impl Updater {
    pub fn new(config: Config, verifier: Arc<dyn PlatformVerifier>) -> Result<Self> {
        let http = Http::new(config.feed.as_ref().is_none_or(Feed::https_only))?;
        Ok(Self { config, http, verifier, lock: Mutex::new(()) })
    }

    pub async fn status(&self) -> Result<Status> {
        let _guard = self.lock.lock().await;
        let state = State::load(&self.config.updates_dir())?;
        Ok(Status {
            configured: self.config.feed.is_some(),
            current_version: self.config.current_version.clone(),
            last_check: state.last_check,
            deferral: state.deferral,
            failed_version: state.failed,
        })
    }

    /// Fetches and verifies the signed metadata. Refused metadata is an
    /// `UPDATE_REJECTED` error.
    pub async fn check(&self, channel: UpdateChannel) -> Result<CheckOutcome> {
        let _guard = self.lock.lock().await;
        if self.config.feed.is_none() {
            return Ok(CheckOutcome::NotConfigured);
        }
        let updates = self.config.updates_dir();
        let mut state = State::load(&updates)?;
        let loaded = feed::load(&self.config, &self.http, &mut state).await;
        if matches!(loaded, Ok(None)) {
            return Ok(CheckOutcome::Offline);
        }
        state.last_check = Some(Timestamp::now());
        let selected = match loaded {
            Ok(Some(repository)) => feed::select(&self.config, &repository, channel, &mut state),
            Ok(None) => Ok(None),
            Err(e) => Err(e),
        };
        state.save(&updates)?;

        Ok(match selected? {
            None => CheckOutcome::UpToDate,
            Some(release) => {
                let hold = hold(&state, &release.version);
                CheckOutcome::Available { release: Box::new(release), hold }
            }
        })
    }

    /// Holds back `version` until the given time. A newer release is offered
    /// regardless.
    pub async fn defer(&self, version: Version, until: Timestamp) -> Result<()> {
        if until.unix_millis().is_none() {
            return Err(Error::invalid("The time to wait for is not a valid RFC 3339 timestamp."));
        }
        let _guard = self.lock.lock().await;
        let updates = self.config.updates_dir();
        let mut state = State::load(&updates)?;
        state.deferral = Some(Deferral { version, until });
        state.save(&updates)
    }

    /// Downloads, verifies and unpacks a release. Runs next to active work.
    /// After `TRANSFER_INTERRUPTED`, call it again to continue the download.
    pub async fn prepare(&self, release: &Release, progress: Progress<'_>) -> Result<InstallPlan> {
        let _guard = self.lock.lock().await;
        self.installation()?;
        release.check_fresh()?;
        let updates = self.config.updates_dir();
        let file = download::download(&self.http, &updates.join("downloads"), release, progress)
            .await
            .map_err(|e| staged(e, Stage::Transfer))?;
        let payload = match self.config.os.as_str() {
            "macos" => {
                unpack_bundle(&file, updates.join("staged")).await.map_err(|e| staged(e, Stage::Prepare))?
            }
            "windows" => file,
            _ => {
                return Err(Error::new(
                    ErrorCode::UnsupportedSetting,
                    Stage::Prepare,
                    "Automatic updates are not available on this operating system.",
                ));
            }
        };
        self.verifier.verify(&payload).await?;
        Ok(InstallPlan { release: release.clone(), payload })
    }

    /// Installs `plan` if `gate` reports that nothing is running.
    pub async fn apply(
        &self,
        plan: &InstallPlan,
        gate: &dyn IdleGate,
        state: &dyn StateBackup,
    ) -> Result<ApplyOutcome> {
        let _guard = self.lock.lock().await;
        let install_path = self.installation()?.to_owned();
        plan.release.check_fresh()?;
        let permit = match gate.try_idle().await? {
            Ok(permit) => permit,
            Err(activity) => return Ok(ApplyOutcome::Busy(activity)),
        };
        let relaunch = if self.config.os == "macos" {
            self.swap_bundle(plan, &install_path, state).await.map(|()| Some(install_path))
        } else {
            self.run_installer(plan, &install_path, state).await.map(|()| None)
        }
        .map_err(|e| staged(e, Stage::Publish))?;
        Ok(ApplyOutcome::Applied(Applied { permit, relaunch }))
    }

    fn installation(&self) -> Result<&Path> {
        self.config.install_path.as_deref().ok_or_else(|| {
            Error::new(
                ErrorCode::InvalidState,
                Stage::Preflight,
                "This copy of Frameport was not installed from a release, so it cannot update itself.",
            )
        })
    }

    async fn swap_bundle(
        &self,
        plan: &InstallPlan,
        install_path: &Path,
        state: &dyn StateBackup,
    ) -> Result<()> {
        // Beside the installation, because a swap only works within one volume.
        let workspace = install_path
            .parent()
            .ok_or_else(|| Error::internal("The installation folder has no parent."))?
            .join(".frameport-update");
        let recovery = Recovery::new(self.config.data_dir.clone());
        let mut record = recovery.begin(
            self.config.current_version.clone(),
            plan.release.version.clone(),
            install_path.to_owned(),
            Method::Swap { workspace: workspace.clone(), new_bundle: None },
        )?;
        let result = async {
            state.back_up(&recovery.state_backup()).await?;
            let bundle = in_workspace(&workspace, install_path)?;
            let (source, target) = (plan.payload.clone(), bundle.clone());
            blocking(move || {
                tree::remove(&workspace)?;
                std::fs::create_dir(&workspace).map_err(|e| not_writable(&e))?;
                tree::copy(&source, &target)
            })
            .await?;
            // The exact copy that goes live, since the first check was earlier.
            self.verifier.verify(&bundle).await?;
            record.method = Method::Swap {
                workspace: bundle.parent().unwrap_or(&bundle).to_owned(),
                new_bundle: tree::identity(&bundle)?,
            };
            recovery.save(&record)?;
            tree::exchange(&bundle, install_path)
        }
        .await;
        settle(&recovery, record, result)
    }

    async fn run_installer(
        &self,
        plan: &InstallPlan,
        install_path: &Path,
        state: &dyn StateBackup,
    ) -> Result<()> {
        let recovery = Recovery::new(self.config.data_dir.clone());
        let backup = recovery.install_backup();
        let mut record = recovery.begin(
            self.config.current_version.clone(),
            plan.release.version.clone(),
            install_path.to_owned(),
            Method::Installer { backup: backup.clone(), setup: plan.payload.clone(), ready: false },
        )?;
        let result = async {
            state.back_up(&recovery.state_backup()).await?;
            let (source, target) = (install_path.to_owned(), backup.clone());
            blocking(move || tree::copy(&source, &target)).await?;

            // Held until the installer runs, so the checked file cannot change.
            let _held = open_unchangeable(&plan.payload)?;
            if !download::matches(&plan.payload, &plan.release).await? {
                return Err(feed::rejected("The downloaded update changed on disk. Check for updates again."));
            }
            self.verifier.verify(&plan.payload).await?;
            record.method = Method::Installer { backup, setup: plan.payload.clone(), ready: true };
            recovery.save(&record)?;
            Command::new(&plan.payload)
                .args(&self.config.installer_args)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|e| {
                    tracing::warn!(error = %e, "installer did not start");
                    Error::new(
                        ErrorCode::PermissionDenied,
                        Stage::Publish,
                        "Windows did not start the update installer. Install the new version from the download page.",
                    )
                })?;
            Ok(())
        }
        .await;
        settle(&recovery, record, result)
    }
}

fn not_writable(e: &std::io::Error) -> Error {
    use std::io::ErrorKind as K;
    match e.kind() {
        K::PermissionDenied | K::ReadOnlyFilesystem => Error::new(
            ErrorCode::PermissionDenied,
            Stage::Publish,
            "Frameport may not change the folder it is installed in. Move it to Applications, then try again.",
        ),
        kind => std::io::Error::from(kind).into(),
    }
}

/// Closes the record if nothing was installed.
fn settle(recovery: &Recovery, record: install::Record, result: Result<()>) -> Result<()> {
    if result.is_err() {
        recovery.finish(record)?;
    }
    result
}

fn hold(state: &State, version: &Version) -> Option<Hold> {
    if state.failed.as_ref() == Some(version) {
        return Some(Hold::FailedLaunch);
    }
    let deferral = state.deferral.as_ref().filter(|d| d.version == *version)?;
    (deferral.until.unix_millis()? > Timestamp::now().unix_millis()?)
        .then(|| Hold::Deferred { until: deferral.until.clone() })
}

/// Gives plain I/O errors the stage they happened in.
fn staged(e: Error, stage: Stage) -> Error {
    match (e.code, e.stage) {
        (_, Stage::Request) => e.at(stage),
        _ => e,
    }
}

async fn blocking<T: Send + 'static>(work: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    spawn_blocking(work).await.map_err(|_| Error::internal("An update step stopped unexpectedly."))?
}

/// Unpacks the archive and returns the single `.app` inside.
async fn unpack_bundle(archive: &Path, into: PathBuf) -> Result<PathBuf> {
    let folder = into.clone();
    blocking(move || {
        tree::remove(&folder)?;
        Ok(std::fs::create_dir_all(&folder)?)
    })
    .await?;
    // `ditto` keeps the links and attributes that the code signature covers.
    let output = Command::new("/usr/bin/ditto")
        .args(["-x", "-k"])
        .args([archive, &into])
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output()
        .await?;
    if !output.status.success() {
        return Err(Error::new(
            ErrorCode::Internal,
            Stage::Prepare,
            "The update could not be unpacked. Check the free disk space and try again.",
        ));
    }
    let mut bundles = std::fs::read_dir(&into)?
        .filter_map(|entry| Some(entry.ok()?.path()))
        .filter(|path| path.extension().is_some_and(|e| e == "app"));
    match (bundles.next(), bundles.next()) {
        (Some(bundle), None) => Ok(bundle),
        _ => Err(feed::rejected("The update does not contain exactly one application.")),
    }
}

#[cfg(windows)]
fn open_unchangeable(path: &Path) -> Result<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_SHARE_READ: u32 = 1;
    Ok(std::fs::OpenOptions::new().read(true).share_mode(FILE_SHARE_READ).open(path)?)
}

#[cfg(not(windows))]
fn open_unchangeable(path: &Path) -> Result<std::fs::File> {
    Ok(std::fs::File::open(path)?)
}
