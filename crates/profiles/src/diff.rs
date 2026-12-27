//! Compares a revision with what a worker has. Pure: nothing is read or changed.

use crate::objects::{FLASHBACK_ID, InstalledContent, is_worker_provided, pack_digest, pack_name, source};
use frameport_core::{
    Digest, Error, ErrorCode, FLASHBACK_VERSION, RENDERER_FLASHBACK, Result, Stage,
    peer::{Grant, Permission, Permissions, RendererInfo},
    profile::{
        ApprovalNeed, AssetRef, ContentSource, DiffReport, EncoderPolicy, MissingAsset, ModEntry,
        PackContent, ProfileRevision, ProfileSpec, RestartNeed, VideoCodec,
    },
};
use std::collections::{BTreeMap, BTreeSet, HashSet};

/// The runtime a worker can start Minecraft with.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InstalledRuntime {
    pub minecraft: BTreeSet<String>,
    pub fabric_loader: BTreeSet<String>,
    pub java_major: BTreeSet<u32>,
    /// Most memory the owner of the worker allows, in MiB.
    pub max_memory_mb: Option<u32>,
}

/// Everything `diff` needs to know about a worker.
#[derive(Clone, Debug, Default)]
pub struct WorkerState {
    /// Objects already in the worker's store.
    pub present: BTreeSet<Digest>,
    /// What the worker's owner approved for this controller.
    pub authorized: Vec<ApprovalNeed>,
    pub permissions: Permissions,
    /// Mods and packs from the worker's own installation.
    pub installed: Vec<InstalledContent>,
    /// `None` for renderers that do not start Minecraft.
    pub runtime: Option<InstalledRuntime>,
    pub renderers: Vec<RendererInfo>,
    pub free_bytes: u64,
    /// Revision that is active now.
    pub active: Option<ProfileRevision>,
}

/// Objects a controller has to provide, with their sizes. Unlike
/// `ProfileSpec::assets` this leaves out content that must not be sent.
pub fn transferable_assets(spec: &ProfileSpec) -> BTreeMap<Digest, u64> {
    let mut out = spec.assets();
    let mut remote: HashSet<&Digest> = HashSet::new();
    let mut ours: HashSet<&Digest> = HashSet::new();
    for item in items(spec) {
        if item.worker_provided {
            remote.insert(item.digest)
        } else {
            ours.insert(item.digest)
        };
    }
    out.retain(|digest, _| ours.contains(digest) || !remote.contains(digest));
    // Not under another name either.
    for m in spec.mods.iter().filter(|m| m.id == FLASHBACK_ID) {
        out.remove(&m.asset.digest);
    }
    out
}

/// Size of the text a profile puts into the instance.
pub fn config_bytes(spec: &ProfileSpec) -> u64 {
    spec.config_files.iter().map(|(path, text)| (path.len() + text.len()) as u64).sum()
}

struct Item<'a> {
    digest: &'a Digest,
    size: u64,
    label: String,
    source: &'a ContentSource,
    worker_provided: bool,
}

fn packs(spec: &ProfileSpec) -> impl Iterator<Item = (Permission, &PackContent)> {
    let shader = spec.shader.iter().filter(|s| s.enabled).map(|s| (Permission::SyncShaders, &s.content));
    let resources =
        spec.resource_packs.iter().filter(|p| p.enabled).map(|p| (Permission::SyncResourcePacks, &p.content));
    shader.chain(resources)
}

fn mods(spec: &ProfileSpec) -> impl Iterator<Item = &ModEntry> {
    spec.mods.iter().filter(|m| m.enabled)
}

fn items(spec: &ProfileSpec) -> Vec<Item<'_>> {
    fn whole(asset: &AssetRef, label: String, worker_provided: bool) -> Item<'_> {
        Item { digest: &asset.digest, size: asset.size, label, source: &asset.source, worker_provided }
    }
    let mut out: Vec<Item> = mods(spec)
        .map(|m| whole(&m.asset, format!("{} {}", m.id, m.version), is_worker_provided(m)))
        .collect();
    for (_, content) in packs(spec) {
        let worker_provided = matches!(source(content), ContentSource::WorkerProvided { .. });
        match content {
            PackContent::Zip { asset } => out.push(whole(asset, asset.filename.clone(), worker_provided)),
            PackContent::Folder { name, files, source } => out.extend(files.iter().map(|f| Item {
                digest: &f.digest,
                size: f.size,
                label: format!("{name}/{}", f.path),
                source,
                worker_provided,
            })),
        }
    }
    out
}

/// Settings a controller asks a worker to change, as one approvable unit.
fn settings_digest(spec: &ProfileSpec) -> Option<Digest> {
    let shader = spec.shader.as_ref().filter(|s| s.enabled).map(|s| (&s.preset, &s.options));
    let plain_shader = shader.is_none_or(|(preset, options)| preset.is_none() && options.is_empty());
    if spec.game == Default::default() && spec.config_files.is_empty() && plain_shader {
        return None;
    }
    let value = (&spec.game, &spec.config_files, shader);
    Some(Digest::of(&serde_json::to_vec(&value).expect("settings serialize")))
}

/// What a controller may not do, and what the worker's owner has to approve.
fn permissions(
    spec: &ProfileSpec,
    permissions: &Permissions,
    authorized: &[ApprovalNeed],
) -> (Vec<ApprovalNeed>, Vec<Error>) {
    let mut approvals: Vec<ApprovalNeed> = Vec::new();
    let mut problems: Vec<Error> = Vec::new();
    let mut ask =
        |permission: Permission, digest: Digest, label: &str, version: &str, source: &ContentSource| {
            match permissions.get(permission) {
                Grant::Allow => {}
                Grant::Ask => {
                    let (label, version, source) = (label.to_owned(), version.to_owned(), source.clone());
                    let need = ApprovalNeed { permission, digest, label, version, source };
                    if !authorized.contains(&need) && !approvals.contains(&need) {
                        approvals.push(need);
                    }
                }
                Grant::Deny => {
                    let what = match permission {
                        Permission::InstallMods => "install mods",
                        Permission::SyncShaders => "send shader packs",
                        Permission::SyncResourcePacks => "send resource packs",
                        Permission::ChangeSettings => "change settings",
                        Permission::SubmitRenders => "submit renders",
                    };
                    let message = format!("The worker does not allow this device to {what}.");
                    if !problems.iter().any(|p| p.message == message) {
                        problems.push(Error::new(ErrorCode::PermissionDenied, Stage::Preflight, message));
                    }
                }
            }
        };
    // The worker's owner already chose to install worker-provided content.
    for m in mods(spec).filter(|m| !is_worker_provided(m)) {
        ask(Permission::InstallMods, m.asset.digest.clone(), &m.id, &m.version, &m.asset.source);
    }
    for (permission, content) in packs(spec) {
        if !matches!(source(content), ContentSource::WorkerProvided { .. }) {
            ask(permission, pack_digest(content), pack_name(content), "", source(content));
        }
    }
    if let Some(digest) = settings_digest(spec) {
        let source = ContentSource::Local { label: spec.name.clone() };
        ask(Permission::ChangeSettings, digest, "Game and shader settings", "", &source);
    }
    (approvals, problems)
}

/// Fails unless everything in the profile is permitted right now. Being cached
/// or having been active before does not count as permission.
pub fn check_authorized(
    spec: &ProfileSpec,
    granted: &Permissions,
    authorized: &[ApprovalNeed],
) -> Result<()> {
    let (approvals, problems) = permissions(spec, granted, authorized);
    if let Some(problem) = problems.into_iter().next() {
        return Err(problem.at(Stage::Prepare));
    }
    if approvals.is_empty() {
        return Ok(());
    }
    let labels: Vec<_> =
        approvals.iter().map(|a| format!("{} {}", a.label, a.version).trim().to_owned()).collect();
    Err(Error::new(
        ErrorCode::AuthorizationRequired,
        Stage::Prepare,
        format!("Approve this content on the worker first: {}.", labels.join(", ")),
    )
    .with_details(serde_json::json!({ "approvals": approvals })))
}

/// The worker's own copy of a mod, matched by ID and exact version.
pub(crate) fn installed_mod<'a>(
    m: &ModEntry,
    installed: &'a [InstalledContent],
) -> Result<&'a InstalledContent> {
    let same_id: Vec<_> = installed.iter().filter(|i| i.id == m.id).collect();
    if let Some(found) = same_id.iter().find(|i| i.version == m.version) {
        return Ok(found);
    }
    let error = |code, message: String| Error::new(code, Stage::Preflight, message);
    Err(match same_id.first() {
        Some(other) => {
            error(ErrorCode::ProfileMismatch, format!("The worker needs a different version of {}.", m.id))
                .versions(&m.version, &other.version)
        }
        None => error(
            ErrorCode::DependencyMissing,
            format!("Install {} {} on the worker. It cannot be sent from here.", m.id, m.version),
        )
        .versions(&m.version, "none"),
    })
}

/// Mods every Flashback render needs, with their names.
pub(crate) const RENDERER_MODS: [(&str, &str); 2] =
    [(FLASHBACK_ID, "Flashback"), ("fabric-api", "Fabric API")];

/// The mods from `RENDERER_MODS` that the profile leaves to the worker.
pub(crate) fn left_to_worker(spec: &ProfileSpec) -> impl Iterator<Item = (&'static str, &'static str)> {
    let needed = if spec.renderer == RENDERER_FLASHBACK { &RENDERER_MODS[..] } else { &[] };
    needed.iter().copied().filter(|(id, _)| !mods(spec).any(|m| m.id == *id))
}

/// The worker's own copies of the mods that the profile leaves to it.
pub(crate) fn own_mods<'a>(
    spec: &ProfileSpec,
    installed: &'a [InstalledContent],
) -> impl Iterator<Item = Result<&'a InstalledContent>> {
    left_to_worker(spec).map(|(id, name)| {
        let Some(found) = installed.iter().find(|i| i.id == id) else {
            return Err(problem(
                ErrorCode::DependencyMissing,
                format!("Install {name} in the Minecraft instance that the worker uses."),
            ));
        };
        // Like the renderer, this ignores build metadata.
        let core = found.version.split('+').next();
        if id == FLASHBACK_ID && core != Some(FLASHBACK_VERSION) {
            return Err(problem(
                ErrorCode::ProfileMismatch,
                format!("Install Flashback {FLASHBACK_VERSION} on the worker. It has another version."),
            )
            .versions(FLASHBACK_VERSION, &found.version));
        }
        Ok(found)
    })
}

/// Reports what the worker needs before it can activate `revision`.
pub fn diff(revision: &ProfileRevision, worker: &WorkerState) -> DiffReport {
    let spec = &revision.spec;
    let (approvals, mut problems) = permissions(spec, &worker.permissions, &worker.authorized);
    let mut substitutions = Vec::new();

    let mut missing: Vec<MissingAsset> = Vec::new();
    let mut listed = HashSet::new();
    let have = |digest: &Digest| {
        worker.present.contains(digest) || worker.installed.iter().any(|i| i.digest == *digest)
    };
    for item in items(spec) {
        if !item.worker_provided && !have(item.digest) && listed.insert(item.digest) {
            missing.push(MissingAsset {
                digest: item.digest.clone(),
                size: item.size,
                label: item.label,
                source: item.source.clone(),
            });
        }
    }
    for m in mods(spec).filter(|m| is_worker_provided(m)) {
        match installed_mod(m, &worker.installed) {
            Ok(found) if found.digest != m.asset.digest => substitutions.push(format!(
                "The worker uses its own {} {} file, which differs from the one in the profile.",
                m.id, m.version
            )),
            Ok(_) => {}
            Err(e) => problems.push(e),
        }
    }
    for (_, content) in packs(spec) {
        // A copy in the store may come from the device that makes this claim.
        let own = |digest: &Digest| worker.installed.iter().any(|i| i.digest == *digest);
        let absent = match content {
            PackContent::Zip { asset } => !own(&asset.digest),
            PackContent::Folder { files, .. } => files.iter().any(|f| !own(&f.digest)),
        };
        if absent && matches!(source(content), ContentSource::WorkerProvided { .. }) {
            problems.push(problem(
                ErrorCode::DependencyMissing,
                format!(
                    "Install the pack '{}' on the worker. It cannot be sent from here.",
                    pack_name(content)
                ),
            ));
        }
    }

    let mut own_bytes = 0;
    // A renderer that is not ready explains by itself what its instance lacks.
    if worker.renderers.iter().any(|r| r.id == spec.renderer && r.available) {
        for own in own_mods(spec, &worker.installed) {
            match own {
                Ok(found) => own_bytes += found.size,
                Err(e) => problems.push(e),
            }
        }
    }

    check_runtime(spec, worker, &mut problems);
    check_export(spec, worker, &mut problems, &mut substitutions);

    let transfer_bytes = missing.iter().map(|m| m.size).sum();
    let unchanged = worker.active.as_ref().is_some_and(|a| a.digest == revision.digest);
    // A new instance holds its own copy of everything the store holds, and the
    // worker keeps the revision with its text.
    let instance_bytes: u64 =
        items(spec).iter().map(|i| i.size).sum::<u64>() + own_bytes + 2 * config_bytes(spec);
    let required_bytes = transfer_bytes + if unchanged { 0 } else { instance_bytes };
    if worker.free_bytes < required_bytes {
        problems.push(
            problem(ErrorCode::InsufficientDisk, "The worker does not have enough free space.")
                .versions(format!("{required_bytes} bytes"), format!("{} bytes", worker.free_bytes)),
        );
    }

    DiffReport {
        ready: missing.is_empty() && approvals.is_empty() && problems.is_empty(),
        missing,
        transfer_bytes,
        approvals,
        problems,
        substitutions,
        free_bytes: worker.free_bytes,
        required_bytes,
        restart: worker.active.as_ref().map_or(RestartNeed::None, |a| restart_need(&a.spec, spec)),
    }
}

fn problem(code: ErrorCode, message: impl Into<String>) -> Error {
    Error::new(code, Stage::Preflight, message)
}

fn check_runtime(spec: &ProfileSpec, worker: &WorkerState, problems: &mut Vec<Error>) {
    let Some(runtime) = &worker.runtime else { return };
    let wanted = &spec.runtime;
    let mut need = |what: &str, wanted: String, available: Vec<String>| {
        if !available.contains(&wanted) {
            let available = if available.is_empty() { "none".into() } else { available.join(", ") };
            let message = format!("The worker needs {what} {wanted}.");
            problems.push(problem(ErrorCode::ProfileMismatch, message).versions(wanted, available));
        }
    };
    need("Minecraft", wanted.minecraft.clone(), runtime.minecraft.iter().cloned().collect());
    need("Fabric Loader", wanted.fabric_loader.clone(), runtime.fabric_loader.iter().cloned().collect());
    need("Java", wanted.java_major.to_string(), runtime.java_major.iter().map(u32::to_string).collect());
    if let Some(max) = runtime.max_memory_mb.filter(|max| wanted.memory_mb > *max) {
        problems.push(
            problem(
                ErrorCode::UnsupportedSetting,
                "The profile asks for more memory than the worker allows.",
            )
            .versions(format!("{} MiB", wanted.memory_mb), format!("{max} MiB")),
        );
    }
}

fn check_export(
    spec: &ProfileSpec,
    worker: &WorkerState,
    problems: &mut Vec<Error>,
    substitutions: &mut Vec<String>,
) {
    let Some(renderer) = worker.renderers.iter().find(|r| r.id == spec.renderer) else {
        problems.push(problem(
            ErrorCode::RendererUnavailable,
            format!("The worker does not have the renderer '{}'.", spec.renderer),
        ));
        return;
    };
    if !renderer.available {
        if renderer.problems.is_empty() {
            problems.push(problem(ErrorCode::RendererUnavailable, "The worker's renderer is not available."));
        }
        problems.extend(renderer.problems.iter().cloned());
    }
    let export = &spec.export;
    if export.width > renderer.max_width || export.height > renderer.max_height {
        problems.push(
            problem(ErrorCode::UnsupportedSetting, "The export size is too large for the worker.").versions(
                format!("{}x{}", export.width, export.height),
                format!("{}x{}", renderer.max_width, renderer.max_height),
            ),
        );
    }
    let names: &[&str] = match export.codec {
        VideoCodec::H264 => &["264"],
        VideoCodec::H265 => &["265", "hevc"],
        VideoCodec::Av1 => &["av1", "librav1e"],
    };
    let suitable: Vec<&str> = renderer
        .encoders
        .iter()
        .map(String::as_str)
        .filter(|e| names.iter().any(|n| e.contains(n)))
        .collect();
    // FFmpeg's software encoders are wrapped libraries, such as libx264.
    let software = |e: &&str| e.starts_with("lib");
    let encoder_problem = |message: String, wanted: String| {
        problem(ErrorCode::UnsupportedSetting, message).versions(wanted, renderer.encoders.join(", "))
    };
    if let EncoderPolicy::Exact(name) = &export.encoder {
        if !suitable.contains(&name.as_str()) {
            problems.push(encoder_problem(format!("The worker cannot encode with '{name}'."), name.clone()));
        }
        return;
    }
    let Some(first) = suitable.first() else {
        // An empty list means the renderer does not say what it uses.
        if !renderer.encoders.is_empty() {
            let codec = format!("{:?}", export.codec);
            problems.push(encoder_problem(format!("The worker has no encoder for {codec}."), codec));
        }
        return;
    };
    match export.encoder {
        EncoderPolicy::PreferSoftware if !suitable.iter().any(software) => {
            substitutions.push(format!("{first} is used because the worker has no software encoder."));
        }
        EncoderPolicy::PreferHardware if suitable.iter().all(software) => {
            substitutions.push(format!("{first} is used because the worker has no hardware encoder."));
        }
        _ => {}
    }
}

/// The least a running client has to do to pick up `next`.
pub fn restart_need(current: &ProfileSpec, next: &ProfileSpec) -> RestartNeed {
    let jars =
        |spec: &ProfileSpec| -> BTreeSet<Digest> { mods(spec).map(|m| m.asset.digest.clone()).collect() };
    // Files next to a shader pack belong to Iris, which reads them on reload.
    let configs = |spec: &ProfileSpec, beside_shader: bool| -> Vec<(String, String)> {
        let all = spec.config_files.iter();
        all.filter(|(path, _)| path.starts_with("shaderpacks/") == beside_shader)
            .map(|(path, text)| (path.clone(), text.clone()))
            .collect()
    };
    if current.runtime != next.runtime
        || current.renderer != next.renderer
        || jars(current) != jars(next)
        || current.game != next.game
        || configs(current, false) != configs(next, false)
    {
        return RestartNeed::RestartClient;
    }
    let shader = |spec: &ProfileSpec| spec.shader.clone().filter(|s| s.enabled);
    let resources = |spec: &ProfileSpec| -> Vec<(String, Digest)> {
        let enabled = spec.resource_packs.iter().filter(|p| p.enabled);
        enabled.map(|p| (pack_name(&p.content).to_owned(), pack_digest(&p.content))).collect()
    };
    if shader(current) != shader(next)
        || resources(current) != resources(next)
        || configs(current, true) != configs(next, true)
    {
        return RestartNeed::ReloadResources;
    }
    RestartNeed::None
}
