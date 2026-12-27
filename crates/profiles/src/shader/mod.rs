//! Finds the settings a shader pack offers.
//!
//! Follows Iris: options are declared in the GLSL files that its programs
//! reach through `#include`, and `shaders.properties` arranges them in screens
//! and presets. Whatever Iris would ignore is reported instead of guessed.

mod glsl;

use crate::{
    archive::{MAX_TEXT_BYTES, corrupt},
    euphoria,
    objects::{Locate, ObjectStore, is_worker_provided, pack_name},
    preflight,
    properties::Properties,
};
use frameport_core::{
    Error, ErrorCode, Result,
    api::{ShaderOption, ShaderReport, ShaderSettings},
    profile::{PackContent, ProfileSpec},
};
use glsl::{Declaration, Line};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fs::File,
    io::Read,
};
use zip::ZipArchive;

/// `ShaderOption::screen` for options on a pack's first settings page.
pub const MAIN_SCREEN: &str = "Main";
const MAX_SOURCE_BYTES: u64 = 256 << 20;
/// Limits for hostile packs. Real ones stay far below them.
const MAX_NESTING: usize = 32;
const MAX_WARNINGS: usize = 200;
const MAX_OPTIONS: usize = 10_000;
/// Characters of a label, a screen name or a name inside a warning.
const MAX_LABEL: usize = 100;
/// Presets include each other, so their size is not bound by the file's size.
const MAX_PRESET_BYTES: usize = 32 << 20;

fn too_complex() -> Error {
    preflight(ErrorCode::LimitExceeded, "The shader pack has too many options or presets.")
}

/// Keeps the first `MAX_WARNINGS` in alphabetical order. A hostile pack can
/// cause millions.
#[derive(Default)]
struct Warnings(BTreeSet<String>);

impl Warnings {
    fn push(&mut self, text: String) {
        self.0.insert(text);
        if self.0.len() > MAX_WARNINGS {
            self.0.pop_last();
        }
    }
}

fn clip(text: &str) -> &str {
    text.char_indices().nth(MAX_LABEL).map_or(text, |(end, _)| &text[..end])
}

/// A preset from `shaders.properties`, with nested presets already merged.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Preset {
    pub name: String,
    pub values: BTreeMap<String, String>,
    pub disabled_programs: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ShaderPackInfo {
    /// Every option Iris accepts, in menu order. Those not on a screen come last.
    pub options: Vec<ShaderOption>,
    /// In the order the pack lists them.
    pub presets: Vec<Preset>,
    /// Options the pack wants shown as sliders.
    pub sliders: Vec<String>,
    /// Things in the pack that Iris would ignore or reject.
    pub warnings: Vec<String>,
}

impl ShaderPackInfo {
    /// Options worth showing. Leaves out internal switches that no screen or
    /// preset mentions, such as include guards.
    pub fn controls(&self) -> Vec<ShaderOption> {
        let used = |o: &ShaderOption| {
            o.screen.is_some() || self.presets.iter().any(|p| p.values.contains_key(&o.name))
        };
        self.options.iter().filter(|o| used(o)).cloned().collect()
    }

    /// Final values for a preset with overrides on top, plus everything that
    /// cannot be applied as asked.
    pub fn resolve(
        &self,
        preset: Option<&str>,
        overrides: &BTreeMap<String, String>,
    ) -> (BTreeMap<String, String>, Vec<Error>) {
        let unsupported = |m: String| preflight(ErrorCode::UnsupportedSetting, m);
        let mut values = BTreeMap::new();
        let mut problems = Vec::new();
        if let Some(name) = preset {
            match self.presets.iter().find(|p| p.name == name) {
                Some(found) => values.extend(found.values.clone()),
                None => problems.push(unsupported(format!("The shader pack has no preset called '{name}'."))),
            }
        }
        for (name, value) in overrides {
            match self.options.iter().find(|o| o.name == *name) {
                None => problems.push(unsupported(format!("The shader pack has no option called '{name}'."))),
                Some(option) if !option.values.contains(value) => problems.push(
                    unsupported(format!("Shader option '{name}' does not accept '{value}'."))
                        .versions(option.values.join(", "), value),
                ),
                Some(_) => {
                    values.insert(name.clone(), value.clone());
                }
            }
        }
        (values, problems)
    }

    /// Splits an existing Iris settings file into values this pack accepts and
    /// the names of entries it does not know.
    pub fn read_settings(&self, text: &str) -> (BTreeMap<String, String>, Vec<String>) {
        let file = Properties::parse(text);
        let mut values = BTreeMap::new();
        let mut unknown = Vec::new();
        for (name, value) in file.entries() {
            let known = self.options.iter().any(|o| o.name == name && o.values.iter().any(|v| v == value));
            if euphoria::is_mark(name) {
                // Written anew for the version of the mod that is used.
            } else if known {
                values.insert(name.to_owned(), value.to_owned());
            } else {
                unknown.push(name.to_owned());
            }
        }
        (values, unknown)
    }
}

/// What the shader pack of a profile offers, and what of an existing Iris
/// settings file it can use.
pub fn report(spec: &ProfileSpec, store: &dyn ObjectStore, settings: Option<&str>) -> Result<ShaderReport> {
    let Some(selection) = &spec.shader else {
        return Err(preflight(ErrorCode::InvalidInput, "The profile has no shader pack."));
    };
    let locate: Locate = &|d| store.path(d);
    // What a worker has installed is not known here.
    let patcher = euphoria::patcher(spec);
    let (own, elsewhere) =
        (patcher.filter(|m| !is_worker_provided(m)), patcher.filter(|m| is_worker_provided(m)));
    let jar = own.map(|m| store.path(&m.asset.digest)).transpose()?;
    let euphoria::View { names, mut info } = euphoria::view(&selection.content, jar.as_deref(), locate)?;
    if elsewhere.is_some() {
        info.warnings.push(
            "Euphoria Patches comes from the worker's own installation. Its options are not listed here."
                .into(),
        );
    }
    let settings = settings.map(|text| {
        let (values, unknown) = info.read_settings(text);
        ShaderSettings { values, unknown }
    });
    Ok(ShaderReport {
        options: info.controls(),
        presets: info.presets.iter().map(|p| p.name.clone()).collect(),
        warnings: info.warnings,
        settings,
        pack: names.as_ref().map_or(pack_name(&selection.content), |n| &n.patched).to_owned(),
        patched_by: names.map(|n| n.label),
    })
}

/// The `shaders/` prefix inside a pack. Some packs wrap it in another folder.
pub(crate) fn find_root(names: &mut dyn Iterator<Item = &str>) -> Option<String> {
    names
        .filter_map(|name| {
            if name.starts_with("shaders/") {
                return Some(String::from("shaders/"));
            }
            name.find("/shaders/").map(|at| name[..at + "/shaders/".len()].to_owned())
        })
        .min_by_key(|root| (root.matches('/').count(), root.clone()))
}

/// Reads the options of a pack whose files `locate` can find.
pub(crate) fn read_pack(content: &PackContent, locate: Locate) -> Result<ShaderPackInfo> {
    let mut budget = MAX_SOURCE_BYTES;
    let mut limited = |reader: &mut dyn Read| -> Result<String> {
        let mut data = Vec::new();
        reader.take(MAX_TEXT_BYTES + 1).read_to_end(&mut data)?;
        let size = data.len() as u64;
        budget = budget.saturating_sub(size);
        if size > MAX_TEXT_BYTES || budget == 0 {
            return Err(preflight(
                ErrorCode::LimitExceeded,
                "The shader pack's source is too large to read.",
            ));
        }
        Ok(String::from_utf8_lossy(&data).into_owned())
    };
    match content {
        PackContent::Folder { files, .. } => {
            let index: BTreeMap<String, _> = files.iter().map(|f| (f.path.clone(), &f.digest)).collect();
            parse(index.keys().cloned().collect(), &mut |name| {
                limited(&mut File::open(locate(index[name])?)?)
            })
        }
        PackContent::Zip { asset } => {
            let mut zip = ZipArchive::new(File::open(locate(&asset.digest)?)?).map_err(corrupt)?;
            let mut index = BTreeMap::new();
            for i in 0..zip.len() {
                let entry = zip.by_index_raw(i).map_err(corrupt)?;
                if entry.is_file() {
                    index.insert(String::from_utf8_lossy(entry.name_raw()).into_owned(), i);
                }
            }
            parse(index.keys().cloned().collect(), &mut |name| {
                limited(&mut zip.by_index(index[name]).map_err(corrupt)?)
            })
        }
    }
}

/// Reads the options of a pack that is already in memory.
pub(crate) fn read_files(files: &BTreeMap<String, Vec<u8>>) -> Result<ShaderPackInfo> {
    parse(files.keys().cloned().collect(), &mut |name| Ok(String::from_utf8_lossy(&files[name]).into_owned()))
}

type ReadText<'a> = &'a mut dyn FnMut(&str) -> Result<String>;

/// `names` are all files in the pack. `read` is only called with those names.
fn parse(names: BTreeSet<String>, read: ReadText) -> Result<ShaderPackInfo> {
    let root = find_root(&mut names.iter().map(String::as_str))
        .ok_or_else(|| preflight(ErrorCode::InvalidInput, "The shader pack has no 'shaders' folder."))?;
    let names: BTreeSet<String> =
        names.iter().filter_map(|n| n.strip_prefix(&root)).map(str::to_owned).collect();
    let mut read = |name: &str| read(&format!("{root}{name}"));

    let mut info = ShaderPackInfo::default();
    let mut warnings = Warnings::default();
    let mut options = find_options(&names, &mut read, &mut warnings)?;
    let mut load = |name: &str| -> Result<Properties> {
        let found = names.iter().find(|n| n.eq_ignore_ascii_case(name));
        Ok(Properties::parse(&found.map(|n| read(n)).transpose()?.unwrap_or_default()))
    };
    let layout = load("shaders.properties")?;
    let labels = load("lang/en_us.lang")?;

    info.presets = read_presets(&layout, &options, &mut warnings)?;
    for (name, placed) in arrange(&layout, &labels, &options, &mut warnings) {
        if let Some(mut option) = options.remove(&name) {
            option.screen = Some(placed);
            info.options.push(option);
        }
    }
    info.options.extend(options.into_values());
    for option in &mut info.options {
        option.label = labels.get(&format!("option.{}", option.name)).map(plain);
    }
    let known: HashSet<&str> = info.options.iter().map(|o| o.name.as_str()).collect();
    let (sliders, unknown): (Vec<_>, Vec<_>) =
        layout.get("sliders").into_iter().flat_map(words).partition(|name| known.contains(name.as_str()));
    info.sliders = sliders;
    for name in unknown {
        warnings.push(format!("Slider '{}' is not an option Iris can change.", clip(&name)));
    }
    info.warnings = warnings.0.into_iter().collect();
    Ok(info)
}

fn words(list: &str) -> impl Iterator<Item = String> + '_ {
    list.split_whitespace().map(str::to_owned)
}

/// Removes Minecraft's `§x` colour codes and shortens very long labels.
fn plain(label: &str) -> String {
    let mut parts = label.split('§');
    let first = parts.next().unwrap_or_default().to_owned();
    let text = parts.fold(first, |out, part| {
        out + part.get(part.chars().next().map_or(0, char::len_utf8)..).unwrap_or("")
    });
    clip(&text).to_owned()
}

fn find_options(
    names: &BTreeSet<String>,
    read: ReadText,
    warnings: &mut Warnings,
) -> Result<BTreeMap<String, ShaderOption>> {
    let mut folders = vec![String::new()];
    let dimensions = match names.contains("dimension.properties") {
        true => Properties::parse(&read("dimension.properties")?),
        false => Properties::default(),
    };
    let listed: Vec<_> = dimensions
        .entries()
        .iter()
        .filter_map(|(k, _)| k.strip_prefix("dimension."))
        .map(str::to_owned)
        .collect();
    if listed.is_empty() {
        folders.extend(["world0", "world-1", "world1"].map(str::to_owned));
    } else {
        folders.extend(listed);
    }
    let mut queue: Vec<String> = names
        .iter()
        .filter(|name| {
            let (folder, file) = name.rsplit_once('/').unwrap_or(("", name));
            folders.iter().any(|f| f == folder) && is_program(file)
        })
        .cloned()
        .collect();

    let mut seen: HashSet<String> = queue.iter().cloned().collect();
    let mut tested = HashSet::new();
    let mut found: BTreeMap<String, Declaration> = BTreeMap::new();
    let mut ambiguous = BTreeSet::new();
    while let Some(name) = queue.pop() {
        let text = read(&name)?;
        for line in text.split(['\n', '\r']).filter_map(glsl::read_line) {
            match line {
                Line::Test(symbol) => {
                    tested.insert(symbol);
                }
                Line::Include(target) => {
                    let target = resolve_include(&name, &target);
                    if !names.contains(&target) {
                        warnings.push(format!(
                            "'{}' includes '{}', which is missing. Iris will not load it.",
                            clip(&name),
                            clip(&target)
                        ));
                    } else if seen.insert(target.clone()) {
                        queue.push(target);
                    }
                }
                Line::Declaration(declaration) => {
                    let (Declaration::Toggle { name, .. } | Declaration::Choice { name, .. }) = &declaration;
                    let name = name.clone();
                    let clash = |old: &Declaration| match (old, &declaration) {
                        (Declaration::Toggle { default: a, .. }, Declaration::Toggle { default: b, .. }) => {
                            a != b
                        }
                        (Declaration::Choice { default: a, .. }, Declaration::Choice { default: b, .. }) => {
                            a != b
                        }
                        _ => true,
                    };
                    if found.get(&name).is_some_and(clash) {
                        ambiguous.insert(name);
                    } else {
                        found.entry(name).or_insert(declaration);
                    }
                }
            }
        }
    }

    let mut out = BTreeMap::new();
    for (name, declaration) in found {
        let (default, values) = match declaration {
            Declaration::Toggle { define: true, .. } if !tested.contains(&name) => continue,
            Declaration::Toggle { default, .. } => (default.to_string(), vec!["true".into(), "false".into()]),
            Declaration::Choice { default, values, .. } => (default, values),
        };
        if ambiguous.contains(&name) {
            warnings.push(format!(
                "Option '{}' has different defaults in different files and cannot be changed.",
                clip(&name)
            ));
            continue;
        }
        out.insert(name.clone(), ShaderOption { name, label: None, default, values, screen: None });
        if out.len() > MAX_OPTIONS {
            return Err(too_complex());
        }
    }
    Ok(out)
}

fn resolve_include(from: &str, target: &str) -> String {
    let mut parts: Vec<&str> = match target.starts_with('/') {
        true => Vec::new(),
        false => from.rsplit_once('/').map(|(dir, _)| dir.split('/').collect()).unwrap_or_default(),
    };
    for part in target.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            part => parts.push(part),
        }
    }
    parts.join("/")
}

/// Whether Iris loads a file with this name as a program of its own.
fn is_program(file: &str) -> bool {
    const NUMBERED: &[&str] = &["setup", "begin", "shadowcomp", "prepare", "deferred", "composite"];
    const SHADOW: &[&str] = &["solid", "cutout", "water", "entities", "lightning", "block"];
    const DISTANT: &[&str] = &["terrain", "water", "generic", "shadow"];
    #[rustfmt::skip]
    const GBUFFERS: &[&str] = &[
        "basic", "line", "textured", "textured_lit", "skybasic", "skytextured", "clouds", "terrain",
        "terrain_solid", "terrain_cutout", "damagedblock", "block", "block_translucent", "beaconbeam", "item",
        "entities", "entities_translucent", "lightning", "particles", "particles_translucent",
        "entities_glowing", "armor_glint", "spidereyes", "hand", "weather", "water", "hand_water",
    ];
    let Some((stem, extension)) = file.rsplit_once('.') else { return false };
    let full_screen = |stem: &str| {
        matches!(stem, "shadow" | "final")
            || NUMBERED.iter().any(|p| {
                stem.strip_prefix(p).is_some_and(|n| {
                    n.is_empty()
                        || (n.len() <= 2 && !n.starts_with('0') && n.bytes().all(|b| b.is_ascii_digit()))
                })
            })
    };
    match extension {
        "vsh" | "tcs" | "tes" | "gsh" | "fsh" => {
            full_screen(stem)
                || [("shadow_", SHADOW), ("dh_", DISTANT), ("gbuffers_", GBUFFERS)]
                    .iter()
                    .any(|(prefix, names)| stem.strip_prefix(prefix).is_some_and(|n| names.contains(&n)))
        }
        "csh" => {
            let base = match stem.as_bytes() {
                [.., b'_', b'a'..=b'z'] => &stem[..stem.len() - 2],
                _ => stem,
            };
            full_screen(base)
        }
        _ => false,
    }
}

fn read_presets(
    layout: &Properties,
    options: &BTreeMap<String, ShaderOption>,
    warnings: &mut Warnings,
) -> Result<Vec<Preset>> {
    let tree: Vec<(&str, Vec<String>)> = layout
        .entries()
        .into_iter()
        .filter_map(|(k, v)| Some((k.strip_prefix("profile.")?, words(v).collect())))
        .collect();
    let index = tree.iter().map(|(name, list)| (*name, list)).collect();
    let mut reader = PresetReader { tree: index, options, warnings, budget: MAX_PRESET_BYTES };
    let mut presets = Vec::new();
    for (name, _) in &tree {
        let mut preset = Preset { name: (*name).to_owned(), ..Default::default() };
        match reader.fill(name, &mut HashSet::new(), &mut preset)? {
            None => presets.push(preset),
            Some(why) => reader
                .warnings
                .push(format!("Preset '{}' cannot be used. {why} Iris will not load it.", clip(name))),
        }
    }
    Ok(presets)
}

struct PresetReader<'a> {
    tree: HashMap<&'a str, &'a Vec<String>>,
    options: &'a BTreeMap<String, ShaderOption>,
    warnings: &'a mut Warnings,
    /// What all presets together may still take.
    budget: usize,
}

impl PresetReader<'_> {
    /// Returns why Iris would reject the preset, if it would.
    fn fill(
        &mut self,
        name: &str,
        included: &mut HashSet<String>,
        preset: &mut Preset,
    ) -> Result<Option<String>> {
        let Some(list) = self.tree.get(name).copied() else {
            return Ok(Some(format!("It includes '{}', which does not exist.", clip(name))));
        };
        for item in list {
            self.budget = self.budget.checked_sub(item.len() + 64).ok_or_else(too_complex)?;
            if let Some(program) = item.strip_prefix("!program.") {
                preset.disabled_programs.push(program.to_owned());
                continue;
            }
            if let Some(other) = item.strip_prefix("profile.") {
                if !included.insert(other.to_owned()) {
                    return Ok(Some(format!("It includes '{}' more than once.", clip(other))));
                }
                if included.len() > MAX_NESTING {
                    return Ok(Some("It includes too many other presets.".into()));
                }
                if let Some(why) = self.fill(other, included, preset)? {
                    return Ok(Some(why));
                }
                continue;
            }
            let toggles = |o: &ShaderOption| o.values == ["true", "false"];
            let (key, value) =
                match (item.strip_prefix('!'), item.split_once('=').or_else(|| item.split_once(':'))) {
                    (Some(key), _) => (key, "false"),
                    (None, Some(pair)) => pair,
                    (None, None) => (item.as_str(), "true"),
                };
            let valid = match self.options.get(key) {
                // Iris lets a preset use values outside an option's own list.
                Some(option) => !toggles(option) || matches!(value, "true" | "false"),
                None => false,
            };
            // A bare name only works for toggles.
            let bare = !item.contains(['=', ':']);
            if !valid || (bare && !self.options.get(key).is_some_and(toggles)) {
                let (name, item) = (clip(&preset.name), clip(item));
                self.warnings.push(format!("Preset '{name}' sets '{item}', which Iris ignores."));
                continue;
            }
            preset.values.insert(key.to_owned(), value.to_owned());
        }
        Ok(None)
    }
}

/// Options in menu order with the path of the screen that shows them.
fn arrange(
    layout: &Properties,
    labels: &Properties,
    options: &BTreeMap<String, ShaderOption>,
    warnings: &mut Warnings,
) -> Vec<(String, String)> {
    let main: Vec<String> =
        layout.get("screen").map_or_else(|| vec!["*".into()], |list| words(list).collect());
    let screens: BTreeMap<&str, Vec<String>> = layout
        .entries()
        .into_iter()
        .filter_map(|(k, v)| Some((k.strip_prefix("screen.")?, v)))
        .filter(|(name, _)| *name != "columns" && !name.ends_with(".columns"))
        .map(|(name, list)| (name, words(list).collect()))
        .collect();
    let mut rest: BTreeSet<&str> = options.keys().map(String::as_str).collect();
    for name in main.iter().chain(screens.values().flatten()) {
        rest.remove(name.as_str());
    }

    let mut out = Vec::new();
    let mut placed = HashSet::new();
    let mut visited = HashSet::new();
    // Depth first, so options appear in the order a person meets them.
    let mut stack: Vec<(String, std::vec::IntoIter<String>)> = vec![(MAIN_SCREEN.into(), main.into_iter())];
    while let Some((path, items)) = stack.last_mut() {
        let Some(item) = items.next() else {
            stack.pop();
            continue;
        };
        let path = path.clone();
        if let Some(sub) = item.strip_prefix('[').and_then(|i| i.strip_suffix(']')) {
            let Some(list) = screens.get(sub) else {
                warnings.push(format!("Screen '{}' is linked but not defined.", clip(sub)));
                continue;
            };
            if stack.len() > MAX_NESTING {
                warnings.push(format!("Screen '{}' is nested too deeply.", clip(sub)));
            } else if visited.insert(sub.to_owned()) {
                let label = labels.get(&format!("screen.{sub}")).map_or_else(|| clip(sub).to_owned(), plain);
                let path = if path == MAIN_SCREEN { label } else { format!("{path} / {label}") };
                stack.push((path, list.clone().into_iter()));
            }
            continue;
        }
        match item.as_str() {
            "<profile>" | "<empty>" => {}
            "*" => {
                for name in std::mem::take(&mut rest) {
                    out.push((name.to_owned(), path.clone()));
                }
            }
            name if options.contains_key(name) => {
                if placed.insert(item.clone()) {
                    out.push((item, path));
                }
            }
            name => warnings.push(format!(
                "The settings screen lists '{}', which is not an option Iris can change.",
                clip(name)
            )),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn try_pack(files: &[(&str, &str)]) -> Result<ShaderPackInfo> {
        let files: BTreeMap<String, String> =
            files.iter().map(|(n, t)| (n.to_string(), t.to_string())).collect();
        parse(files.keys().cloned().collect(), &mut |n| Ok(files[n].clone()))
    }

    fn pack(files: &[(&str, &str)]) -> ShaderPackInfo {
        try_pack(files).unwrap()
    }

    fn demo() -> ShaderPackInfo {
        pack(&[
            (
                "Demo/shaders/shaders.properties",
                "screen = <profile> [LIGHT] QUALITY *\n\
                 screen.columns = 2\n\
                 screen.LIGHT = BLOOM [DEEP] MISSING\n\
                 screen.LIGHT.columns = 1\n\
                 screen.DEEP = SHADOW_DIST [LIGHT]\n\
                 sliders = QUALITY NOPE\n\
                 profile.LOW = !BLOOM QUALITY=1 !program.composite2\n\
                 profile.HIGH = profile.LOW \\\n   BLOOM QUALITY:9 TYPO=1 QUALITY\n\
                 profile.LOOP = profile.LOOP\n",
            ),
            ("Demo/shaders/lang/en_US.lang", "option.BLOOM=§6Bloom§r glow\nscreen.LIGHT=Lighting"),
            (
                "Demo/shaders/composite.fsh",
                "#version 330\n#include \"/lib/settings.glsl\"\r\n#include \"lib/gone.glsl\"\n#ifdef BLOOM\n#endif",
            ),
            ("Demo/shaders/world0/final.fsh", "#include \"../lib/extra.glsl\"\n"),
            (
                "Demo/shaders/lib/settings.glsl",
                "#ifndef SETTINGS_GLSL\n#define SETTINGS_GLSL\n#define BLOOM // Glow\n\
                 #define QUALITY 2 // [1 2 3]\n#define UNTESTED\n#define SPLIT 1 // [1 2]\n#endif",
            ),
            (
                "Demo/shaders/lib/extra.glsl",
                "#define SHADOW_DIST 128.0 // [64.0 128.0]\n#define SPLIT 2 // [1 2]\n#ifdef QUIET\n#endif\n//#define QUIET",
            ),
            ("Demo/shaders/unused.fsh", "#define UNREACHED 1 // [1 2]"),
        ])
    }

    #[test]
    fn options_follow_the_menu() {
        let info = demo();
        let summary: Vec<_> =
            info.options.iter().map(|o| (o.name.as_str(), o.default.as_str(), o.screen.as_deref())).collect();
        assert_eq!(
            summary,
            [
                ("BLOOM", "true", Some("Lighting")),
                ("SHADOW_DIST", "128.0", Some("Lighting / DEEP")),
                ("QUALITY", "2", Some("Main")),
                ("QUIET", "false", Some("Main")),
                ("SETTINGS_GLSL", "true", Some("Main")),
            ]
        );
        assert_eq!(info.options[0].label.as_deref(), Some("Bloom glow"));
        assert_eq!(info.options[0].values, ["true", "false"]);
        assert_eq!(info.sliders, ["QUALITY"]);
    }

    #[test]
    fn presets_merge_and_report() {
        let info = demo();
        let names: Vec<_> = info.presets.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["LOW", "HIGH"]);
        assert_eq!(
            info.presets[1].values,
            BTreeMap::from([("BLOOM".into(), "true".into()), ("QUALITY".into(), "9".into())])
        );
        assert_eq!(info.presets[1].disabled_programs, ["composite2"]);
        for expected in
            ["'MISSING'", "'NOPE'", "'TYPO=1'", "sets 'QUALITY'", "'LOOP'", "gone.glsl", "'SPLIT'"]
        {
            assert_eq!(
                info.warnings.iter().filter(|w| w.contains(expected)).count(),
                1,
                "{expected}: {:?}",
                info.warnings
            );
        }
    }

    #[test]
    fn overrides_are_checked() {
        let info = demo();
        let ask =
            |pairs: &[(&str, &str)]| pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        let (values, problems) = info.resolve(Some("LOW"), &ask(&[("BLOOM", "true")]));
        assert!(problems.is_empty());
        assert_eq!(values, ask(&[("BLOOM", "true"), ("QUALITY", "1")]));
        let (_, problems) = info.resolve(Some("ULTRA"), &ask(&[("QUALITY", "7"), ("SPLIT", "1")]));
        assert_eq!(problems.len(), 3);
        assert!(problems.iter().all(|p| p.code == ErrorCode::UnsupportedSetting));
        let (values, unknown) = info.read_settings("#x\nQUALITY=3\nBLOOM=maybe\nOLD=1\n");
        assert_eq!(values, ask(&[("QUALITY", "3")]));
        assert_eq!(unknown, ["BLOOM", "OLD"]);
    }

    #[test]
    fn guards_are_hidden_when_a_pack_has_a_menu() {
        let info = pack(&[
            ("shaders/shaders.properties", "screen = A\nprofile.P = B=2"),
            (
                "shaders/final.fsh",
                "#ifndef GUARD\n#define GUARD\n#define A 1 // [1 2]\n#define B 1 // [1 2]\n#define C 1 // [1 2]\n#endif",
            ),
        ]);
        let shown: Vec<_> = info.controls().into_iter().map(|o| o.name).collect();
        assert_eq!(shown, ["A", "B"]);
        assert_eq!(info.options.len(), 4);
    }

    #[test]
    fn hostile_nesting_is_bounded() {
        let mut layout = String::from("screen = [s0]\n");
        for i in 0..10_000 {
            layout += &format!("screen.s{i} = [s{}]\nprofile.p{i} = profile.p{}\n", i + 1, i + 1);
        }
        let info = pack(&[("shaders/shaders.properties", &layout)]);
        assert_eq!(info.warnings.len(), MAX_WARNINGS);
    }

    #[test]
    fn small_packs_cannot_expand_without_limit() {
        // Every preset repeats all items of the first one.
        let items: String = (0..2000).map(|i| format!(" X{i}=1")).collect();
        let presets: String = (0..1000).map(|i| format!("profile.p{i} = profile.b\n")).collect();
        let layout = format!("profile.b ={items}\n{presets}");
        let e = try_pack(&[("shaders/shaders.properties", &layout)]).unwrap_err();
        assert_eq!(e.code, ErrorCode::LimitExceeded);

        let options: String = (0..=MAX_OPTIONS).map(|i| format!("#define O{i} 1 // [1 2]\n")).collect();
        let e = try_pack(&[("shaders/final.fsh", &options)]).unwrap_err();
        assert_eq!(e.code, ErrorCode::LimitExceeded);
    }

    #[test]
    fn long_texts_are_cut() {
        let long = "x".repeat(100_000);
        let layout = format!("screen = [A] {long}\nscreen.A = O\nsliders = {long}\nprofile.P = {long}=1");
        let info = pack(&[
            ("shaders/shaders.properties", &layout),
            ("shaders/lang/en_us.lang", &format!("screen.A={long}\noption.O={long}")),
            ("shaders/final.fsh", &format!("#include \"{long}\"\n#define O 1 // [1 2]")),
        ]);
        assert_eq!(info.warnings.len(), 4);
        assert!(info.warnings.iter().all(|w| w.len() <= MAX_LABEL * 4), "{:?}", info.warnings);
        let option = &info.options[0];
        assert!(option.screen.as_ref().unwrap().len() < 200 && option.label.as_ref().unwrap().len() < 200);
    }

    #[test]
    fn program_names() {
        for ok in [
            "composite.fsh",
            "composite99.csh",
            "deferred1_a.csh",
            "gbuffers_hand_water.vsh",
            "dh_terrain.fsh",
        ] {
            assert!(is_program(ok), "{ok}");
        }
        for bad in [
            "composite0.fsh",
            "composite100.fsh",
            "gbuffers_water.csh",
            "common.glsl",
            "final",
            "gbuffers_x.fsh",
        ] {
            assert!(!is_program(bad), "{bad}");
        }
    }
}
