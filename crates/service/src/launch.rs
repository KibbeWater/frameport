//! The launch check after an update. The service runs it, because every client
//! starts the same service: the app, the CLI and the Python client.

use crate::{
    blocking,
    service::{NotStarted, RunOptions},
};
use frameport_core::{Error, Result};
use frameport_ipc::Layout;
use frameport_update::{LaunchState, Recovery};
use std::{
    path::Path,
    process::Command,
    time::{Duration, SystemTime},
};

const LOOK_EVERY: Duration = Duration::from_secs(2);

/// Returns a `Recovery` if this start has to confirm an update. The caller
/// holds the instance lock and has not opened the database.
pub(crate) async fn check(home: &Layout, options: &RunOptions) -> Result<Option<Recovery>, NotStarted> {
    let Some(program) = options.program.clone() else { return Ok(None) };
    let (recovery, version) = (Recovery::new(home.home().to_owned()), options.version.clone());
    let found = {
        let recovery = recovery.clone();
        blocking(move || recovery.on_start(&version, &program)).await?
    };
    match found {
        LaunchState::Normal => Ok(None),
        LaunchState::Trial { from, attempt } => {
            tracing::info!(%from, attempt, "first start of a new version");
            Ok(Some(recovery))
        }
        LaunchState::NotInstalled { version } => {
            tracing::warn!(%version, "the update was not installed completely and was undone");
            Ok(None)
        }
        LaunchState::Restored { failed, restored, .. } => {
            tracing::error!(%failed, %restored, "the update did not work and was rolled back");
            Err(NotStarted::StartAgain)
        }
    }
}

/// Returns once another file is at `program`, because someone installed another
/// version by hand. The updater stops the service first, so it never gets here.
pub(crate) async fn replaced(program: &Path) {
    let started_from = fingerprint(program);
    let mut before = started_from;
    loop {
        tokio::time::sleep(LOOK_EVERY).await;
        let now = fingerprint(program);
        // Twice the same: the new file is not still being written.
        if now.is_some() && now != started_from && now == before {
            return;
        }
        before = now;
    }
}

fn fingerprint(program: &Path) -> Option<(u64, u64, SystemTime)> {
    let file = std::fs::metadata(program).ok()?;
    #[cfg(unix)]
    let id = std::os::unix::fs::MetadataExt::ino(&file);
    #[cfg(windows)]
    let id = 0;
    Some((id, file.len(), file.modified().ok()?))
}

/// Continues as the program that is now installed at `program`, with the same
/// arguments.
pub(crate) async fn again(home: &Layout, program: Option<&Path>) -> Result<()> {
    let program = program.ok_or_else(|| Error::internal("The service does not know its own file."))?;
    let mut command = Command::new(program);
    command.args(std::env::args_os().skip(1));
    hand_over(home, command).await.map_err(|error| {
        tracing::error!(kind = %error.kind(), "the installed version did not start");
        Error::internal("The installed version of Frameport could not be started. Start it again.")
    })
}

/// Keeps the process ID, so a client that waits for this process notices nothing.
#[cfg(unix)]
async fn hand_over(_: &Layout, mut command: Command) -> std::io::Result<()> {
    Err(std::os::unix::process::CommandExt::exec(&mut command))
}

/// Returns when the new process answers, or with its failure. A client that
/// started this one must not see a moment without a service.
#[cfg(windows)]
async fn hand_over(home: &Layout, mut command: Command) -> std::io::Result<()> {
    use std::{os::windows::process::CommandExt, process::Stdio, time::Duration};
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).creation_flags(CREATE_NO_WINDOW);
    let mut child = command.spawn()?;
    while frameport_ipc::Client::connect(home).await.is_err() {
        if child.try_wait()?.is_some() {
            return Err(std::io::ErrorKind::NotConnected.into());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Ok(())
}
