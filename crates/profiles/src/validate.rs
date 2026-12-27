//! Checks a profile without a worker.

use crate::{
    Limits, PROFILE_SCHEMA_VERSION,
    diff::{config_bytes, left_to_worker},
    euphoria,
    mods::{self, ModMetadata},
    objects::{Locate, ObjectStore, is_worker_provided, pack_name, source},
    preflight, settings,
    shader::{self, ShaderPackInfo},
    version::{self, Predicate, Version},
};
use frameport_core::{
    Digest, Error, ErrorCode, Result,
    manifest::ValidationReport,
    paths,
    profile::{ContentSource, EncoderPolicy, ModEntry, PackContent, ProfileSpec},
};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    ops::RangeInclusive,
};

const TEXT_EXTENSIONS: &[&str] =
    &["cfg", "conf", "ini", "json", "json5", "jsonc", "properties", "toml", "txt", "yaml", "yml"];
const MAX_CONFIG_BYTES: usize = 1 << 20;
/// For all files together. A worker stores this text with every revision.
const MAX_CONFIG_TOTAL: u64 = 4 << 20;

/// What the profile's own files say about themselves.
#[derive(Clone, Debug, Default)]
pub struct Facts {
    pub mods: HashMap<Digest, ModMetadata>,
    pub shader: Option<ShaderPackInfo>,
    /// Why a mod cannot patch the shader pack. Apart from the other problems,
    /// because a pack and the mod can only be replaced one after the other.
    pub patch_problem: Option<Error>,
}

impl Facts {
    /// Reads the enabled mods and shader pack. Content that only exists on a
    /// worker is left out, and `validate` lists it as unverified.
    pub fn load(spec: &ProfileSpec, store: &dyn ObjectStore, limits: &Limits) -> Result<Self> {
        let mut facts = Self::default();
        for m in spec.mods.iter().filter(|m| m.enabled && !is_worker_provided(m)) {
            let metadata = mods::read_mod(&store.path(&m.asset.digest)?, limits)?;
            facts.mods.insert(m.asset.digest.clone(), metadata);
        }
        if let Some(shader) = spec.shader.as_ref().filter(|s| s.enabled)
            && !matches!(source(&shader.content), ContentSource::WorkerProvided { .. })
        {
            let locate: Locate = &|d| store.path(d);
            match euphoria::patcher(spec) {
                None => facts.shader = Some(shader::read_pack(&shader.content, locate)?),
                Some(m) if is_worker_provided(m) => {}
                Some(m) => match euphoria::view(&shader.content, Some(&store.path(&m.asset.digest)?), locate)
                {
                    Ok(view) => facts.shader = Some(view.info),
                    Err(e) => facts.patch_problem = Some(e),
                },
            }
        }
        Ok(facts)
    }
}

/// Reports every problem at once.
pub fn validate(spec: &ProfileSpec, facts: &Facts) -> ValidationReport {
    let mut report = ValidationReport::default();
    check_basics(spec, &mut report.errors);
    check_game(spec, &mut report.errors);
    check_config_files(spec, &mut report.errors);
    check_shown(spec, &mut report.errors);
    check_packs(spec, facts, &mut report);
    check_mods(spec, facts, &mut report);
    report.valid = report.errors.is_empty();
    report
}

/// Structure, names and paths only. A worker runs this on a received revision
/// before it shows any of it to its user.
pub fn check_structure(spec: &ProfileSpec) -> Result<()> {
    let mut report = ValidationReport::default();
    check_basics(spec, &mut report.errors);
    check_game(spec, &mut report.errors);
    check_config_files(spec, &mut report.errors);
    check_shown(spec, &mut report.errors);
    check_file_names(spec, &mut report.errors);
    report.errors.into_iter().next().map_or(Ok(()), Err)
}

fn invalid(message: impl Into<String>) -> Error {
    preflight(ErrorCode::InvalidInput, message)
}

fn unsupported(message: impl Into<String>) -> Error {
    preflight(ErrorCode::UnsupportedSetting, message)
}

fn check_basics(spec: &ProfileSpec, errors: &mut Vec<Error>) {
    if spec.schema_version != PROFILE_SCHEMA_VERSION {
        errors.push(
            preflight(ErrorCode::UnsupportedVersion, "This profile version is not supported.")
                .versions(PROFILE_SCHEMA_VERSION.to_string(), spec.schema_version.to_string()),
        );
    }
    let name = &spec.name;
    let allowed = |c: char| c.is_alphanumeric() || " ._-".contains(c);
    if name.is_empty()
        || name.chars().count() > 64
        || !name.starts_with(char::is_alphanumeric)
        || name.ends_with([' ', '.'])
        || !name.chars().all(allowed)
    {
        errors.push(invalid(
            "A profile name needs 1 to 64 letters, digits, spaces, dots, dashes or underscores, \
             and starts with a letter or digit.",
        ));
    }
    if name.starts_with(frameport_core::ProfileId::PREFIX) {
        errors.push(invalid("A profile name cannot start with 'prof_'. Profile IDs use that prefix."));
    }
    if spec.renderer.is_empty() {
        errors.push(invalid("The profile needs a renderer."));
    }

    let runtime = &spec.runtime;
    if let Err(e) = settings::known_minecraft(&runtime.minecraft) {
        errors.push(e);
    }
    if matches!(Version::parse(&runtime.fabric_loader), Version::Other(_)) {
        errors.push(invalid(format!("'{}' is not a Fabric Loader version.", runtime.fabric_loader)));
    }
    range(errors, "The Java version", Some(runtime.java_major), 17..=99);
    range(errors, "The memory limit in MiB", Some(runtime.memory_mb), 1024..=131_072);

    let export = &spec.export;
    for (what, value) in [("The export width", export.width), ("The export height", export.height)] {
        if !(2..=16_384).contains(&value) || value % 2 != 0 {
            errors.push(unsupported(format!("{what} must be an even number from 2 to 16384.")));
        }
    }
    if !(1.0..=1000.0).contains(&export.fps) {
        errors.push(unsupported("The export frame rate must be between 1 and 1000."));
    }
    range(errors, "The export bitrate", Some(export.bitrate), 100_000..=1_000_000_000);
    range(errors, "The number of warmup frames", Some(export.warmup_frames), 0..=10_000);
    if let EncoderPolicy::Exact(encoder) = &export.encoder
        && (encoder.is_empty()
            || !encoder.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'))
    {
        errors.push(invalid(format!("'{encoder}' is not an encoder name.")));
    }
}

fn range(errors: &mut Vec<Error>, what: &str, value: Option<u32>, allowed: RangeInclusive<u32>) {
    if let Some(value) = value.filter(|v| !allowed.contains(v)) {
        let (low, high) = allowed.into_inner();
        errors.push(
            unsupported(format!("{what} must be from {low} to {high}."))
                .versions(format!("{low} to {high}"), value.to_string()),
        );
    }
}

fn check_game(spec: &ProfileSpec, errors: &mut Vec<Error>) {
    let game = &spec.game;
    range(errors, "Render distance", game.render_distance, 2..=32);
    range(errors, "Simulation distance", game.simulation_distance, 5..=32);
    range(errors, "Biome blend", game.biome_blend, 0..=7);
    range(errors, "GUI scale", game.gui_scale, 0..=16);
    if game.entity_distance.is_some_and(|v| !(0.5..=5.0).contains(&v)) {
        errors.push(unsupported("Entity distance must be between 0.5 and 5."));
    }
    let named = [
        ("Graphics", &game.graphics, ["fast", "fancy", "fabulous"]),
        ("Clouds", &game.clouds, ["off", "fast", "fancy"]),
        ("Particles", &game.particles, ["all", "decreased", "minimal"]),
    ];
    for (what, value, allowed) in named {
        if let Some(value) = value.as_deref().filter(|v| !allowed.contains(v)) {
            errors.push(
                unsupported(format!("{what} must be {}, {} or {}.", allowed[0], allowed[1], allowed[2]))
                    .versions(allowed.join(", "), value),
            );
        }
    }
}

fn check_config_files(spec: &ProfileSpec, errors: &mut Vec<Error>) {
    if config_bytes(spec) > MAX_CONFIG_TOTAL {
        errors.push(
            preflight(ErrorCode::LimitExceeded, "The profile's config files are too large together.")
                .versions(format!("{MAX_CONFIG_TOTAL} bytes"), format!("{} bytes", config_bytes(spec))),
        );
    }
    let mut seen = HashSet::new();
    for (path, text) in &spec.config_files {
        if let Err(e) = paths::check_relative(path) {
            errors.push(e);
            continue;
        }
        let lower = path.to_lowercase();
        let extension = lower.rsplit_once('.').map_or("", |(_, e)| e);
        let in_config = path.starts_with("config/") && TEXT_EXTENSIONS.contains(&extension);
        let beside_shader =
            path.strip_prefix("shaderpacks/").is_some_and(|f| !f.contains('/') && f.ends_with(".txt"));
        if !in_config && !beside_shader {
            errors.push(preflight(
                ErrorCode::UnsafePath,
                format!("'{path}' cannot be set. Use text files in config/ or .txt files in shaderpacks/."),
            ));
        }
        // File systems disagree about which other letters are the same, so the
        // names below could not be compared reliably.
        if in_config && !path.is_ascii() {
            errors.push(preflight(
                ErrorCode::UnsafePath,
                format!("'{path}' cannot be set. Names in config/ need plain ASCII characters."),
            ));
        }
        // It rewrites the requirements checked below.
        if lower == "config/fabric_loader_dependencies.json" {
            errors.push(unsupported("Fabric's dependency override file cannot be part of a profile."));
        }
        if text.len() > MAX_CONFIG_BYTES || text.contains('\0') {
            errors.push(preflight(
                ErrorCode::LimitExceeded,
                format!("'{path}' must be text of at most 1 MiB."),
            ));
        }
        if !seen.insert(lower) {
            errors.push(preflight(
                ErrorCode::UnsafePath,
                format!("'{path}' conflicts with another file name."),
            ));
        }
    }
}

/// Names, versions and sources a person sees when asked for approval.
fn check_shown(spec: &ProfileSpec, errors: &mut Vec<Error>) {
    let plain = |text: &str| (1..=255).contains(&text.len()) && !text.chars().any(paths::is_deceptive);
    let plain_source = |source: &ContentSource| match source {
        ContentSource::Modrinth { project_id, version_id } => [project_id, version_id]
            .iter()
            .all(|id| (1..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_graphic())),
        ContentSource::Local { label } | ContentSource::WorkerProvided { label } => plain(label),
    };
    for m in &spec.mods {
        if !mods::valid_id(&m.id) {
            errors.push(invalid(
                "A mod ID needs 2 to 64 lowercase letters, digits, dashes or underscores, \
                 and starts with a letter.",
            ));
        } else if !plain(&m.version) || !plain_source(&m.asset.source) {
            errors.push(invalid(format!(
                "The version or source of {} is empty, too long or has characters that cannot be shown.",
                m.id
            )));
        }
    }
    let shader = spec.shader.iter().map(|s| &s.content);
    if !shader
        .chain(spec.resource_packs.iter().map(|p| &p.content))
        .all(|content| plain(pack_name(content)) && plain_source(source(content)))
    {
        errors.push(invalid(
            "The name or source of a pack is empty, too long or has characters that cannot be shown.",
        ));
    }
}

/// Everything that becomes a file or folder name in the instance.
fn check_file_names(spec: &ProfileSpec, errors: &mut Vec<Error>) {
    let mut claim = |folder: &str, name: &str, extension: &str, seen: &mut HashSet<String>| {
        if let Err(e) = paths::check_file_name(name) {
            errors.push(e);
        } else if !name.to_lowercase().ends_with(extension) {
            errors.push(invalid(format!("'{name}' must end in {extension}.")));
        } else if !seen.insert(name.to_lowercase()) {
            errors.push(preflight(
                ErrorCode::UnsafePath,
                format!("Two files in {folder} are called '{name}'."),
            ));
        }
    };
    let mut jars = HashSet::new();
    for m in spec.mods.iter().filter(|m| m.enabled) {
        claim("mods", &m.asset.filename, ".jar", &mut jars);
    }
    let mut packs = HashSet::new();
    let shader = spec.shader.iter().filter(|s| s.enabled).map(|s| ("shaderpacks", &s.content));
    let resources = spec.resource_packs.iter().filter(|p| p.enabled).map(|p| ("resourcepacks", &p.content));
    for (folder, content) in shader.chain(resources) {
        let mut unique = HashSet::new();
        // The two folders do not share names.
        let seen = if folder == "shaderpacks" { &mut unique } else { &mut packs };
        match content {
            PackContent::Zip { asset } => claim(folder, &asset.filename, ".zip", seen),
            PackContent::Folder { name, .. } => claim(folder, name, "", seen),
        }
    }
    for content in spec
        .shader
        .iter()
        .filter(|s| s.enabled)
        .map(|s| &s.content)
        .chain(spec.resource_packs.iter().filter(|p| p.enabled).map(|p| &p.content))
    {
        let PackContent::Folder { name, files, .. } = content else { continue };
        let mut seen = HashSet::new();
        for file in files {
            if let Err(e) = paths::check_relative(&file.path) {
                errors.push(e);
            } else if !seen.insert(file.path.to_lowercase()) {
                errors.push(preflight(
                    ErrorCode::UnsafePath,
                    format!("'{}' in {name} conflicts with another file name.", file.path),
                ));
            }
        }
    }
}

fn check_packs(spec: &ProfileSpec, facts: &Facts, report: &mut ValidationReport) {
    check_file_names(spec, &mut report.errors);
    let Some(shader) = spec.shader.as_ref().filter(|s| s.enabled) else { return };
    let iris = spec.mods.iter().find(|m| m.id == "iris");
    if !iris.is_some_and(|m| m.enabled) {
        report.errors.push(preflight(
            ErrorCode::DependencyMissing,
            match iris {
                Some(_) => "The shader pack needs Iris, which is disabled in this profile.",
                None => "The shader pack needs Iris. Add it to the profile's mods.",
            },
        ));
    }
    report.errors.extend(facts.patch_problem.clone());
    match &facts.shader {
        Some(info) => {
            report.errors.extend(info.resolve(shader.preset.as_deref(), &shader.options).1);
            report.warnings.extend(info.warnings.iter().cloned());
        }
        None if shader.preset.is_some() || !shader.options.is_empty() => report.unverified.push(format!(
            "The settings of '{}' can only be checked on the worker.",
            pack_name(&shader.content)
        )),
        None => {}
    }
}

struct Candidate<'a> {
    version: Version,
    /// Top-level mod that brings it in.
    owner: &'a str,
}

type Available<'a> = BTreeMap<&'a str, Vec<Candidate<'a>>>;

fn collect<'a>(metadata: &'a ModMetadata, owner: &'a str, out: &mut Available<'a>) {
    for id in std::iter::once(&metadata.id).chain(&metadata.provides) {
        out.entry(id).or_default().push(Candidate { version: Version::parse(&metadata.version), owner });
    }
    for nested in &metadata.nested {
        collect(nested, owner, out);
    }
}

fn check_mods(spec: &ProfileSpec, facts: &Facts, report: &mut ValidationReport) {
    let mut ids = HashSet::new();
    for m in &spec.mods {
        if !ids.insert(m.id.as_str()) {
            report.errors.push(invalid(format!("{} is listed more than once.", m.id)));
        }
    }
    let enabled: Vec<&ModEntry> = spec.mods.iter().filter(|m| m.enabled).collect();
    for (_, name) in left_to_worker(spec) {
        report
            .warnings
            .push(format!("{name} is not in this profile. The worker's installed version will be used."));
    }

    let mut available = Available::new();
    let mut builtin = |id: &'static str, version: Version| {
        available.insert(id, vec![Candidate { version, owner: id }]);
    };
    if let Some(version) = version::minecraft(&spec.runtime.minecraft) {
        builtin("minecraft", version);
    }
    builtin("fabricloader", Version::parse(&spec.runtime.fabric_loader));
    builtin("java", Version::parse(&spec.runtime.java_major.to_string()));
    for m in &enabled {
        match facts.mods.get(&m.asset.digest) {
            Some(metadata) => {
                if metadata.id != m.id || metadata.version != m.version {
                    report.errors.push(
                        preflight(
                            ErrorCode::ProfileMismatch,
                            format!("The JAR listed as {} is a different mod.", m.id),
                        )
                        .versions(
                            format!("{} {}", m.id, m.version),
                            format!("{} {}", metadata.id, metadata.version),
                        ),
                    );
                }
                report.warnings.extend(metadata.warnings.iter().cloned());
                if metadata.client {
                    collect(metadata, &m.id, &mut available);
                }
            }
            None => {
                available
                    .entry(&m.id)
                    .or_default()
                    .push(Candidate { version: Version::parse(&m.version), owner: &m.id });
                report.unverified.push(format!("What {} requires can only be checked on the worker.", m.id));
            }
        }
    }

    for (m, metadata) in enabled.iter().filter_map(|m| Some((m, facts.mods.get(&m.asset.digest)?))) {
        if !metadata.client {
            continue;
        }
        for (id, ranges) in &metadata.depends {
            check_dependency(spec, m, id, ranges, &available, report);
        }
        for (id, ranges) in &metadata.breaks {
            let Some(found) = available.get(id.as_str()) else { continue };
            // With several bundled copies the loader can still pick a good one.
            if let Some(first) = found.first().filter(|_| found.iter().all(|c| accepts(ranges, &c.version))) {
                report.errors.push(
                    preflight(
                        ErrorCode::ProfileMismatch,
                        format!(
                            "{} does not work with {id} {}{}.",
                            m.id,
                            first.version,
                            via(id, first.owner)
                        ),
                    )
                    .versions(format!("not {}", ranges.join(" or ")), first.version.to_string()),
                );
            }
        }
    }
}

fn accepts(ranges: &[String], version: &Version) -> bool {
    ranges.iter().any(|r| Predicate::parse(r).is_ok_and(|p| p.matches(version)))
}

fn via(id: &str, owner: &str) -> String {
    if id == owner { String::new() } else { format!(" (from {owner})") }
}

fn check_dependency(
    spec: &ProfileSpec,
    m: &ModEntry,
    id: &str,
    ranges: &[String],
    available: &Available,
    report: &mut ValidationReport,
) {
    let wanted = ranges.join(" or ");
    let Some(found) = available.get(id) else {
        // Fabric Loader bundles this one, in a version the profile cannot know.
        if id == "mixinextras" || id == "minecraft" {
            report.unverified.push(format!("{} needs {id} {wanted}, which was not checked.", m.id));
            return;
        }
        // Fabric API is also known under its old ID.
        let own_id = if id == "fabric" { "fabric-api" } else { id };
        if left_to_worker(spec).any(|(own, _)| own == own_id) {
            report.unverified.push(format!(
                "{} needs {id} {wanted}. The worker's installed version was not checked.",
                m.id
            ));
            return;
        }
        let disabled = spec.mods.iter().any(|other| other.id == id);
        let message = match disabled {
            true => format!("{} needs {id}, which is disabled in this profile.", m.id),
            false => format!("{} needs {id}. Add it to the profile's mods.", m.id),
        };
        report.errors.push(preflight(ErrorCode::DependencyMissing, message).versions(wanted, "none"));
        return;
    };
    if !found.iter().any(|c| accepts(ranges, &c.version)) {
        let versions: Vec<_> = found.iter().map(|c| c.version.to_string()).collect();
        report.errors.push(
            preflight(ErrorCode::DependencyMissing, format!("{} needs a different version of {id}.", m.id))
                .versions(wanted, versions.join(", ")),
        );
    }
}
