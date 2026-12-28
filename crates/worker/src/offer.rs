//! Everything that is checked before an offer is accepted or a profile staged.

use crate::{lock, preflight, runtime::Inner, upload::Uploads};
use frameport_core::{
    Digest, Error, ErrorCode, RENDERER_FLASHBACK, Result, Stage,
    job::JobOffer,
    manifest::ShotManifest,
    paths,
    peer::{Caller, RendererInfo, WorkerJobStatus},
    profile::{DiffReport, EncoderPolicy, PackContent, ProfileRevision, ProfileSpec, VideoCodec},
    scene,
};
use frameport_profiles::{Activation, ActiveInstance, ObjectStore, WorkerState, diff::config_bytes};
use frameport_store::Objects;
use serde_json::json;
use std::{
    collections::BTreeSet,
    fs::File,
    io::{self, Read},
    path::{Path, PathBuf},
};
use zip::ZipArchive;

const MAX_ARCHIVE_ENTRIES: usize = 1 << 20;
/// Bits per second, more than any AAC setting in use.
const AUDIO_BITRATE: f64 = 512_000.0;
/// What ProRes 4444 needs for detailed pictures.
const PRORES_BITS_PER_PIXEL: f64 = 6.0;

pub struct ProfileObjects(pub Objects);

impl ObjectStore for ProfileObjects {
    fn put(&self, data: &mut dyn Read) -> Result<(Digest, u64)> {
        self.0.import(data)
    }
    fn path(&self, digest: &Digest) -> Result<PathBuf> {
        self.0.path(digest)
    }
}

impl Inner {
    /// Compares a revision with this worker, as far as the caller may know.
    pub fn report(
        &self,
        caller: &Caller,
        revision: &ProfileRevision,
        renderers: &[RendererInfo],
    ) -> Result<DiffReport> {
        let permissions = self.access.permissions(caller)?;
        let spec = &revision.spec;
        if spec.digest() != revision.digest {
            return Err(preflight(ErrorCode::DigestMismatch, "The revision does not match its digest."));
        }
        self.check_profile_size(caller, spec)?;
        // Before the names in it reach the owner as a question.
        frameport_profiles::check_structure(spec)?;
        let mut present = BTreeSet::new();
        for (digest, size) in frameport_profiles::transferable_assets(spec) {
            if self.store.objects.contains(&digest, size)? && self.access.may_use(caller, &digest)? {
                present.insert(digest);
            }
        }
        let mut renderers = renderers.to_vec();
        for renderer in renderers.iter_mut().filter(|r| r.encoders.is_empty()) {
            // An empty list means the encoders are not known before the first
            // start. The renderer checks an exact choice again then.
            if let EncoderPolicy::Exact(name) = &spec.export.encoder {
                renderer.encoders.push(name.clone());
            }
        }
        let starts_minecraft = spec.renderer == RENDERER_FLASHBACK;
        let active = frameport_profiles::active(&self.config.instances_dir);
        let state = WorkerState {
            present,
            authorized: self.access.authorized(caller, spec)?,
            permissions,
            installed: self.environment.installed()?.to_vec(),
            runtime: if starts_minecraft { self.environment.runtime() } else { None },
            renderers,
            free_bytes: self.usable_space()?,
            active: match active {
                Some(active) => self.store.db.worker_revision(&active.revision)?,
                None => None,
            },
        };
        Ok(frameport_profiles::diff(revision, &state))
    }

    /// Sizes in a revision are claims. Bounding each one also keeps sums from overflowing.
    fn check_profile_size(&self, caller: &Caller, spec: &ProfileSpec) -> Result<()> {
        let mods = spec.mods.iter().map(|m| m.asset.size);
        let packs = spec.resource_packs.iter().map(|p| &p.content);
        let files = packs.chain(spec.shader.iter().map(|s| &s.content)).flat_map(|content| match content {
            PackContent::Zip { asset } => vec![asset.size],
            PackContent::Folder { files, .. } => files.iter().map(|f| f.size).collect(),
        });
        // `check_structure` limits the text.
        let (mut total, mut count) = (config_bytes(spec), 0);
        for size in mods.chain(files) {
            if size > self.config.limits.max_file_bytes {
                return Err(too_large("A file in the profile", self.config.limits.max_file_bytes, size));
            }
            total = total.saturating_add(size);
            count += 1;
        }
        let (most, quota) = (self.config.limits.max_entries, self.config.quotas.max_profile_bytes);
        if count > most {
            return Err(preflight(ErrorCode::LimitExceeded, "The profile has too many files.")
                .versions(most.to_string(), count.to_string()));
        }
        if *caller != Caller::Local && total > quota {
            return Err(too_large("The profile", quota, total));
        }
        Ok(())
    }

    /// Authorizes first, so approval can be asked for before anything is sent.
    fn require_ready(
        &self,
        caller: &Caller,
        revision: &ProfileRevision,
        renderers: &[RendererInfo],
    ) -> Result<DiffReport> {
        let report = self.report(caller, revision, renderers)?;
        self.access.authorize_profile(caller, &revision.spec)?;
        if let Some(problem) = report.problems.first() {
            return Err(problem.clone());
        }
        if !report.missing.is_empty() {
            let labels: Vec<_> = report.missing.iter().take(5).map(|m| m.label.as_str()).collect();
            let message = format!(
                "The worker does not have {} file(s) of this profile, for example {}. Sync the profile again.",
                report.missing.len(),
                labels.join(", ")
            );
            return Err(preflight(ErrorCode::InputMissing, message)
                .with_details(json!({ "missing": report.missing })));
        }
        Ok(report)
    }

    pub fn activate(
        &self,
        caller: &Caller,
        revision: &ProfileRevision,
        renderers: &[RendererInfo],
    ) -> Result<()> {
        self.require_ready(caller, revision, renderers)?;
        self.build_instance(caller, revision, false)?;
        self.store.db.save_worker_revision(caller, revision)
    }

    /// Makes the revision's game directory. Permissions are checked again
    /// before staging and right before the switch. With `use_now` the
    /// directory is kept until `release_instances`.
    pub fn build_instance(
        &self,
        caller: &Caller,
        revision: &ProfileRevision,
        use_now: bool,
    ) -> Result<ActiveInstance> {
        // Held to the end: only one activation or cleanup may run at a time.
        let mut in_use = lock(&self.instances_in_use);
        let instance = self.instance_in(&self.config.instances_dir, caller, revision)?;
        if use_now && !in_use.contains(&instance.dir) {
            in_use.push(instance.dir.clone());
        }
        let keep: Vec<&Path> = in_use.iter().map(PathBuf::as_path).collect();
        if let Err(e) = frameport_profiles::prune(&self.config.instances_dir, &keep) {
            tracing::warn!(code = ?e.code, "could not remove an old instance");
        }
        Ok(instance)
    }

    /// The same directory again, for a second game beside the first.
    pub fn build_spare(&self, caller: &Caller, revision: &ProfileRevision) -> Result<PathBuf> {
        let _alone = lock(&self.instances_in_use);
        let instance = self.instance_in(&self.config.spare_instances_dir, caller, revision)?;
        // Keeps the previous revision, whose game may still be closing.
        if let Err(e) = frameport_profiles::prune(&self.config.spare_instances_dir, &[]) {
            tracing::warn!(code = ?e.code, "could not remove an old spare instance");
        }
        Ok(instance.dir)
    }

    fn instance_in(
        &self,
        instances: &Path,
        caller: &Caller,
        revision: &ProfileRevision,
    ) -> Result<ActiveInstance> {
        let installed = self.environment.installed()?;
        let base = self.environment.base_config(&revision.spec.runtime.minecraft);
        frameport_profiles::activate(&Activation {
            revision,
            instances,
            store: &ProfileObjects(self.store.objects.clone()),
            installed: &installed,
            base: &base,
            limits: &self.config.limits,
            authorize: &|spec| self.access.authorize_profile(caller, spec),
        })
    }

    /// No renderer uses any instance except `current` any more.
    pub fn release_instances(&self, current: Option<&Path>) {
        lock(&self.instances_in_use).retain(|dir| Some(dir.as_path()) == current);
    }

    /// Space above the reserve that no running upload is going to fill.
    pub fn usable_space(&self) -> Result<u64> {
        self.space_beside(&lock(&self.uploads))
    }

    pub fn space_beside(&self, uploads: &Uploads) -> Result<u64> {
        let free = frameport_store::available_space(&self.config.jobs_dir)?;
        Ok(free.saturating_sub(self.config.quotas.reserve_bytes).saturating_sub(uploads.reserved))
    }

    pub fn ensure_space(&self, bytes: u64, stage: Stage) -> Result<()> {
        check_space(self.usable_space()?, bytes, stage)
    }

    /// Validates an offer and journals it. Nothing is journaled on failure.
    pub fn accept(
        &self,
        caller: &Caller,
        offer: &JobOffer,
        renderers: &[RendererInfo],
    ) -> Result<WorkerJobStatus> {
        self.access.permissions(caller)?;
        check_offer(offer)?;
        let manifest = &offer.manifest;
        let known = self.access.may_use_revision(caller, &offer.profile_revision)?;
        let revision =
            self.store.db.worker_revision(&offer.profile_revision)?.filter(|_| known).ok_or_else(|| {
                preflight(
                    ErrorCode::ProfileMismatch,
                    "This profile revision is not active on the worker. Sync the profile first.",
                )
                .versions(offer.profile_revision.as_str(), "none")
            })?;
        if revision.spec.renderer != manifest.renderer {
            return Err(preflight(
                ErrorCode::ProfileMismatch,
                "The shot and its profile name different renderers.",
            )
            .versions(&manifest.renderer, &revision.spec.renderer));
        }
        manifest.export(&revision.spec.export)?;
        check_renderer(manifest, renderers)?;
        scene::check_sizes(&offer.inputs)?;

        let mut total = 0u64;
        for input in offer.inputs.values() {
            let quota = self.config.quotas.max_input_bytes;
            if *caller != Caller::Local && input.size > quota {
                return Err(too_large(&format!("'{}'", input.filename), quota, input.size));
            }
            total = total.saturating_add(input.size);
        }
        if *caller != Caller::Local && total > self.config.quotas.max_job_bytes {
            return Err(too_large("The job", self.config.quotas.max_job_bytes, total));
        }
        let wanted: Vec<_> = offer.inputs.values().map(|i| (i.digest.clone(), i.size)).collect();
        let missing = self.missing(caller, &wanted)?;
        if !missing.is_empty() {
            return Err(preflight(
                ErrorCode::InputMissing,
                "The worker does not have every input of this job.",
            )
            .with_details(json!({ "missing": missing })));
        }
        let mut pinned: Vec<Digest> = wanted.into_iter().map(|(digest, _)| digest).collect();
        pinned.extend(frameport_profiles::transferable_assets(&revision.spec).into_keys());
        pinned.retain(|d| self.store.objects.path(d).is_ok());
        // Until the journal pins them.
        let _hold = self.store.objects.hold(&pinned)?;

        let report = self.require_ready(caller, &revision, renderers)?;
        let bytes =
            total.saturating_add(report.required_bytes).saturating_add(output_estimate(offer, &revision));
        self.ensure_space(bytes, Stage::Preflight)?;
        if *caller != Caller::Local {
            for input in offer.inputs.values() {
                self.check_expanded(&input.digest, &input.filename)?;
            }
        }
        self.access.authorize_job(caller, offer)?;
        let max_open = if *caller == Caller::Local { usize::MAX } else { self.config.quotas.max_open_jobs };
        self.ledger.accept(caller, offer, max_open)
    }

    /// Reads a whole archive once, because the sizes it states are only claims.
    fn check_expanded(&self, digest: &Digest, name: &str) -> Result<()> {
        if lock(&self.checked_archives).contains(digest) {
            return Ok(());
        }
        let limit = self.config.quotas.max_expanded_bytes;
        if !expands_within(self.store.objects.read(digest)?, limit)? {
            return Err(preflight(
                ErrorCode::LimitExceeded,
                format!("'{name}' expands to more than the worker accepts."),
            )
            .versions(format!("{limit} bytes"), "more"));
        }
        lock(&self.checked_archives).insert(digest.clone());
        Ok(())
    }
}

pub fn check_space(usable: u64, bytes: u64, stage: Stage) -> Result<()> {
    if usable >= bytes {
        return Ok(());
    }
    let message = "The worker does not have enough free disk space.";
    Err(Error::new(ErrorCode::InsufficientDisk, stage, message)
        .versions(format!("{bytes} bytes"), format!("{usable} bytes")))
}

fn too_large(what: &str, limit: u64, size: u64) -> Error {
    preflight(ErrorCode::LimitExceeded, format!("{what} is larger than the worker accepts."))
        .versions(format!("{limit} bytes"), format!("{size} bytes"))
}

pub fn output_estimate(offer: &JobOffer, revision: &ProfileRevision) -> u64 {
    let settings = &offer.manifest.settings;
    let export = offer.manifest.export(&revision.spec.export);
    let bitrate = match export {
        // ProRes has a fixed quality and no bitrate.
        Ok(e) if e.codec == VideoCodec::Prores => {
            f64::from(settings.width) * f64::from(settings.height) * settings.fps * PRORES_BITS_PER_PIXEL
        }
        Ok(e) => f64::from(e.bitrate),
        Err(_) => 0.0,
    };
    (settings.duration_seconds() * (bitrate + AUDIO_BITRATE) / 8.0 * 1.2) as u64
}

/// Checks that need nothing but the offer.
fn check_offer(offer: &JobOffer) -> Result<()> {
    let id = offer.job_id.as_str();
    let plain = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'-';
    if id.is_empty() || id.len() > 64 || !id.bytes().all(plain) || offer.attempt == 0 {
        return Err(preflight(ErrorCode::InvalidInput, "The job ID or attempt number is not valid."));
    }
    let manifest = &offer.manifest;
    if let Some(e) = manifest.check().errors.into_iter().next() {
        return Err(e);
    }
    let mut known: BTreeSet<String> = ["replay".into(), "editor_state".into()].into();
    let mut required = known.clone();
    for (name, extension) in &manifest.extensions {
        let assets = extension.assets.keys().map(|asset| format!("ext/{name}/{asset}"));
        if extension.required {
            required.extend(assets.clone());
        }
        known.extend(assets);
    }
    if let Some(name) = required.iter().find(|n| !offer.inputs.contains_key(*n)) {
        return Err(preflight(ErrorCode::InputMissing, format!("The offer has no input '{name}'.")));
    }
    for (name, input) in &offer.inputs {
        if !known.contains(name) {
            return Err(preflight(
                ErrorCode::InvalidInput,
                "The offer has an input that its manifest does not name.",
            ));
        }
        paths::check_file_name(&input.filename)?;
    }
    Ok(())
}

fn check_renderer(manifest: &ShotManifest, renderers: &[RendererInfo]) -> Result<()> {
    let names = || renderers.iter().map(|r| r.id.as_str()).collect::<Vec<_>>().join(", ");
    let renderer = renderers.iter().find(|r| r.id == manifest.renderer).ok_or_else(|| {
        preflight(ErrorCode::RendererUnavailable, "The worker does not have this renderer.")
            .versions(&manifest.renderer, names())
            .retryable(false)
    })?;
    if !renderer.available {
        return Err(renderer.problems.first().cloned().unwrap_or_else(|| {
            preflight(ErrorCode::RendererUnavailable, "The worker's renderer is not available.")
        }));
    }
    let settings = &manifest.settings;
    if settings.width > renderer.max_width || settings.height > renderer.max_height {
        return Err(preflight(ErrorCode::UnsupportedSetting, "The picture is too large for the worker.")
            .versions(
                format!("{}x{}", settings.width, settings.height),
                format!("{}x{}", renderer.max_width, renderer.max_height),
            ));
    }
    if let Some(encoder) = &settings.encoder
        && !renderer.encoders.is_empty()
        && !renderer.encoders.contains(encoder)
    {
        return Err(preflight(ErrorCode::UnsupportedSetting, "The worker does not have this encoder.")
            .versions(encoder, renderer.encoders.join(", ")));
    }
    for (name, extension) in manifest.extensions.iter().filter(|(_, e)| e.required) {
        let newest = renderer.extensions.get(name).copied().unwrap_or(0);
        if extension.version > newest {
            return Err(preflight(
                ErrorCode::UnsupportedExtension,
                format!("The worker does not support the required extension '{name}'."),
            )
            .versions(extension.version.to_string(), newest.to_string()));
        }
    }
    Ok(())
}

/// Files that are not ZIP archives do not expand. Whether an input has the
/// right format is for the renderer to say.
fn expands_within(file: File, limit: u64) -> Result<bool> {
    let Ok(mut archive) = ZipArchive::new(file) else { return Ok(true) };
    if archive.len() > MAX_ARCHIVE_ENTRIES {
        return Ok(false);
    }
    let mut left = limit;
    for index in 0..archive.len() {
        let claimed = archive.by_index_raw(index).map_or(0, |e| e.size());
        // An entry that cannot be read here cannot be read by the game either.
        let actual = match archive.by_index(index) {
            Ok(entry) => io::copy(&mut entry.take(left.saturating_add(1)), &mut io::sink()).unwrap_or(0),
            Err(_) => 0,
        };
        match left.checked_sub(claimed.max(actual)) {
            Some(rest) => left = rest,
            None => return Ok(false),
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Seek, Write};
    use zip::{ZipWriter, write::SimpleFileOptions};

    #[test]
    fn archives_are_measured() {
        let mut zip = ZipWriter::new(tempfile::tempfile().unwrap());
        for name in ["a", "b"] {
            zip.start_file(name, SimpleFileOptions::default()).unwrap();
            zip.write_all(&[0; 5000]).unwrap();
        }
        let mut file = zip.finish().unwrap();
        let mut check = |limit| {
            file.rewind().unwrap();
            expands_within(file.try_clone().unwrap(), limit).unwrap()
        };
        assert!(check(10_000));
        assert!(!check(9_999));
        let mut plain = tempfile::tempfile().unwrap();
        plain.write_all(b"replay").unwrap();
        plain.rewind().unwrap();
        assert!(expands_within(plain, 1).unwrap());
    }
}
