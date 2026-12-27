//! Turns local files into core types and stored objects.

use crate::{
    Limits,
    archive::{self, Kind, MAX_TEXT_BYTES},
    mods,
    objects::{FLASHBACK_ID, ObjectStore, has_extension, hash_file, too_large},
    preflight, shader,
};
use frameport_core::{
    Digest, Error, ErrorCode, Result,
    api::{ImportKind, ImportResult},
    paths,
    profile::{AssetFile, AssetRef, ContentSource, ModEntry, PackContent},
};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    path::Path,
};

fn invalid(message: impl Into<String>) -> Error {
    preflight(ErrorCode::InvalidInput, message)
}

/// Checks a mod JAR, or a shader or resource pack as a ZIP or folder, and
/// copies it into the store. Nothing is stored if the check fails.
///
/// `source` defaults to a local import labelled with the file name.
pub fn import(
    path: &Path,
    kind: ImportKind,
    source: Option<ContentSource>,
    store: &dyn ObjectStore,
    limits: &Limits,
) -> Result<ImportResult> {
    let filename = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| invalid("Choose a file or folder with a readable name."))?
        .to_owned();
    paths::check_file_name(&filename)?;
    let metadata = path.metadata().map_err(|e| match e.kind() {
        io::ErrorKind::NotFound => {
            preflight(ErrorCode::InputMissing, format!("'{filename}' does not exist."))
        }
        _ => e.into(),
    })?;
    let source = source.unwrap_or_else(|| ContentSource::Local { label: filename.clone() });

    if kind == ImportKind::Mod {
        if !metadata.is_file() || !has_extension(path, "jar") {
            return Err(invalid("Choose a mod's .jar file."));
        }
        let mut found = mods::read_mod(path, limits)?;
        if found.id == FLASHBACK_ID {
            // Only named in the profile, so there is nothing to store.
            let (digest, size) = hash_file(path)?;
            let source = ContentSource::WorkerProvided { label: "Flashback".into() };
            let asset = AssetRef { digest, size, filename, source };
            found.warnings.push(
                "Flashback's licence does not allow copies, so Frameport did not import the file. \
                 Every worker uses its own installed copy of this version."
                    .into(),
            );
            let entry = ModEntry { id: found.id, version: found.version, enabled: true, asset };
            return Ok(ImportResult::Mod { entry, warnings: found.warnings });
        }
        let (asset, found) =
            store_checked(path, filename, source, store, limits, || mods::read_mod(path, limits))?;
        let entry = ModEntry { id: found.id, version: found.version, enabled: true, asset };
        return Ok(ImportResult::Mod { entry, warnings: found.warnings });
    }

    let content = if metadata.is_dir() {
        import_folder(path, filename, kind, source, store, limits)?
    } else {
        if !has_extension(path, "zip") {
            return Err(invalid("Choose a .zip file or a folder."));
        }
        let (asset, ()) = store_checked(path, filename, source, store, limits, || {
            let mut zip = archive::open_zip(path, Kind::Pack, limits)?;
            check_layout(kind, &mut zip.entries.iter().map(|e| e.name.as_str()))?;
            if kind == ImportKind::ResourcePack {
                let text = zip.read("pack.mcmeta", MAX_TEXT_BYTES)?.unwrap_or_default();
                check_mcmeta(&text)?;
            }
            Ok(())
        })?;
        PackContent::Zip { asset }
    };
    if kind == ImportKind::ResourcePack {
        return Ok(ImportResult::Pack { content, options: vec![], presets: vec![], warnings: vec![] });
    }
    let info = shader::read_pack(&content, &|d| store.path(d))?;
    Ok(ImportResult::Pack {
        content,
        options: info.controls(),
        presets: info.presets.iter().map(|p| p.name.clone()).collect(),
        warnings: info.warnings,
    })
}

/// Runs `check` on the file, then stores exactly the bytes that were checked.
fn store_checked<T>(
    path: &Path,
    filename: String,
    source: ContentSource,
    store: &dyn ObjectStore,
    limits: &Limits,
    check: impl FnOnce() -> Result<T>,
) -> Result<(AssetRef, T)> {
    if path.metadata()?.len() > limits.max_file_bytes {
        return Err(too_large(&format!("'{filename}'"), limits.max_file_bytes));
    }
    let before = hash_file(path)?;
    let checked = check()?;
    let stored = store.put(&mut File::open(path)?.take(limits.max_file_bytes + 1))?;
    if stored != before {
        return Err(
            invalid(format!("'{filename}' changed while it was being imported. Try again.")).retryable(true)
        );
    }
    let (digest, size) = stored;
    Ok((AssetRef { digest, size, filename, source }, checked))
}

fn import_folder(
    root: &Path,
    name: String,
    kind: ImportKind,
    source: ContentSource,
    store: &dyn ObjectStore,
    limits: &Limits,
) -> Result<PackContent> {
    let found = archive::walk(root, limits)?;
    check_layout(kind, &mut found.iter().map(|f| f.path.as_str()))?;
    // Check everything first, so a refused folder leaves nothing behind.
    for file in &found {
        let mut head = [0; 4];
        let got = archive::read_head(&mut File::open(&file.source)?, &mut head)?;
        archive::check_data_only(&file.path, &head[..got])?;
        if kind == ImportKind::ResourcePack && file.path == "pack.mcmeta" {
            let mut text = Vec::new();
            File::open(&file.source)?.take(MAX_TEXT_BYTES).read_to_end(&mut text)?;
            check_mcmeta(&text)?;
        }
    }
    let mut files = Vec::with_capacity(found.len());
    for file in found {
        let mut reader = File::open(&file.source)?;
        // The file may have been replaced since the check above.
        let mut head = [0; 4];
        let got = archive::read_head(&mut reader, &mut head)?;
        archive::check_data_only(&file.path, &head[..got])?;
        reader.seek(SeekFrom::Start(0))?;
        let (digest, size) = store.put(&mut reader.take(limits.max_file_bytes + 1))?;
        if size > limits.max_file_bytes {
            return Err(too_large(&format!("'{}'", file.path), limits.max_file_bytes));
        }
        files.push(AssetFile { path: file.path, digest, size });
    }
    Ok(PackContent::Folder { name, files, source })
}

fn check_layout(kind: ImportKind, names: &mut dyn Iterator<Item = &str>) -> Result<()> {
    if kind == ImportKind::Shader {
        return match shader::find_root(names) {
            Some(_) => Ok(()),
            None => Err(invalid("This is not a shader pack. It has no 'shaders' folder.")),
        };
    }
    let mut nested = false;
    for name in names {
        if name == "pack.mcmeta" {
            return Ok(());
        }
        nested |= name.ends_with("/pack.mcmeta");
    }
    Err(invalid(if nested {
        "The resource pack is inside another folder. Import the folder that holds pack.mcmeta."
    } else {
        "This is not a resource pack. It has no pack.mcmeta."
    }))
}

fn check_mcmeta(text: &[u8]) -> Result<()> {
    let text = text.strip_prefix(b"\xef\xbb\xbf").unwrap_or(text);
    serde_json::from_slice::<serde_json::Value>(text)
        .ok()
        .filter(|v| v.get("pack").is_some_and(serde_json::Value::is_object))
        .map(|_| ())
        .ok_or_else(|| invalid("The resource pack's pack.mcmeta is not valid."))
}

/// Difference between two versions of an unpacked folder.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FolderChanges {
    /// New files and files whose content changed. Only these need a transfer.
    pub changed: Vec<AssetFile>,
    /// Paths that no longer exist.
    pub removed: Vec<String>,
}

pub fn folder_changes(before: &[AssetFile], after: &[AssetFile]) -> FolderChanges {
    let index = |files: &[AssetFile]| -> BTreeMap<String, Digest> {
        files.iter().map(|f| (f.path.clone(), f.digest.clone())).collect()
    };
    let (old, new) = (index(before), index(after));
    FolderChanges {
        changed: after.iter().filter(|f| old.get(&f.path) != Some(&f.digest)).cloned().collect(),
        removed: old.into_keys().filter(|p| !new.contains_key(p)).collect(),
    }
}
