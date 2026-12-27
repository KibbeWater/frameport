//! Reproducible Minecraft environments.
//!
//! Everything here is blocking except the Modrinth client. Call the rest from
//! `tokio::task::spawn_blocking`.
//!
//! - [`import`] turns a JAR, ZIP or folder into core types and stored objects.
//! - [`shader`] finds the options and presets a shader pack offers.
//! - [`euphoria`] knows what a pack offers after that mod has patched it.
//! - [`validate`] checks a profile before it is saved or sent.
//! - [`diff()`] compares a revision with what a worker has.
//! - [`activate()`] builds the isolated game directory for a revision.
//! - [`modrinth`] is the optional catalog client.

pub mod activate;
pub mod archive;
pub mod diff;
pub mod euphoria;
pub mod import;
pub mod modrinth;
pub mod mods;
pub mod objects;
pub mod presets;
pub mod properties;
pub mod scene;
pub mod settings;
pub mod shader;
pub mod validate;
pub mod version;

pub use activate::{Activation, ActiveInstance, activate, active, prune};
pub use archive::Limits;
pub use diff::{WorkerState, check_authorized, diff, transferable_assets};
pub use import::{FolderChanges, folder_changes, import};
pub use objects::{InstalledContent, ObjectStore, scan_installed};
pub use presets::{Starter, starter};
pub use scene::check_scene;
pub use validate::{Facts, check_structure, validate};

use frameport_core::{Error, ErrorCode, Stage};

/// Version of the profile format this crate reads and writes.
pub const PROFILE_SCHEMA_VERSION: u32 = 1;

fn preflight(code: ErrorCode, message: impl Into<String>) -> Error {
    Error::new(code, Stage::Preflight, message)
}
