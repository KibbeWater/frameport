//! Builds the isolated game directory for a revision.
//!
//! ```text
//! instances/
//!   active.json          names the active directory and the one before it
//!   <digest>-<random>/   one complete game directory
//!   .staging-<random>/   an unfinished one, ignored and later removed
//! ```
//!
//! Replacing `active.json` is the only step that changes what is active. A
//! failure before it leaves the previous revision in place.

use crate::{
    Limits,
    archive::{self, Kind},
    diff::{installed_mod, own_mods},
    euphoria::{self, Effect, Patch},
    mods,
    objects::{InstalledContent, ObjectStore, hash_file, is_worker_provided, locate, pack_name, source},
    settings::{BaseConfig, instance_files},
    shader,
    validate::check_structure,
};
use frameport_core::{
    Digest, Error, ErrorCode, Result, Stage, paths,
    profile::{ContentSource, PackContent, ProfileRevision, ProfileSpec},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
};

const POINTER: &str = "active.json";
const STAGING: &str = ".staging-";

pub struct Activation<'a> {
    pub revision: &'a ProfileRevision,
    /// Directory that holds this worker's instances.
    pub instances: &'a Path,
    pub store: &'a dyn ObjectStore,
    /// Content from the user's own installation. Only ever read.
    pub installed: &'a [InstalledContent],
    pub base: &'a BaseConfig,
    pub limits: &'a Limits,
    /// Checks permissions and approvals as they are now. Called before staging
    /// and again right before the switch, so a revocation in between counts.
    pub authorize: &'a dyn Fn(&ProfileSpec) -> Result<()>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActiveInstance {
    pub revision: Digest,
    /// Isolated game directory. Minecraft may write to it.
    pub dir: PathBuf,
    /// Things that may look different from what the profile asks for.
    pub warnings: Vec<String>,
}

#[derive(Serialize, Deserialize)]
struct Pointer {
    revision: Digest,
    instance: String,
    previous: Option<String>,
    warnings: Vec<String>,
}

/// One file to copy into the instance.
struct Copy {
    /// `/`-separated path in the game directory.
    to: String,
    from: PathBuf,
    digest: Digest,
}

/// Makes `revision` the active one and returns its game directory. If it is
/// already active and intact, the existing directory is kept.
///
/// Only one activation or `prune` may run at a time per `instances` directory.
pub fn activate(request: &Activation) -> Result<ActiveInstance> {
    run(request).map_err(|e| {
        let code = match e.code {
            ErrorCode::Internal | ErrorCode::NotFound => ErrorCode::ActivationFailed,
            code => code,
        };
        Error { code, ..e }.at(Stage::Prepare)
    })
}

fn run(request: &Activation) -> Result<ActiveInstance> {
    let Activation { revision, instances, store, installed, limits, .. } = *request;
    let spec = &revision.spec;
    if spec.digest() != revision.digest {
        return Err(failed(ErrorCode::DigestMismatch, "The revision does not match its digest."));
    }
    // The revision may come from another device.
    check_structure(spec)?;
    (request.authorize)(spec)?;

    let find = |digest: &Digest| {
        locate(store, installed, digest).map_err(|e| Error {
            message: "The shader pack is not complete on this worker. Sync the profile again.".into(),
            ..e
        })
    };
    let patch = match (euphoria::patcher(spec), &spec.shader) {
        (Some(patcher), Some(selection)) => {
            let jar = euphoria::locate_jar(patcher, installed, &find)?;
            match euphoria::effect(Some(&jar), &selection.content, &find)? {
                Effect::Patches(patch) => Some(patch),
                Effect::None | Effect::Unrelated => None,
            }
        }
        _ => None,
    };
    let patch = patch.as_deref();

    let copies = plan(spec, patch, store, installed)?;
    let current = read_pointer(instances);
    if let Some(current) = current.as_ref().filter(|c| c.revision == revision.digest) {
        let dir = instances.join(&current.instance);
        if is_intact(&dir, &copies) {
            return Ok(ActiveInstance {
                revision: current.revision.clone(),
                dir,
                warnings: current.warnings.clone(),
            });
        }
    }

    fs::create_dir_all(instances)?;
    let staging = tempfile::Builder::new().prefix(STAGING).tempdir_in(instances)?;
    for copy in &copies {
        stage(copy, staging.path())?;
    }
    let mut warnings = check_content(spec, patch, staging.path(), limits)?;
    let shader_values = match spec.shader.as_ref().filter(|s| s.enabled) {
        Some(selection) => {
            let info = match patch {
                Some(patch) => patch.read(&selection.content, &find)?,
                None => shader::read_pack(&selection.content, &find)?,
            };
            let (values, problems) = info.resolve(selection.preset.as_deref(), &selection.options);
            if let Some(problem) = problems.into_iter().next() {
                return Err(problem);
            }
            values
        }
        None => BTreeMap::new(),
    };
    let (files, notes) = instance_files(spec, request.base, patch.map(|p| &p.names), &shader_values)?;
    warnings.extend(notes);
    for (path, text) in &files {
        fs::write(reserve(staging.path(), path)?, text)?;
    }

    (request.authorize)(spec)?;
    let suffix = staging.path().file_name().and_then(|n| n.to_str()).and_then(|n| n.strip_prefix(STAGING));
    let name = format!("{}-{}", &revision.digest.hex()[..16], suffix.unwrap_or("0"));
    let dir = instances.join(&name);
    fs::rename(staging.path(), &dir)?;
    // The directory has moved, so there is nothing left to clean up.
    let _ = staging.keep();

    let previous = current.map(|c| c.instance).filter(|p| instances.join(p).is_dir());
    let pointer = Pointer { revision: revision.digest.clone(), instance: name, previous, warnings };
    if let Err(e) = write_pointer(instances, &pointer) {
        let _ = fs::remove_dir_all(&dir);
        return Err(e);
    }
    Ok(ActiveInstance { revision: pointer.revision, dir, warnings: pointer.warnings })
}

fn failed(code: ErrorCode, message: impl Into<String>) -> Error {
    Error::new(code, Stage::Prepare, message)
}

fn plan(
    spec: &ProfileSpec,
    patch: Option<&Patch>,
    store: &dyn ObjectStore,
    installed: &[InstalledContent],
) -> Result<Vec<Copy>> {
    let find = |digest: &Digest, label: &str| {
        locate(store, installed, digest).map_err(|e| Error {
            message: format!("'{label}' is not on this worker. Sync the profile again."),
            ..e
        })
    };
    let mut out = Vec::new();
    for m in spec.mods.iter().filter(|m| m.enabled) {
        let to = format!("mods/{}", m.asset.filename);
        out.push(if is_worker_provided(m) {
            let found = installed_mod(m, installed)?;
            Copy { to, from: found.path.clone(), digest: found.digest.clone() }
        } else {
            Copy { to, from: find(&m.asset.digest, &m.id)?, digest: m.asset.digest.clone() }
        });
    }
    for own in own_mods(spec, installed) {
        let own = own?;
        let to = format!("mods/worker-{}.jar", own.id);
        out.push(Copy { to, from: own.path.clone(), digest: own.digest.clone() });
    }
    for (folder, name, content) in enabled_packs(spec, patch) {
        // Content nobody approved, so the store does not count: a device may
        // have sent it there under another permission.
        let find = |digest: &Digest, label: &str| {
            if !matches!(source(content), ContentSource::WorkerProvided { .. }) {
                return find(digest, label);
            }
            let own = installed.iter().find(|i| i.digest == *digest).map(|i| i.path.clone());
            own.ok_or_else(|| {
                failed(ErrorCode::DependencyMissing, format!("Install the pack '{name}' on the worker."))
            })
        };
        match content {
            PackContent::Zip { asset } => out.push(Copy {
                to: format!("{folder}/{name}"),
                from: find(&asset.digest, name)?,
                digest: asset.digest.clone(),
            }),
            PackContent::Folder { files, .. } => {
                for file in files {
                    out.push(Copy {
                        to: format!("{folder}/{name}/{}", file.path),
                        from: find(&file.digest, &file.path)?,
                        digest: file.digest.clone(),
                    });
                }
            }
        }
    }
    Ok(out)
}

/// Folder and name in the instance for each pack.
fn enabled_packs<'a>(
    spec: &'a ProfileSpec,
    patch: Option<&'a Patch>,
) -> impl Iterator<Item = (&'static str, &'a str, &'a PackContent)> {
    let shader_name = move |c: &'a PackContent| patch.map_or(pack_name(c), |p| &p.names.original);
    let shader = spec.shader.iter().filter(|s| s.enabled);
    let shader = shader.map(move |s| ("shaderpacks", shader_name(&s.content), &s.content));
    let resources = spec.resource_packs.iter().filter(|p| p.enabled);
    let resources = resources.map(|p| ("resourcepacks", pack_name(&p.content), &p.content));
    shader.chain(resources)
}

/// The path is already checked, so joining it cannot leave `root`.
fn target(root: &Path, relative: &str) -> PathBuf {
    relative.split('/').fold(root.to_owned(), |path, part| path.join(part))
}

/// Path for a new file, with its folder created. Two names that turn out to be
/// the same on this file system fail here.
fn reserve(root: &Path, relative: &str) -> Result<PathBuf> {
    let path = target(root, relative);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    if path.symlink_metadata().is_ok() {
        return Err(failed(ErrorCode::UnsafePath, format!("'{relative}' conflicts with another file name.")));
    }
    Ok(path)
}

/// Always a separate copy, never a link: Minecraft may write to its instance.
/// `fs::copy` shares blocks where the file system supports it.
fn stage(copy: &Copy, root: &Path) -> Result<()> {
    let path = reserve(root, &copy.to)?;
    fs::copy(&copy.from, &path)?;
    make_writable(&path)?;
    if hash_file(&path)?.0 != copy.digest {
        return Err(failed(
            ErrorCode::DigestMismatch,
            format!("'{}' is damaged on this worker. Sync the profile again.", copy.to),
        ));
    }
    Ok(())
}

/// Stored objects are read-only and `fs::copy` keeps that.
fn make_writable(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o644))?;
    }
    #[cfg(not(unix))]
    {
        let mut permissions = path.metadata()?.permissions();
        // The lint is about Unix, where this would grant access to everyone.
        #[allow(clippy::permissions_set_readonly_false)]
        permissions.set_readonly(false);
        fs::set_permissions(path, permissions)?;
    }
    Ok(())
}

/// Another device chose this content. Check what it is instead of trusting its
/// label, which is what the owner of this worker saw when approving it.
fn check_content(
    spec: &ProfileSpec,
    patch: Option<&Patch>,
    root: &Path,
    limits: &Limits,
) -> Result<Vec<String>> {
    let mut warnings = Vec::new();
    for m in spec.mods.iter().filter(|m| m.enabled) {
        let found = mods::read_mod(&target(root, &format!("mods/{}", m.asset.filename)), limits)?;
        if found.id != m.id || found.version != m.version {
            return Err(failed(
                ErrorCode::ProfileMismatch,
                format!("The JAR sent as {} is a different mod.", m.id),
            )
            .versions(format!("{} {}", m.id, m.version), format!("{} {}", found.id, found.version)));
        }
        warnings.extend(found.warnings);
    }
    for (folder, name, content) in enabled_packs(spec, patch) {
        let path = target(root, &format!("{folder}/{name}"));
        match content {
            PackContent::Zip { .. } => {
                archive::open_zip(&path, Kind::Pack, limits)?;
            }
            PackContent::Folder { .. } => {
                for file in archive::walk(&path, limits)? {
                    let mut head = [0; 4];
                    let got = archive::read_head(&mut File::open(&file.source)?, &mut head)?;
                    archive::check_data_only(&file.path, &head[..got])?;
                }
            }
        }
    }
    Ok(warnings)
}

/// Whether an existing instance still holds exactly the revision's content.
/// Files Minecraft adds elsewhere, such as logs and caches, are fine.
fn is_intact(dir: &Path, copies: &[Copy]) -> bool {
    let same = |c: &Copy| {
        let path = target(dir, &c.to);
        path.symlink_metadata().is_ok_and(|m| m.is_file())
            && hash_file(&path).is_ok_and(|(d, _)| d == c.digest)
    };
    let expected: BTreeSet<&str> = copies.iter().filter_map(|c| c.to.strip_prefix("mods/")).collect();
    let mods = match fs::read_dir(dir.join("mods")) {
        Ok(entries) => entries.flatten().map(|e| e.file_name()).collect(),
        Err(_) => Vec::new(),
    };
    dir.is_dir()
        && mods.iter().all(|n| n.to_str().is_some_and(|n| expected.contains(n)))
        && copies.iter().all(same)
}

fn read_pointer(instances: &Path) -> Option<Pointer> {
    let mut text = String::new();
    File::open(instances.join(POINTER)).ok()?.take(1 << 20).read_to_string(&mut text).ok()?;
    let pointer: Pointer = serde_json::from_str(&text).ok()?;
    let names = std::iter::once(&pointer.instance).chain(&pointer.previous);
    names.into_iter().all(|n| paths::check_file_name(n).is_ok()).then_some(pointer)
}

fn write_pointer(instances: &Path, pointer: &Pointer) -> Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(instances)?;
    file.write_all(&serde_json::to_vec_pretty(pointer).expect("pointer serializes"))?;
    file.as_file().sync_all()?;
    file.persist(instances.join(POINTER)).map_err(|e| Error::from(e.error))?;
    Ok(())
}

/// The instance activated last, if it still exists.
pub fn active(instances: &Path) -> Option<ActiveInstance> {
    let pointer = read_pointer(instances)?;
    let dir = instances.join(&pointer.instance);
    dir.is_dir().then_some(ActiveInstance { revision: pointer.revision, dir, warnings: pointer.warnings })
}

/// Deletes unfinished and old instances. Keeps the active one, the one before
/// it and everything in `in_use`.
pub fn prune(instances: &Path, in_use: &[&Path]) -> Result<()> {
    let entries = match fs::read_dir(instances) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    // Without a readable pointer there is no telling what is still needed.
    let Some(pointer) = read_pointer(instances) else { return Ok(()) };
    let keep: Vec<PathBuf> = std::iter::once(&pointer.instance)
        .chain(&pointer.previous)
        .map(|name| instances.join(name))
        .chain(in_use.iter().map(|p| p.to_path_buf()))
        .collect();
    for entry in entries {
        let entry = entry?;
        if entry.file_type()?.is_dir() && !keep.contains(&entry.path()) {
            fs::remove_dir_all(entry.path())?;
        }
    }
    Ok(())
}
