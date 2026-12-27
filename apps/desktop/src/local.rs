//! The few things only this app needs to remember. Everything else belongs to
//! the service.

use crate::profile_edit::ShaderControls;
use frameport_core::{Error, Result};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fs, io, path::PathBuf};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LocalState {
    pub onboarded: bool,
    /// By the digest of the pack, see `profile_edit::pack_key`.
    pub shader_controls: BTreeMap<String, ShaderControls>,
}

/// Where it is kept.
#[derive(Clone, Debug)]
pub enum LocalFile {
    At(PathBuf),
    /// Demo mode starts with this and leaves no trace.
    Fixed(LocalState),
}

impl LocalFile {
    /// Starts over if the file is missing or damaged. Nothing in it is
    /// needed to render.
    pub fn load(&self) -> LocalState {
        let path = match self {
            Self::At(path) => path,
            Self::Fixed(state) => return state.clone(),
        };
        let read = fs::read(path).and_then(|b| serde_json::from_slice(&b).map_err(io::Error::from));
        read.unwrap_or_else(|error| {
            if error.kind() != io::ErrorKind::NotFound {
                tracing::warn!(kind = ?error.kind(), "the app's own settings could not be read");
            }
            LocalState::default()
        })
    }

    pub fn save(&self, state: &LocalState) -> Result<()> {
        let Self::At(path) = self else { return Ok(()) };
        let temporary = path.with_extension("json.new");
        let bytes = serde_json::to_vec_pretty(state).expect("local state serializes");
        fs::write(&temporary, bytes).and_then(|()| fs::rename(&temporary, path)).map_err(|_| {
            Error::internal("The app could not save its own settings. Check the free disk space.")
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_and_starts_over_when_damaged() {
        let dir = tempfile::tempdir().unwrap();
        let file = LocalFile::At(dir.path().join("desktop.json"));
        assert_eq!(file.load(), LocalState::default());
        let state = LocalState { onboarded: true, ..Default::default() };
        file.save(&state).unwrap();
        assert_eq!(file.load(), state);
        fs::write(dir.path().join("desktop.json"), "{").unwrap();
        assert_eq!(file.load(), LocalState::default());
        assert!(LocalFile::At(dir.path().join("missing/desktop.json")).save(&state).is_err());
    }
}
