//! Private directory of one attempt.
//!
//! ```text
//! jobs/w-<hash>-<attempt>/
//!   inputs/<n>/<name>   writable copies, deleted once rendered
//!   work/               scratch space for the renderer
//!   output.mp4 or .mov  kept until the controller acknowledges it
//!   files/              what the shot delivers besides the video, kept as well
//!   rendered.json       written after the renderer finished the file
//! jobs/quarantine/      the last few videos that failed their check
//! ```

use crate::ledger::Key;
use frameport_core::{
    Digest, Error, ErrorCode, Result, Stage,
    job::{Applied, ExtraFile, InputRef, JobOffer, MAX_EXTRA_BYTES, MAX_EXTRA_FILES, Timing, Usage},
    manifest::OutputFormat,
    scene::{self, SceneReport},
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
    #[serde(default)]
    pub applied: Option<Applied>,
    #[serde(default)]
    pub scene: Option<SceneReport>,
    #[serde(default)]
    pub files: Vec<ExtraFile>,
    pub timing: Timing,
    #[serde(default)]
    pub usage: Option<Usage>,
}

#[derive(Clone, Debug)]
pub struct JobDir {
    root: PathBuf,
    name: String,
    format: OutputFormat,
}

fn prepare_error(e: std::io::Error) -> Error {
    Error::from(e).at(Stage::Prepare)
}

impl JobDir {
    pub fn of(jobs: &Path, offer: &JobOffer) -> Self {
        let key = (offer.job_id.clone(), offer.attempt);
        Self { format: offer.manifest.output.format, ..Self::to_clean(jobs, &key) }
    }

    /// Only for deleting. The offer says what the video is called.
    /// The job ID comes from another device, so only its hash names a folder.
    pub fn to_clean(jobs: &Path, (job, attempt): &Key) -> Self {
        let name = format!("{PREFIX}{}-{attempt}", &Digest::of(job.as_str().as_bytes()).hex()[..32]);
        Self { root: jobs.to_owned(), name, format: OutputFormat::Mp4 }
    }

    pub fn path(&self) -> PathBuf {
        self.root.join(&self.name)
    }
    pub fn work(&self) -> PathBuf {
        self.path().join("work")
    }
    pub fn output(&self) -> PathBuf {
        self.path().join("output").with_extension(self.format.extension())
    }
    pub fn files(&self) -> PathBuf {
        self.path().join("files")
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
        fs::create_dir(self.files()).map_err(prepare_error)?;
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

    /// Lists what the renderer put next to the video. Code from a mod chose the
    /// names, so nothing but plain files with safe names gets through.
    pub fn collect_files(&self) -> Result<Vec<ExtraFile>> {
        let refuse = |message: String| Error::new(ErrorCode::OutputInvalid, Stage::Validate, message);
        let io = |e: std::io::Error| Error::from(e).at(Stage::Validate);
        let mut files = Vec::new();
        let mut total = 0u64;
        for entry in fs::read_dir(self.files()).map_err(io)? {
            let entry = entry.map_err(io)?;
            let name = entry.file_name().into_string().unwrap_or_default();
            let meta = entry.metadata().map_err(io)?;
            if !meta.is_file() || !scene::is_file_name(&name) {
                return Err(refuse("The shot produced a file with a name that is not allowed.".into()));
            }
            total = total.saturating_add(meta.len());
            if files.len() == MAX_EXTRA_FILES || total > MAX_EXTRA_BYTES {
                return Err(refuse(format!(
                    "The shot produced more than {MAX_EXTRA_FILES} files or {} MiB besides its video.",
                    MAX_EXTRA_BYTES >> 20
                )));
            }
            let mut hasher = blake3::Hasher::new();
            hasher.update_reader(File::open(entry.path()).map_err(io)?).map_err(io)?;
            files.push(ExtraFile {
                name,
                digest: Digest::from_hash(hasher.finalize()),
                bytes: hasher.count(),
            });
        }
        files.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(files)
    }

    /// Whether all files are still what the renderer made.
    pub fn has_files(&self, files: &[ExtraFile]) -> bool {
        self.collect_files().is_ok_and(|found| found == files)
    }

    /// The results reach the disk before the note that vouches for them.
    pub fn save_rendered(&self, rendered: &Rendered) -> std::io::Result<()> {
        let extra = rendered.files.iter().map(|f| self.files().join(&f.name));
        for path in std::iter::once(self.output()).chain(extra) {
            // Windows only flushes handles that are open for writing.
            fs::OpenOptions::new().write(true).open(path)?.sync_all()?;
        }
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
            .and_then(|()| {
                ignore_missing(fs::rename(
                    self.output(),
                    dir.join(format!("{}.{}", self.name, self.format.extension())),
                ))
            })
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_plain_files_with_safe_names_are_collected() {
        let root = tempfile::tempdir().unwrap();
        let dir = JobDir::to_clean(root.path(), &("job_a".into(), 1));
        fs::create_dir_all(dir.files()).unwrap();
        assert_eq!(dir.collect_files().unwrap(), []);
        for (name, text) in [("camera.json", "{}"), ("a-1.png", "png")] {
            fs::write(dir.files().join(name), text).unwrap();
        }
        let files = dir.collect_files().unwrap();
        assert_eq!(
            files.iter().map(|f| (f.name.as_str(), f.bytes)).collect::<Vec<_>>(),
            [("a-1.png", 3), ("camera.json", 2)]
        );
        assert_eq!(files[1].digest, Digest::of(b"{}"));

        assert!(dir.has_files(&files));
        fs::write(dir.files().join("camera.json"), "\0\0").unwrap();
        assert!(!dir.has_files(&files));

        let bad = dir.files().join("Bad name");
        fs::write(&bad, "").unwrap();
        assert_eq!(dir.collect_files().unwrap_err().code, ErrorCode::OutputInvalid);
        fs::remove_file(&bad).unwrap();
        fs::create_dir(dir.files().join("sub")).unwrap();
        assert_eq!(dir.collect_files().unwrap_err().code, ErrorCode::OutputInvalid);
        fs::remove_dir(dir.files().join("sub")).unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("/etc/hosts", dir.files().join("hosts")).unwrap();
            assert_eq!(dir.collect_files().unwrap_err().code, ErrorCode::OutputInvalid);
        }
    }
}
