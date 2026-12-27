//! Reads mod versions from the JARs in a `mods` folder.

use serde::Deserialize;
use std::{fs::File, io::Read, path::Path};

/// Metadata files are small. This stops a hostile archive from filling memory.
const MAX_METADATA: u64 = 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct InstalledMod {
    pub id: String,
    pub version: String,
}

/// Looks for an enabled mod. Unreadable files are skipped, as Fabric does.
pub fn find_mod(mods_dir: &Path, id: &str) -> Option<InstalledMod> {
    std::fs::read_dir(mods_dir)
        .ok()?
        .filter_map(|entry| Some(entry.ok()?.path()))
        .filter(|path| path.extension().is_some_and(|e| e == "jar"))
        .filter_map(|path| read(&path))
        .find(|m| m.id == id)
}

fn read(jar: &Path) -> Option<InstalledMod> {
    let mut archive = zip::ZipArchive::new(File::open(jar).ok()?).ok()?;
    let mut bytes = Vec::new();
    archive.by_name("fabric.mod.json").ok()?.take(MAX_METADATA).read_to_end(&mut bytes).ok()?;
    // Fabric accepts raw line breaks inside strings. Strict JSON does not.
    bytes.iter_mut().filter(|b| **b < b' ').for_each(|b| *b = b' ');
    serde_json::from_slice(&bytes).ok()
}

/// Compares versions without build metadata, so `1.11.7` equals `1.11.7+mc26.3`.
pub fn same_version(a: &str, b: &str) -> bool {
    let core = |v: &str| v.split('+').next().unwrap_or(v).to_owned();
    core(a) == core(b)
}
