//! Private directory of one attempt.
//!
//! ```text
//! jobs/w-<hash>-<attempt>/
//!   inputs/<n>/<name>   writable copies, deleted once rendered
//!   work/               scratch space for the renderer
//!   output.mp4          kept until the controller acknowledges it
//!   rendered.json       written after the renderer finished the file
//! jobs/quarantine/      the last few videos that failed their check
//! ```

use crate::ledger::Key;
use frameport_core::{
    Digest, Error, ErrorCode, Result, Stage,
    job::{InputRef, Timing},
};
use frameport_store::Objects;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashSet},
    fs::{self, File},
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
};

const PREFIX: &str = "w-";
const QUARANTINE: &str = "quarantine";
/// Enough to diagnose a problem without filling the disk.
const QUARANTINED_FILES: usize = 3;

/// What the renderer said about a finished file. A crash during validation
/// must not lose it, or the export would have to run again.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Rendered {
    pub renderer_version: String,
    pub encoder: String,
    pub substitutions: Vec<String>,
    #[serde(default)]
    pub frames: Option<u64>,
    pub timing: Timing,
}

#[derive(Clone, Debug)]
pub struct JobDir {
    root: PathBuf,
    name: String,
}

fn prepare_error(e: std::io::Error) -> Error {
    Error::from(e).at(Stage::Prepare)
}

impl JobDir {
    /// The job ID comes from another device, so only its hash names a folder.
    pub fn new(jobs: &Path, (job, attempt): &Key) -> Self {
        let name = format!("{PREFIX}{}-{attempt}", &Digest::of(job.as_str().as_bytes()).hex()[..32]);
        Self { root: jobs.to_owned(), name }
    }

    pub fn path(&self) -> PathBuf {
        self.root.join(&self.name)
    }
    pub fn work(&self) -> PathBuf {
        self.path().join("work")
    }
    pub fn output(&self) -> PathBuf {
        self.path().join("output.mp4")
    }

    /// Starts empty and copies every input. Each copy is hashed, because a
    /// damaged object would only show up as a strange render.
    pub fn stage(
        &self,
        inputs: &BTreeMap<String, InputRef>,
        objects: &Objects,
    ) -> Result<BTreeMap<String, PathBuf>> {
        self.remove().map_err(prepare_error)?;
        create_private(&self.path()).map_err(prepare_error)?;
        fs::create_dir(self.work()).map_err(prepare_error)?;
        let mut out = BTreeMap::new();
        for (index, (name, input)) in inputs.iter().enumerate() {
            let dir = self.path().join("inputs").join(index.to_string());
            fs::create_dir_all(&dir).map_err(prepare_error)?;
            let path = dir.join(&input.filename);
            fs::copy(objects.path(&input.digest)?, &path).map_err(prepare_error)?;
            make_writable(&path).map_err(prepare_error)?;
            let mut hasher = blake3::Hasher::new();
            hasher.update_reader(File::open(&path).map_err(prepare_error)?).map_err(prepare_error)?;
            if Digest::from_hash(hasher.finalize()) != input.digest {
                // Sets a damaged object aside, so the controller sends it again.
                objects.verify(&input.digest)?;
                return Err(Error::new(
                    ErrorCode::DigestMismatch,
                    Stage::Prepare,
                    format!("The copy of the input '{name}' is damaged."),
                ));
            }
            out.insert(name.clone(), path);
        }
        Ok(out)
    }

    /// The video reaches the disk before the note that vouches for it.
    pub fn save_rendered(&self, rendered: &Rendered) -> std::io::Result<()> {
        // Windows only flushes handles that are open for writing.
        fs::OpenOptions::new().write(true).open(self.output())?.sync_all()?;
        let temp = self.path().join("rendered.tmp");
        let mut file = File::create(&temp)?;
        file.write_all(&serde_json::to_vec(rendered)?)?;
        file.sync_all()?;
        fs::rename(temp, self.path().join("rendered.json"))
    }

    pub fn rendered(&self) -> Option<Rendered> {
        serde_json::from_slice(&fs::read(self.path().join("rendered.json")).ok()?).ok()
    }

    /// Keeps only the result.
    pub fn trim(&self) {
        for dir in [self.path().join("inputs"), self.work()] {
            warn(ignore_missing(fs::remove_dir_all(dir)));
        }
    }

    pub fn remove(&self) -> std::io::Result<()> {
        ignore_missing(fs::remove_dir_all(self.path()))
    }

    /// Leftovers are removed on the next start.
    pub fn discard(&self) {
        warn(self.remove());
    }

    /// Moves a bad video out of reach. Nothing ever offers it as a result.
    pub fn quarantine(&self) {
        let dir = self.root.join(QUARANTINE);
        let kept = create_private(&dir)
            .and_then(|()| ignore_missing(fs::rename(self.output(), dir.join(format!("{}.mp4", self.name)))))
            .and_then(|()| {
                let mut files = fs::read_dir(&dir)?
                    .map(|e| e.and_then(|e| Ok((e.metadata()?.modified()?, e.path()))))
                    .collect::<std::io::Result<Vec<_>>>()?;
                files.sort();
                let excess = files.len().saturating_sub(QUARANTINED_FILES);
                files.iter().take(excess).try_for_each(|(_, path)| fs::remove_file(path))
            });
        warn(kept);
    }

    /// Deletes directories of attempts that are not in `keep`.
    pub fn remove_others(jobs: &Path, keep: &[JobDir]) -> Result<()> {
        let keep: HashSet<&str> = keep.iter().map(|d| d.name.as_str()).collect();
        for entry in fs::read_dir(jobs)? {
            let entry = entry?;
            let name = entry.file_name();
            if name.to_str().is_some_and(|n| n.starts_with(PREFIX) && !keep.contains(n)) {
                warn(fs::remove_dir_all(entry.path()));
            }
        }
        Ok(())
    }
}

fn warn(result: std::io::Result<()>) {
    if let Err(e) = result {
        tracing::warn!(kind = %e.kind(), "could not clean up a job directory");
    }
}

fn ignore_missing(result: std::io::Result<()>) -> std::io::Result<()> {
    result.or_else(|e| if e.kind() == ErrorKind::NotFound { Ok(()) } else { Err(e) })
}

pub fn create_private(dir: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dir)?;
    #[cfg(unix)]
    fs::set_permissions(dir, std::os::unix::fs::PermissionsExt::from_mode(0o700))?;
    Ok(())
}

/// `fs::copy` keeps the permissions of the stored object.
fn make_writable(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    return fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o600));
    #[cfg(not(unix))]
    {
        let mut permissions = path.metadata()?.permissions();
        // The lint is about Unix, where this would grant access to everyone.
        #[allow(clippy::permissions_set_readonly_false)]
        permissions.set_readonly(false);
        fs::set_permissions(path, permissions)
    }
}
