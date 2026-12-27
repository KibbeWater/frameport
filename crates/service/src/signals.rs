//! Requests from the system or the terminal to end the process.

use std::io;

/// Returns when the process was asked to stop.
#[cfg(unix)]
pub(crate) async fn stop_requested() -> io::Result<()> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut hangup = signal(SignalKind::hangup())?;
    tokio::select! {
        _ = terminate.recv() => {}
        _ = interrupt.recv() => {}
        _ = hangup.recv() => {}
    }
    Ok(())
}

/// Returns when the process was asked to stop. Windows allows a few seconds
/// after the console closes or the user signs out.
#[cfg(windows)]
pub(crate) async fn stop_requested() -> io::Result<()> {
    use tokio::signal::windows;
    let mut interrupt = windows::ctrl_c()?;
    let mut interrupted = windows::ctrl_break()?;
    let mut close = windows::ctrl_close()?;
    let mut sign_out = windows::ctrl_logoff()?;
    let mut shutdown = windows::ctrl_shutdown()?;
    tokio::select! {
        _ = interrupt.recv() => {}
        _ = interrupted.recv() => {}
        _ = close.recv() => {}
        _ = sign_out.recv() => {}
        _ = shutdown.recv() => {}
    }
    Ok(())
}
