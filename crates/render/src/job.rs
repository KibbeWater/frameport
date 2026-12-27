//! Pieces both renderers need while running one attempt.

use frameport_core::{
    Error, ErrorCode, Result, Stage,
    traits::{RenderEvent, RenderRequest},
};
use std::path::{Path, PathBuf};
use tokio::sync::{mpsc, watch};

/// Removes the output unless the render succeeded, also when it is dropped.
pub struct OutputGuard(Option<PathBuf>);

impl OutputGuard {
    /// Refuses to touch a file that is already there.
    pub fn new(output: &Path) -> Result<Self> {
        if output.symlink_metadata().is_ok() {
            return Err(Error::new(
                ErrorCode::DestinationExists,
                Stage::Prepare,
                "The attempt's output file already exists.",
            ));
        }
        Ok(Self(Some(output.to_owned())))
    }

    pub fn keep(mut self) {
        self.0 = None;
    }
}

impl Drop for OutputGuard {
    fn drop(&mut self) {
        if let Some(path) = &self.0 {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Resolves when cancellation is requested. A dropped sender never cancels.
pub async fn cancelled(cancel: &mut watch::Receiver<bool>) {
    if cancel.wait_for(|c| *c).await.is_err() {
        std::future::pending::<()>().await;
    }
}

pub fn cancelled_error() -> Error {
    Error::new(ErrorCode::Cancelled, Stage::Render, "The render was cancelled.")
}

/// A receiver that went away does not stop a render.
pub async fn emit(events: &mpsc::Sender<RenderEvent>, event: RenderEvent) {
    let _ = events.send(event).await;
}

/// Checks that hold for every renderer before any work starts.
pub fn check_request(request: &RenderRequest, known_extensions: &[(&str, u32)]) -> Result<()> {
    for (name, path) in &request.inputs {
        if !path.exists() {
            return Err(Error::new(
                ErrorCode::InputMissing,
                Stage::Prepare,
                format!("The input '{name}' is not staged on this worker."),
            ));
        }
    }
    for (name, extension) in &request.offer.manifest.extensions {
        let newest = known_extensions.iter().find(|(known, _)| known == name).map_or(0, |(_, v)| *v);
        if extension.required && extension.version > newest {
            return Err(Error::new(
                ErrorCode::UnsupportedExtension,
                Stage::Prepare,
                format!("This renderer does not support the required extension '{name}'."),
            )
            .versions(extension.version.to_string(), newest.to_string()));
        }
    }
    Ok(())
}
