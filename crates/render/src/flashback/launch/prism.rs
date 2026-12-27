//! Prism Launcher: `mmc-pack.json` lists components, `meta` describes them.

use super::{
    Installation, Os, Platform, Wanted, dependency,
    java::{from_environment, in_runtime},
    library_key, maven_path, read_json,
    rules::{Dialect, Rule, allowed},
    unreadable, version_order,
};
use frameport_core::Result;
use serde::Deserialize;
use std::path::{Path, PathBuf};

const MINECRAFT: &str = "net.minecraft";
const FABRIC: &str = "net.fabricmc.fabric-loader";

#[derive(Debug, Deserialize)]
struct Pack {
    components: Vec<Component>,
}

#[derive(Debug, Deserialize)]
struct Component {
    uid: String,
    version: Option<String>,
    #[serde(default)]
    disabled: bool,
}

#[derive(Debug, Deserialize)]
struct Patch {
    #[serde(rename = "mainClass")]
    main_class: Option<String>,
    #[serde(rename = "minecraftArguments")]
    game_arguments: Option<String>,
    #[serde(rename = "+jvmArgs", default)]
    jvm_args: Vec<String>,
    #[serde(rename = "assetIndex")]
    asset_index: Option<AssetIndex>,
    #[serde(rename = "mainJar")]
    main_jar: Option<Library>,
    #[serde(rename = "compatibleJavaMajors", default)]
    java_majors: Vec<u32>,
    #[serde(rename = "compatibleJavaName")]
    java_name: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
    #[serde(default)]
    libraries: Vec<Library>,
}

#[derive(Debug, Deserialize)]
struct AssetIndex {
    id: String,
}

#[derive(Clone, Debug, Deserialize)]
struct Library {
    name: String,
    rules: Option<Vec<Rule>>,
    /// `local` marks a file kept inside the instance.
    #[serde(rename = "MMC-hint")]
    hint: Option<String>,
    #[serde(rename = "MMC-filename")]
    filename: Option<String>,
}

pub fn find(instance: &Path, wanted: Wanted, platform: Platform) -> Result<Installation> {
    let root = launcher_root(instance, platform).ok_or_else(|| {
        dependency("Prism Launcher's data folder was not found. Start the instance once in Prism Launcher.")
    })?;
    let pack: Pack = read_json(&instance.join("mmc-pack.json"), "component list")?;
    let version_of = |uid: &str| {
        let component = pack.components.iter().find(|c| c.uid == uid && !c.disabled);
        component.and_then(|c| c.version.clone())
    };
    let minecraft = version_of(MINECRAFT).unwrap_or_else(|| "none".into());
    if minecraft != wanted.minecraft {
        return Err(super::mismatch("The source instance uses a different Minecraft version.")
            .versions(wanted.minecraft, minecraft));
    }
    let loader = version_of(FABRIC).unwrap_or_else(|| "none".into());
    if loader == "none" || wanted.loader.is_some_and(|l| l != loader) {
        return Err(dependency("The source instance does not have the required Fabric Loader version.")
            .versions(wanted.loader.unwrap_or("any"), loader));
    }

    let mut libraries: Vec<Library> = Vec::new();
    let (mut main_class, mut game_args, mut assets, mut main_jar) = (None, None, None, None);
    let (mut java_major, mut java_name, mut kind) = (None, None, None);
    let mut jvm_args: Vec<String> = [
        "-Djava.library.path=${natives_directory}/java",
        "-Djna.tmpdir=${natives_directory}/jna",
        "-Dorg.lwjgl.system.SharedLibraryExtractPath=${natives_directory}/lwjgl",
        "-Dio.netty.native.workdir=${natives_directory}/netty",
        "-Dminecraft.launcher.brand=${launcher_name}",
        "-Dminecraft.launcher.version=${launcher_version}",
    ]
    .map(Into::into)
    .to_vec();

    for component in pack.components.iter().filter(|c| !c.disabled) {
        let patch = read_patch(&root, instance, component)?;
        for library in patch.libraries {
            if allowed(library.rules.as_deref(), platform, Dialect::Prism) {
                add_library(&mut libraries, library);
            }
        }
        jvm_args.extend(patch.jvm_args);
        main_class = patch.main_class.or(main_class);
        game_args = patch.game_arguments.or(game_args);
        assets = patch.asset_index.or(assets);
        main_jar = patch.main_jar.or(main_jar);
        java_major = patch.java_majors.first().copied().or(java_major);
        java_name = patch.java_name.or(java_name);
        if component.uid == MINECRAFT {
            kind = patch.kind;
        }
    }
    jvm_args.extend(["-cp".into(), "${classpath}".into()]);

    let missing = || unreadable("component files");
    libraries.push(main_jar.ok_or_else(missing)?);
    let classpath = libraries.iter().map(|l| library_path(&root, instance, l)).collect::<Result<Vec<_>>>()?;
    let game_dir = ["minecraft", ".minecraft"].map(|d| instance.join(d)).into_iter().find(|d| d.is_dir());
    let mut java_candidates = configured_java(&root, instance);
    if let Some(name) = java_name {
        java_candidates.extend(in_runtime(&root.join("java").join(name), platform));
    }
    java_candidates.extend(from_environment(platform));
    Ok(Installation {
        minecraft,
        loader,
        java_major: java_major.ok_or_else(missing)?,
        main_class: main_class.ok_or_else(missing)?,
        classpath,
        jvm_args,
        game_args: game_args.ok_or_else(missing)?.split_whitespace().map(Into::into).collect(),
        assets_dir: root.join("assets"),
        asset_index: assets.ok_or_else(missing)?.id,
        version_type: kind.unwrap_or_else(|| "release".into()),
        java_candidates,
        mods_dir: game_dir.unwrap_or_else(|| instance.join("minecraft")).join("mods"),
    })
}

/// Instances usually live in `<root>/instances`, but the folder can be moved.
fn launcher_root(instance: &Path, platform: Platform) -> Option<PathBuf> {
    let is_root = |p: &Path| p.join("meta").is_dir() && p.join("libraries").is_dir();
    if let Some(root) = instance.ancestors().skip(1).take(4).find(|p| is_root(p)) {
        return Some(root.to_owned());
    }
    let default = match platform.os {
        Os::MacOs => Path::new(&std::env::var_os("HOME")?).join("Library/Application Support/PrismLauncher"),
        Os::Windows => Path::new(&std::env::var_os("APPDATA")?).join("PrismLauncher"),
    };
    is_root(&default).then_some(default)
}

fn read_patch(root: &Path, instance: &Path, component: &Component) -> Result<Patch> {
    frameport_core::paths::check_file_name(&component.uid)?;
    let custom = instance.join("patches").join(format!("{}.json", component.uid));
    if custom.is_file() {
        return read_json(&custom, "component files");
    }
    let version = component.version.as_deref().ok_or_else(|| unreadable("component list"))?;
    frameport_core::paths::check_file_name(version)?;
    read_json(&root.join("meta").join(&component.uid).join(format!("{version}.json")), "component files")
}

/// Keeps the newer of two versions, in the position of the first.
fn add_library(libraries: &mut Vec<Library>, new: Library) {
    let (key, version) = library_key(&new.name);
    match libraries.iter_mut().find(|l| library_key(&l.name).0 == key) {
        Some(old) if version_order(version) > version_order(library_key(&old.name).1) => *old = new,
        Some(_) => {}
        None => libraries.push(new),
    }
}

fn library_path(root: &Path, instance: &Path, library: &Library) -> Result<PathBuf> {
    let standard = maven_path(&library.name).ok_or_else(|| unreadable("component files"))?;
    if library.hint.as_deref() != Some("local") {
        return Ok(root.join("libraries").join(standard));
    }
    let name = match &library.filename {
        Some(name) => name.as_str(),
        None => standard.file_name().and_then(|n| n.to_str()).unwrap_or_default(),
    };
    frameport_core::paths::check_file_name(name)?;
    Ok(instance.join("libraries").join(name))
}

/// The instance's own Java setting, when it has one.
fn configured_java(root: &Path, instance: &Path) -> Vec<PathBuf> {
    let config = std::fs::read_to_string(instance.join("instance.cfg")).unwrap_or_default();
    let value = |key: &str| config.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix('='));
    match (value("OverrideJavaLocation"), value("JavaPath")) {
        (Some("true"), Some(path)) if !path.is_empty() => vec![root.join(path)],
        _ => Vec::new(),
    }
}
