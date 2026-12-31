//! Turns manifests into durable jobs with frozen inputs.

use crate::{
    SELF, blocking, publish,
    service::Inner,
    workers::{capability_errors, ignored_extensions},
};
use frameport_core::{
    Digest, Error, ErrorCode, RENDERER_FLASHBACK, Result, Stage,
    api::{JobFilter, SubmitBatch, SubmitShot, Submitted},
    job::{InputRef, JobState, WorkerTarget},
    manifest::{BatchManifest, ShotManifest, ValidationReport},
    paths,
    peer::{Grant, Permission, WorkerInfo},
    profile::ProfileRevision,
    scene,
};
use frameport_profiles::{Facts, Limits, ObjectStore, check_scene};
use frameport_store::{Hold, NewJob, Objects, Store};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs::File,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::Arc,
    time::SystemTime,
};

fn preflight(code: ErrorCode, message: impl Into<String>) -> Error {
    Error::new(code, Stage::Preflight, message)
}

/// Names of what a shot delivers.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Names {
    pub video: String,
    pub report: String,
    pub log: String,
    /// Directory for further files. Only there if the shot has some.
    pub files: String,
}

impl Names {
    pub fn of(manifest: &ShotManifest) -> Self {
        let video = manifest.output.filename.clone();
        let stem = manifest.output.stem();
        Self {
            report: format!("{stem}.json"),
            log: format!("{stem}.log"),
            files: format!("{stem}.files"),
            video,
        }
    }
}

/// Lets the profile code use the object store.
pub(crate) struct ProfileObjects(pub Objects);

impl ObjectStore for ProfileObjects {
    fn put(&self, data: &mut dyn Read) -> Result<(Digest, u64)> {
        self.0.import(data)
    }
    fn path(&self, digest: &Digest) -> Result<PathBuf> {
        self.0.path(digest)
    }
}

/// Every input of a shot by its logical name, as in `JobOffer::inputs`.
fn input_paths(manifest: &ShotManifest) -> BTreeMap<String, &str> {
    let mut out = BTreeMap::from([
        ("replay".to_owned(), manifest.inputs.replay.as_str()),
        ("editor_state".to_owned(), manifest.inputs.editor_state.as_str()),
    ]);
    for (extension, content) in &manifest.extensions {
        for (asset, path) in &content.assets {
            out.insert(format!("ext/{extension}/{asset}"), path);
        }
    }
    out
}

/// Finds an input. Relative paths stay inside the manifest's directory, also
/// after links are followed. Files elsewhere need an absolute path.
fn resolve_input(base: &Path, name: &str, path: &str) -> Result<PathBuf> {
    let missing = |e: io::Error| {
        let reason = match e.kind() {
            io::ErrorKind::NotFound => "does not exist".into(),
            kind => format!("cannot be read: {kind}"),
        };
        preflight(
            ErrorCode::InputMissing,
            format!("The input '{name}' {reason}. Check its path in the manifest."),
        )
    };
    let wanted = Path::new(path);
    let found = std::fs::canonicalize(base.join(wanted)).map_err(missing)?;
    if !wanted.is_absolute() && !found.starts_with(base) {
        return Err(preflight(
            ErrorCode::UnsafePath,
            format!(
                "The input '{name}' leads outside the manifest's directory. Use an absolute path if that is \
                 intended."
            ),
        ));
    }
    let meta = std::fs::metadata(&found).map_err(missing)?;
    if !meta.is_file() {
        return Err(preflight(ErrorCode::InvalidInput, format!("The input '{name}' is not a file.")));
    }
    Ok(found)
}

#[derive(PartialEq)]
struct Version(u64, Option<SystemTime>);

impl Version {
    fn of(meta: &std::fs::Metadata) -> Self {
        Self(meta.len(), meta.modified().ok())
    }
}

/// Reads a file once through `read` and fails if it changed meanwhile.
fn read_stable(
    path: &Path,
    name: &str,
    read: impl FnOnce(&Path) -> Result<(Digest, u64)>,
) -> Result<(Digest, u64)> {
    // By path, because a program may replace the file instead of changing it.
    let version = || std::fs::metadata(path).map(|m| Version::of(&m)).map_err(Error::from);
    let before = version()?;
    let (digest, size) = read(path)?;
    if version()? != before || before.0 != size {
        return Err(preflight(
            ErrorCode::InvalidInput,
            format!("The input '{name}' changed while it was read. Submit again when it is complete."),
        ));
    }
    Ok((digest, size))
}

/// Catches the usual mix-ups. The renderer checks the content itself.
fn check_format(path: &Path, name: &str, renderer: &str) -> Result<()> {
    if renderer != RENDERER_FLASHBACK {
        return Ok(());
    }
    let io = |e: io::Error| Error::from(e).at(Stage::Preflight);
    let expected = match name {
        "replay" => {
            let mut start = Vec::new();
            File::open(path).map_err(io)?.take(2).read_to_end(&mut start).map_err(io)?;
            (start != b"PK").then_some("a replay ZIP")
        }
        "editor_state" => {
            let file = io::BufReader::new(File::open(path).map_err(io)?);
            serde_json::from_reader::<_, serde::de::IgnoredAny>(file).is_err().then_some("a JSON file")
        }
        _ => None,
    };
    match expected {
        Some(kind) => Err(preflight(ErrorCode::InvalidInput, format!("The input '{name}' is not {kind}."))),
        None => Ok(()),
    }
}

pub(crate) fn digest_file(path: &Path) -> Result<(Digest, u64)> {
    let mut hasher = blake3::Hasher::new();
    hasher.update_reader(File::open(path)?)?;
    Ok((Digest::from_hash(hasher.finalize()), hasher.count()))
}

/// Reads inputs. Shots of one batch often share files, so each is read once.
struct Inputs<'a> {
    base: &'a Path,
    /// `None` only computes digests.
    store: Option<&'a Objects>,
    known: HashMap<PathBuf, (Digest, u64)>,
    /// Keep what was stored until the jobs are recorded.
    holds: Vec<Hold>,
}

impl Inputs<'_> {
    fn read(&mut self, manifest: &ShotManifest, name: &str, path: &str) -> Result<InputRef> {
        let found = resolve_input(self.base, name, path)?;
        let filename = Path::new(path).file_name().and_then(|n| n.to_str()).unwrap_or_default().to_owned();
        paths::check_file_name(&filename)?;
        check_format(&found, name, &manifest.renderer)?;
        let (digest, size) = match self.known.get(&found) {
            Some(known) => known.clone(),
            None => {
                let read = read_stable(&found, name, |path| match self.store {
                    Some(objects) => {
                        let (digest, size, hold) = objects.import_file_held(path)?;
                        self.holds.push(hold);
                        Ok((digest, size))
                    }
                    None => digest_file(path),
                })?;
                self.known.insert(found, read.clone());
                read
            }
        };
        Ok(InputRef { digest, size, filename })
    }

    fn read_all(&mut self, manifest: &ShotManifest) -> Result<BTreeMap<String, InputRef>> {
        let inputs = input_paths(manifest).into_iter();
        inputs.map(|(name, path)| self.read(manifest, &name, path).map(|input| (name, input))).collect()
    }
}

/// One spelling for equal content: sorted keys at every level.
fn canonical(value: Value) -> Value {
    match value {
        Value::Object(fields) => {
            let sorted: BTreeMap<_, _> = fields.into_iter().map(|(k, v)| (k, canonical(v))).collect();
            Value::Object(sorted.into_iter().collect())
        }
        Value::Array(items) => Value::Array(items.into_iter().map(canonical).collect()),
        other => other,
    }
}

/// Identifies what is rendered. Paths are replaced by content, so a moved
/// file is still the same submission. Unknown fields have no effect, so they
/// do not count either.
fn input_digest(manifest: &ShotManifest, inputs: &BTreeMap<String, InputRef>) -> Digest {
    let mut manifest = manifest.clone();
    manifest.unknown.clear();
    let mut value = serde_json::to_value(&manifest).expect("a manifest serializes");
    let fields = value.as_object_mut().expect("a manifest is an object");
    fields.remove("inputs");
    if let Some(extensions) = fields.get_mut("extensions").and_then(Value::as_object_mut) {
        for extension in extensions.values_mut().filter_map(Value::as_object_mut) {
            extension.remove("assets");
        }
    }
    let digests: BTreeMap<_, _> = inputs.iter().map(|(name, input)| (name, &input.digest)).collect();
    let content = canonical(json!({ "manifest": value, "inputs": digests }));
    Digest::of(content.to_string().as_bytes())
}

/// Reports all errors in `details`, because a caller can fix them in one go.
fn reject(errors: Vec<Error>) -> Result<()> {
    let mut rest = errors.into_iter();
    let Some(first) = rest.next() else { return Ok(()) };
    let rest: Vec<_> = rest.collect();
    if rest.is_empty() || first.details.is_some() {
        return Err(first);
    }
    Err(first.with_details(json!({ "more": rest })))
}

fn check_batch(batch: &BatchManifest) -> Result<()> {
    // Clients may send a batch that never went through its parser.
    let text = serde_json::to_string(batch).expect("a batch serializes");
    BatchManifest::parse(&text)?;
    if batch.external_id.is_empty() || batch.external_id.len() > 200 {
        return Err(preflight(
            ErrorCode::InvalidManifest,
            "The batch needs an external_id of 1 to 200 characters.",
        ));
    }
    Ok(())
}

fn absolute_dir(path: &str, what: &str) -> Result<PathBuf> {
    let path = PathBuf::from(path);
    if path.is_absolute() {
        Ok(path)
    } else {
        Err(Error::invalid(format!("{what} must be an absolute path.")))
    }
}

fn open_base(path: &str) -> Result<PathBuf> {
    std::fs::canonicalize(absolute_dir(path, "base_dir")?).map_err(|e| {
        preflight(
            ErrorCode::InputMissing,
            format!("The manifest's directory cannot be opened: {}.", e.kind()),
        )
    })
}

/// Files that are in the way in the output directory.
fn collisions(dir: &Path, manifest: &ShotManifest) -> Vec<Error> {
    let names = Names::of(manifest);
    let mut all = vec![&names.video, &names.report, &names.log];
    // Whether a scene has files to deliver is not known before.
    if manifest.settings.camera_track || manifest.extensions.contains_key(scene::EXTENSION) {
        all.push(&names.files);
    }
    let taken = all.into_iter().filter(|name| publish::is_taken(&dir.join(name)));
    taken.map(|name| publish::occupied(name).at(Stage::Preflight)).collect()
}

/// Fails if an unfinished job will write one of the same files.
fn check_reserved(store: &Store, dir: &str, shots: &[NewJob]) -> Result<()> {
    // The reports of a.mp4 and a.mov would have the same name.
    let wanted: HashSet<_> = shots.iter().map(|s| s.manifest.output.stem().to_lowercase()).collect();
    let open = JobState::ALL.into_iter().filter(|s| !s.is_terminal()).collect();
    for job in store.db.jobs(&JobFilter { states: open, ..Default::default() })? {
        let record = store.db.job_record(&job.id)?;
        let name = &record.manifest.output.filename;
        if record.output_dir == dir && wanted.contains(&record.manifest.output.stem().to_lowercase()) {
            return Err(preflight(
                ErrorCode::DestinationExists,
                format!(
                    "Another shot in the queue will write '{name}' to this directory. Use a new filename."
                ),
            )
            .with_details(json!({ "job_id": job.id })));
        }
    }
    Ok(())
}

struct Request {
    shots: Vec<ShotManifest>,
    base_dir: String,
    output_dir: String,
    output_label: Option<String>,
    project: Option<String>,
    /// `external_id` of the batch.
    batch: Option<String>,
}

impl Inner {
    pub async fn submit_shot(self: &Arc<Self>, shot: SubmitShot) -> Result<Submitted> {
        let SubmitShot { manifest, base_dir, worker, output_dir, output_label, project } = shot;
        let output_dir =
            output_dir.ok_or_else(|| Error::invalid("output_dir is required to submit a shot."))?;
        let request =
            Request { shots: vec![manifest], base_dir, output_dir, output_label, project, batch: None };
        self.submit(request, worker).await
    }

    pub async fn submit_batch(self: &Arc<Self>, batch: SubmitBatch) -> Result<Submitted> {
        let SubmitBatch { manifest, base_dir, worker, output_dir, output_label, project } = batch;
        check_batch(&manifest)?;
        let BatchManifest { external_id, shots, .. } = manifest;
        let batch = Some(external_id);
        self.submit(Request { shots, base_dir, output_dir, output_label, project, batch }, worker).await
    }

    async fn submit(self: &Arc<Self>, request: Request, worker: Option<String>) -> Result<Submitted> {
        let mut warnings = Vec::new();
        for shot in &request.shots {
            let report = shot.check();
            reject(report.errors)?;
            warnings.extend(report.warnings);
        }
        let target = self.resolve_worker(worker.as_deref()).await?;
        if target == WorkerTarget::Pool {
            self.check_pool(&request.shots, &mut warnings).await?;
        } else if let Some(info) = self.last_info(&target).await? {
            for shot in &request.shots {
                // A renderer that is not ready now may be when the shot's turn comes.
                let (later, never): (Vec<_>, Vec<_>) =
                    capability_errors(&info, shot).into_iter().partition(|e| e.retryable);
                reject(never)?;
                warnings.extend(later.into_iter().map(|e| e.message));
                warnings.extend(ignored_extensions(&info, shot));
            }
        }
        // Reading the inputs can take a while, so only the end is serialized.
        let store = self.store.clone();
        let (project, batch) = (request.project.clone(), request.batch.clone());
        let prepared = blocking(move || prepare(&store, request, &target)).await?;
        let Prepared { jobs, default_project, output_dir, _holds } = prepared;
        let project = project.unwrap_or(default_project);

        let _alone = self.submitting.lock().await;
        let first = jobs[0].worker.clone();
        let submission = self.with_store(move |store| {
            if !is_known(store, &project, &jobs[0])? {
                let taken = jobs.iter().flat_map(|j| collisions(Path::new(&output_dir), &j.manifest));
                reject(taken.collect())?;
                check_reserved(store, &output_dir, &jobs)?;
            }
            let submission = match &batch {
                Some(id) => store.db.submit_batch(&project, id, &jobs)?,
                None => store.db.submit(&project, &jobs[0])?,
            };
            let moved =
                submission.existing && store.db.job_record(&submission.jobs[0].id)?.output_dir != output_dir;
            Ok((submission, moved))
        });
        let (submission, moved) = submission.await?;
        if moved {
            let text = "This was submitted before with another output directory. It is delivered there.";
            warnings.push(text.into());
        }
        self.start_lane(first);
        self.poke();
        let tidy = self.clone();
        self.spawn(async move { tidy.enforce_cache_limit().await });
        let jobs = submission.jobs.into_iter().map(|j| self.progress.overlay(j)).collect();
        Ok(Submitted {
            batch_id: submission.batch_id,
            jobs,
            existing: submission.existing,
            warnings,
            cursor: submission.cursor,
        })
    }

    /// Checks everything that can be known now without changing anything.
    pub async fn validate(self: &Arc<Self>, shot: SubmitShot) -> Result<ValidationReport> {
        let SubmitShot { manifest, base_dir, worker, output_dir, .. } = shot;
        let mut report = manifest.check();
        let limits = Limits::default();
        let (store, checked, dir) = (self.store.clone(), manifest.clone(), output_dir.clone());
        let offline = blocking(move || {
            let mut errors = Vec::new();
            let (mut warnings, mut unverified) = (Vec::new(), Vec::new());
            let base = open_base(&base_dir)?;
            let mut inputs = Inputs { base: &base, store: None, known: HashMap::new(), holds: Vec::new() };
            let mut found = BTreeMap::new();
            for (name, path) in input_paths(&checked) {
                match inputs.read(&checked, &name, path) {
                    Ok(input) => drop(found.insert(name, input)),
                    Err(e) => errors.push(e),
                }
            }
            errors.extend(scene::check_sizes(&found).err());
            let found: Vec<_> = found.into_values().map(|input| (input.digest, input.size)).collect();
            let revision = match bind_profile(&store, &checked) {
                Ok(revision) => {
                    let facts = Facts::load(&revision.spec, &ProfileObjects(store.objects.clone()), &limits)?;
                    let profile = frameport_profiles::validate(&revision.spec, &facts);
                    errors.extend(profile.errors);
                    warnings.extend(profile.warnings);
                    unverified.extend(profile.unverified);
                    errors.extend(checked.export(&revision.spec.export).err());
                    if let Some((extension, data)) = scene::of(&checked) {
                        let mut found = ValidationReport::default();
                        check_scene(&revision.spec, &facts, &data, extension.required, &mut found);
                        errors.extend(found.errors);
                        warnings.extend(found.warnings);
                        unverified.extend(found.unverified);
                    }
                    Some(revision)
                }
                Err(e) => {
                    errors.push(e);
                    None
                }
            };
            match dir {
                Some(dir) => errors.extend(collisions(&absolute_dir(&dir, "output_dir")?, &checked)),
                None => unverified.push("Files in the way, because no output directory was given.".into()),
            }
            Ok((errors, warnings, unverified, found, revision))
        });
        let (errors, warnings, unverified, mut inputs, revision) = offline.await?;
        report.errors.extend(errors);
        report.warnings.extend(warnings);
        report.unverified.extend(unverified);
        report.unverified.push("Whether the replay covers the requested ticks.".into());

        if let Some(name) = &worker {
            let target = self.resolve_worker(Some(name)).await?;
            inputs.sort();
            inputs.dedup();
            if target == WorkerTarget::Pool {
                self.validate_pool(&manifest, revision.as_ref(), &inputs, &mut report).await?;
            } else {
                self.validate_on(&target, &manifest, revision.as_ref(), &inputs, &mut report).await?;
            }
        } else {
            report.unverified.push("Everything about the worker, because none was named.".into());
        }
        report.valid = report.errors.is_empty();
        Ok(report)
    }

    /// Refuses shots that no worker of the pool can ever render, judged by
    /// what each one said last. A worker that never said anything may.
    async fn check_pool(&self, shots: &[ShotManifest], warnings: &mut Vec<String>) -> Result<()> {
        let mut members = Vec::new();
        for target in self.pool_members().await? {
            let info = self.last_info(&target).await?;
            members.push((self.worker_name(&target).await, info));
        }
        for shot in shots {
            let mut refusals = Vec::new();
            let mut some_can = false;
            for (name, info) in &members {
                let Some(info) = info else {
                    some_can = true;
                    continue;
                };
                let never: Vec<_> =
                    capability_errors(info, shot).into_iter().filter(|e| !e.retryable).collect();
                match never.first() {
                    None => {
                        some_can = true;
                        warnings.extend(
                            ignored_extensions(info, shot).into_iter().map(|w| format!("{name}: {w}")),
                        );
                    }
                    Some(first) => refusals.push((name.clone(), first.clone(), never)),
                }
            }
            if !some_can && !refusals.is_empty() {
                return reject(refusals.into_iter().flat_map(|(_, _, never)| never).collect());
            }
            for (name, first, _) in refusals {
                let shot = &shot.external_id;
                warnings.push(format!(
                    "{name} cannot render {shot}, so another worker takes it: {}",
                    first.message
                ));
            }
        }
        Ok(())
    }

    /// Checks the shot against every worker of the pool. What only some
    /// workers cannot do is a warning, because the others take the shot.
    async fn validate_pool(
        &self,
        manifest: &ShotManifest,
        revision: Option<&ProfileRevision>,
        inputs: &[(Digest, u64)],
        report: &mut ValidationReport,
    ) -> Result<()> {
        let members = self.pool_members().await?;
        if members.is_empty() {
            let message = "There is no worker yet. Add a rendering computer to the network, or set up a renderer \
                           on this one.";
            report.errors.push(preflight(ErrorCode::RendererUnavailable, message).retryable(false));
            return Ok(());
        }
        let mut found = Vec::new();
        for target in members {
            let mut theirs = ValidationReport::default();
            self.validate_on(&target, manifest, revision, inputs, &mut theirs).await?;
            found.push((self.worker_name(&target).await, theirs));
        }
        let able = found.iter().any(|(_, r)| r.errors.is_empty());
        for (name, theirs) in found {
            let named = |text: String| format!("{name}: {text}");
            if able {
                report.warnings.extend(theirs.errors.into_iter().map(|e| named(e.message)));
            } else {
                report
                    .errors
                    .extend(theirs.errors.into_iter().map(|e| Error { message: named(e.message), ..e }));
            }
            report.warnings.extend(theirs.warnings.into_iter().map(named));
            report.unverified.extend(theirs.unverified.into_iter().map(named));
            report.transfer_bytes = report.transfer_bytes.max(theirs.transfer_bytes);
        }
        Ok(())
    }

    async fn validate_on(
        &self,
        target: &WorkerTarget,
        manifest: &ShotManifest,
        revision: Option<&ProfileRevision>,
        inputs: &[(Digest, u64)],
        report: &mut ValidationReport,
    ) -> Result<()> {
        let Some(worker) = self.endpoint(target) else {
            if let Some(info) = self.last_info(target).await? {
                report.errors.extend(capability_errors(&info, manifest));
                check_submitting(&info, report);
            }
            let text =
                "The worker's current state, because it is not connected. A submitted shot waits for it.";
            report.unverified.push(text.into());
            return Ok(());
        };
        let info = self.refresh_info(target, &worker).await?;
        let capabilities = capability_errors(&info, manifest);
        let no_renderer = capabilities.iter().any(|e| e.code == ErrorCode::RendererUnavailable);
        report.errors.extend(capabilities);
        report.warnings.extend(ignored_extensions(&info, manifest));
        check_submitting(&info, report);
        if let Some(reason) = info.unavailable_reason {
            report.warnings.push(format!("The worker takes no shots right now: {reason}"));
        }
        let Some(revision) = revision else { return Ok(()) };
        let diff = worker.diff(SELF, revision).await?;
        // The difference report finds a missing renderer too.
        let problems = diff.problems.into_iter();
        report.errors.extend(problems.filter(|e| !no_renderer || e.code != ErrorCode::RendererUnavailable));
        if !diff.approvals.is_empty() {
            let labels: Vec<_> = diff.approvals.iter().map(|a| a.label.as_str()).collect();
            let message = format!(
                "The worker's user has to approve: {}. Sync the profile to ask for it.",
                labels.join(", ")
            );
            let error = preflight(ErrorCode::AuthorizationRequired, message);
            report.errors.push(error.with_details(json!({ "approvals": diff.approvals })));
        }
        report.warnings.extend(diff.substitutions);
        let sizes: HashMap<_, _> = inputs.iter().cloned().collect();
        let needs = worker.missing(SELF, inputs).await?;
        let to_send: u64 =
            needs.iter().map(|n| sizes.get(&n.digest).map_or(0, |size| size.saturating_sub(n.have))).sum();
        report.transfer_bytes = Some(diff.transfer_bytes.saturating_add(to_send));
        let required = diff.required_bytes.saturating_add(to_send);
        if required > diff.free_bytes {
            let message = "The worker does not have enough free space for this shot. Free some space there.";
            report.errors.push(
                preflight(ErrorCode::InsufficientDisk, message)
                    .versions(format!("{required} bytes"), format!("{} bytes", diff.free_bytes)),
            );
        }
        Ok(())
    }
}

/// Whether the worker lets this device submit. That a shot has to be approved
/// is no error, because submitting it is how to ask.
fn check_submitting(info: &WorkerInfo, report: &mut ValidationReport) {
    match info.permissions.get(Permission::SubmitRenders) {
        Grant::Allow => {}
        Grant::Ask => report.warnings.push(
            "The worker's user has to approve this shot. Submit it to ask. Until then it fails with \
             AUTHORIZATION_REQUIRED. Retry the job after the approval."
                .into(),
        ),
        Grant::Deny => {
            let message =
                "The worker does not allow this device to submit renders. Its user can change that.";
            report.errors.push(preflight(ErrorCode::PermissionDenied, message));
        }
    }
}

fn bind_profile(store: &Store, manifest: &ShotManifest) -> Result<ProfileRevision> {
    let revision = store.db.profile(&manifest.profile).map_err(|e| e.at(Stage::Preflight))?;
    if revision.spec.renderer != manifest.renderer {
        let message = format!("The profile '{}' is for another renderer than the shot.", revision.spec.name);
        return Err(preflight(ErrorCode::ProfileMismatch, message)
            .versions(&manifest.renderer, &revision.spec.renderer));
    }
    Ok(revision)
}

struct Prepared {
    jobs: Vec<NewJob>,
    default_project: String,
    output_dir: String,
    /// Keep the inputs until the jobs are recorded.
    _holds: Vec<Hold>,
}

fn prepare(store: &Store, request: Request, worker: &WorkerTarget) -> Result<Prepared> {
    let base = open_base(&request.base_dir)?;
    let output = absolute_dir(&request.output_dir, "output_dir")?;
    // Bound once, so an edit in between cannot split a batch.
    let revision = bind_profile(store, &request.shots[0])?;
    let mut inputs =
        Inputs { base: &base, store: Some(&store.objects), known: HashMap::new(), holds: Vec::new() };
    let mut read = Vec::new();
    let mut facts = None;
    for shot in &request.shots {
        if shot.renderer != revision.spec.renderer {
            bind_profile(store, shot)?;
        }
        shot.export(&revision.spec.export)?;
        if let Some((extension, data)) = scene::of(shot).filter(|(extension, _)| extension.required) {
            if facts.is_none() {
                let objects = ProfileObjects(store.objects.clone());
                facts = Some(Facts::load(&revision.spec, &objects, &Limits::default())?);
            }
            let facts = facts.as_ref().expect("they were just loaded");
            let mut found = ValidationReport::default();
            check_scene(&revision.spec, facts, &data, extension.required, &mut found);
            reject(found.errors)?;
        }
        let inputs = inputs.read_all(shot)?;
        scene::check_sizes(&inputs)?;
        read.push(inputs);
    }

    let output = std::fs::create_dir_all(&output).and_then(|()| std::fs::canonicalize(&output));
    let output = output.map_err(|e| publish::failed(&e).at(Stage::Preflight).retryable(false))?;
    let output = output.to_str().ok_or_else(|| {
        Error::invalid("The output directory's name is not valid Unicode. Choose another directory.")
    })?;
    let label = request.output_label.unwrap_or(request.output_dir);
    let jobs = request.shots.into_iter().zip(read).map(|(manifest, inputs)| NewJob {
        input_digest: input_digest(&manifest, &inputs),
        manifest,
        inputs,
        profile_revision: revision.digest.clone(),
        worker: worker.clone(),
        output_dir: output.to_owned(),
        output_label: Some(label.clone()),
    });
    Ok(Prepared {
        jobs: jobs.collect(),
        default_project: Digest::of(base.as_os_str().as_encoded_bytes()).to_string(),
        output_dir: output.to_owned(),
        _holds: inputs.holds,
    })
}

/// Whether the store will answer with an earlier submission or a conflict.
/// The members of a batch are jobs too, so its first shot is enough.
fn is_known(store: &Store, project: &str, first: &NewJob) -> Result<bool> {
    let filter = JobFilter {
        project: Some(project.to_owned()),
        external_id: Some(first.manifest.external_id.clone()),
        ..Default::default()
    };
    Ok(!store.db.jobs(&filter)?.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn everything_about_a_scene_is_part_of_a_jobs_identity() {
        let digest = |path: &str, value: Value, cast: &str| {
            let mut manifest = json!({
                "schema_version": 1, "external_id": "a", "renderer": RENDERER_FLASHBACK, "profile": "p",
                "inputs": {"replay": "a.zip", "editor_state": "b.json"},
                "settings": {"width": 64, "height": 128, "fps": 20, "start_tick": 0, "end_tick": 20, "audio": true},
                "output": {"filename": "a.mp4", "format": "mp4"},
                "extensions": {"dev.frameport.scene": {
                    "version": 1, "required": true, "assets": {"cast": "cast.tsv"},
                    "data": {"provider": "a.b", "provider_api": 1, "options": {"speed": 1, "crowd": true}}
                }}
            });
            *manifest.pointer_mut(&format!("/extensions/dev.frameport.scene{path}")).unwrap() = value;
            let manifest = ShotManifest::parse(&manifest.to_string()).unwrap();
            let input = |text: &str| InputRef {
                digest: Digest::of(text.as_bytes()),
                size: text.len() as u64,
                filename: "f".into(),
            };
            let inputs = input_paths(&manifest).into_keys().map(|name| {
                let content = if name.starts_with("ext/") { cast } else { name.as_str() };
                (name.clone(), input(content))
            });
            input_digest(&manifest, &inputs.collect())
        };
        let same = digest("/version", json!(1), "cast");
        assert_eq!(digest("/data/options", json!({"crowd": true, "speed": 1}), "cast"), same);
        // Only what a file contains counts, not where it is.
        assert_eq!(digest("/assets/cast", json!("elsewhere/other.tsv"), "cast"), same);
        for (path, value) in [
            ("/data/options/speed", json!(2)),
            ("/data/provider", json!("a.c")),
            ("/data/provider_api", json!(2)),
            ("/version", json!(2)),
            ("/required", json!(false)),
            ("/assets", json!({"actors": "cast.tsv"})),
        ] {
            assert_ne!(digest(path, value, "cast"), same, "{path}");
        }
        assert_ne!(digest("/version", json!(1), "another cast"), same);
    }

    #[test]
    fn inputs_stay_stored_while_more_are_read() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("home")).unwrap();
        for (file, content) in [("a.zip", "a replay"), ("b.zip", "another one")] {
            std::fs::write(dir.path().join(file), content).unwrap();
        }
        let manifest = json!({
            "schema_version": 1, "external_id": "a", "renderer": "simulated", "profile": "p",
            "inputs": {"replay": "a.zip", "editor_state": "b.zip"},
            "settings": {"width": 64, "height": 128, "fps": 20, "start_tick": 0, "end_tick": 20, "audio": true},
            "output": {"filename": "a.mp4", "format": "mp4"}
        });
        let manifest = ShotManifest::parse(&manifest.to_string()).unwrap();
        let base = std::fs::canonicalize(dir.path()).unwrap();
        let mut inputs =
            Inputs { base: &base, store: Some(&store.objects), known: HashMap::new(), holds: Vec::new() };
        let first = inputs.read(&manifest, "replay", "a.zip").unwrap();
        // Another render needs space before the second file is read.
        store.objects.evict(0).unwrap();
        inputs.read(&manifest, "editor_state", "b.zip").unwrap();
        assert!(store.objects.contains(&first.digest, first.size).unwrap());
        drop(inputs);
        assert_eq!(store.objects.evict(0).unwrap().objects, 0);
    }
}
