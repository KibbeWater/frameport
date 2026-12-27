//! Starts the app hidden when the user signs in.

use auto_launch::{AutoLaunchBuilder, MacOSLaunchMode, WindowsEnableMode};
use frameport_core::{Error, Result};
use std::path::Path;

/// Uses a launch agent on macOS, because the newer login item API cannot pass
/// `--background` to the app.
pub fn set(app: &Path, enabled: bool) -> Result<()> {
    let failed = |error: auto_launch::Error| {
        tracing::warn!(%error, "login item");
        Error::internal(
            "Starting at sign-in could not be changed. Check the login items in the system settings.",
        )
    };
    let path = app.to_str().ok_or_else(|| Error::internal("The app is in a folder with an unusual name."))?;
    let item = AutoLaunchBuilder::new()
        .set_app_name("Frameport")
        .set_app_path(path)
        .set_macos_launch_mode(MacOSLaunchMode::LaunchAgent)
        .set_windows_enable_mode(WindowsEnableMode::CurrentUser)
        .set_args(&["--background"])
        .build()
        .map_err(failed)?;
    // Enabling again also repairs the path after the app was moved.
    if enabled {
        item.enable().map_err(failed)
    } else if item.is_enabled().map_err(failed)? {
        item.disable().map_err(failed)
    } else {
        Ok(())
    }
}
