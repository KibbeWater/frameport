//! What this crate needs from the object store and the local installation.

use crate::{Limits, mods, preflight};
use frameport_core::{
    Digest, ErrorCode, Result,
    profile::{AssetFile, ContentSource, ModEntry, PackContent},
};
use std::{
    fs::File,
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

/// Immutable files addressed by digest. Calls may block.
pub trait ObjectStore: Send + Sync {
    /// Copies everything from `data` into the store. Storing the same bytes
    /// again is not an error.
    fn put(&self, data: &mut dyn Read) -> Result<(Digest, u64)>;

    /// The stored file. Callers only read it. Fails if the object is absent.
    fn path(&self, digest: &Digest) -> Result<PathBuf>;
}

/// Content the owner of this machine installed. It never leaves the machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstalledContent {
    /// Fabric mod ID, or the file name for a pack.
    pub id: String,
    pub version: String,
    pub digest: Digest,
    pub size: u64,
    pub path: PathBuf,
}

/// Lists the mods in an installation without changing it. Files that are not
/// readable Fabric mods are skipped.
pub fn scan_installed(mods_dir: &Path, limits: &Limits) -> Result<Vec<InstalledContent>> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(mods_dir)? {
        let path = entry?.path();
        if !path.is_file() || !has_extension(&path, "jar") {
            continue;
        }
        let Ok(metadata) = mods::read_mod(&path, limits) else {
            tracing::debug!("skipping a file in the mods folder that is not a Fabric mod");
            continue;
        };
        let (digest, size) = hash_file(&path)?;
        out.push(InstalledContent { id: metadata.id, version: metadata.version, digest, size, path });
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(out)
}

pub(crate) fn has_extension(path: &Path, wanted: &str) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case(wanted))
}

pub(crate) fn hash_file(path: &Path) -> Result<(Digest, u64)> {
    let mut hasher = blake3::Hasher::new();
    let size = io::copy(&mut File::open(path)?, &mut hasher)?;
    hasher.flush()?;
    Ok((Digest::from_hash(hasher.finalize()), size))
}

/// Finds the file behind a digest.
pub(crate) type Locate<'a> = &'a dyn Fn(&Digest) -> Result<PathBuf>;

/// Looks in the local installation first, then in the store.
pub(crate) fn locate(
    store: &dyn ObjectStore,
    installed: &[InstalledContent],
    digest: &Digest,
) -> Result<PathBuf> {
    match installed.iter().find(|i| i.digest == *digest) {
        Some(found) => Ok(found.path.clone()),
        None => store.path(digest),
    }
}

pub(crate) fn source(content: &PackContent) -> &ContentSource {
    match content {
        PackContent::Zip { asset } => &asset.source,
        PackContent::Folder { source, .. } => source,
    }
}

/// Name of the pack inside `shaderpacks/` or `resourcepacks/`.
pub fn pack_name(content: &PackContent) -> &str {
    match content {
        PackContent::Zip { asset } => &asset.filename,
        PackContent::Folder { name, .. } => name,
    }
}

/// One digest for a whole pack. Used for approvals.
pub fn pack_digest(content: &PackContent) -> Digest {
    match content {
        PackContent::Zip { asset } => asset.digest.clone(),
        PackContent::Folder { files, .. } => {
            let mut sorted: Vec<&AssetFile> = files.iter().collect();
            sorted.sort_by(|a, b| a.path.cmp(&b.path));
            Digest::of(&serde_json::to_vec(&sorted).expect("asset files serialize"))
        }
    }
}

pub(crate) const FLASHBACK_ID: &str = "flashback";

/// Whether every worker has to use its own installed copy of a mod. Flashback's
/// licence does not allow copies, so its stated source does not matter.
pub fn is_worker_provided(m: &ModEntry) -> bool {
    m.id == FLASHBACK_ID || matches!(m.asset.source, ContentSource::WorkerProvided { .. })
}

pub(crate) fn too_large(what: &str, limit: u64) -> frameport_core::Error {
    preflight(ErrorCode::LimitExceeded, format!("{what} is larger than the limit of {} MiB.", limit >> 20))
}
