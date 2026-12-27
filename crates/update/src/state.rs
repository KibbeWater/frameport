//! What the updater remembers between runs.

use frameport_core::{Error, ErrorCode, Result, Stage, Timestamp, api::UpdateChannel};
use semver::Version;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{fs, io::Write, path::Path};

const FILE: &str = "state.json";

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct State {
    /// Last time the update server answered.
    pub last_check: Option<Timestamp>,
    pub deferral: Option<Deferral>,
    /// Newest release each channel has offered. Older offers are refused.
    pub highest_stable: Option<Version>,
    pub highest_beta: Option<Version>,
    pub metadata: MetadataFloor,
    /// Release that failed its launch check on this machine.
    pub failed: Option<Version>,
}

/// The user asked not to hear about `version` before `until`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Deferral {
    pub version: Version,
    pub until: Timestamp,
}

/// Lowest metadata versions this installation still accepts.
///
/// `tough` keeps its own record, but it starts every run from the pinned root
/// and drops that record whenever the online keys differ from the pinned ones.
/// After a key rotation that would be on every check.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct MetadataFloor {
    pub root: u64,
    pub timestamp: u64,
    pub snapshot: u64,
    pub targets: u64,
    /// Key IDs of the timestamp and snapshot roles. New keys reset the other
    /// floors, which is how a repository recovers from inflated versions.
    pub online_keys: Vec<String>,
    /// Key IDs of the targets role. New keys clear the highest releases, which
    /// a stolen key could have raised out of reach.
    pub targets_keys: Vec<String>,
}

impl MetadataFloor {
    pub fn accepts(&self, new: &Self) -> bool {
        new.root >= self.root
            && (new.online_keys != self.online_keys
                || (new.timestamp >= self.timestamp
                    && new.snapshot >= self.snapshot
                    && new.targets >= self.targets))
    }
}

impl State {
    pub fn load(updates_dir: &Path) -> Result<Self> {
        Ok(read_json(&updates_dir.join(FILE))?.unwrap_or_default())
    }

    pub fn save(&self, updates_dir: &Path) -> Result<()> {
        write_json(&updates_dir.join(FILE), self)
    }

    pub fn accept(&mut self, metadata: MetadataFloor) {
        if metadata.targets_keys != self.metadata.targets_keys {
            self.highest_stable = None;
            self.highest_beta = None;
        }
        self.metadata = metadata;
    }

    pub fn highest_mut(&mut self, channel: UpdateChannel) -> &mut Option<Version> {
        match channel {
            UpdateChannel::Stable => &mut self.highest_stable,
            UpdateChannel::Beta => &mut self.highest_beta,
        }
    }
}

pub(crate) fn read_json<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    serde_json::from_slice(&bytes).map(Some).map_err(|_| {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        Error::new(
            ErrorCode::InvalidState,
            Stage::Preflight,
            format!("The update record '{name}' is damaged. Reinstall Frameport from the download page."),
        )
    })
}

/// Replaces the file in one step, so a crash leaves the old or the new record.
pub(crate) fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let temporary = path.with_extension("tmp");
    let bytes = serde_json::to_vec_pretty(value).map_err(|e| Error::internal(e.to_string()))?;
    let mut file = fs::File::create(&temporary)?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    drop(file);
    fs::rename(&temporary, path)?;
    Ok(())
}
