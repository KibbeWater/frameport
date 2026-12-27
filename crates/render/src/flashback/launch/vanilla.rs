//! The official launcher: `versions/<id>/<id>.json` with inheritance.

use super::{
    FABRIC_LOADER, Installation, Os, Platform, Wanted, dependency,
    java::{from_environment, in_runtime},
    library_key, maven_path, read_json,
    rules::{Dialect, Rule, allowed},
    unreadable, version_order,
};
use frameport_core::Result;
use serde::Deserialize;
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

const JAVA_FALLBACK: &str = "java-runtime-epsilon";

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct VersionFile {
    id: String,
    inherits_from: Option<String>,
    main_class: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
    java_version: Option<JavaVersion>,
    asset_index: Option<AssetIndex>,
    #[serde(default)]
    libraries: Vec<Library>,
    #[serde(default)]
    arguments: Arguments,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct JavaVersion {
    component: String,
    major_version: u32,
}

#[derive(Clone, Debug, Deserialize)]
struct AssetIndex {
    id: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct Arguments {
    game: Vec<Argument>,
    jvm: Vec<Argument>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(untagged)]
enum Argument {
    Plain(String),
    Conditional { rules: Vec<Rule>, value: OneOrMany },
}

#[derive(Clone, Debug, Deserialize)]
#[serde(untagged)]
enum OneOrMany {
    One(String),
    Many(Vec<String>),
}

#[derive(Clone, Debug, Deserialize)]
struct Library {
    name: String,
    rules: Option<Vec<Rule>>,
    downloads: Option<Downloads>,
}

#[derive(Clone, Debug, Deserialize)]
struct Downloads {
    artifact: Option<Artifact>,
}

#[derive(Clone, Debug, Deserialize)]
struct Artifact {
    path: Option<String>,
}

impl VersionFile {
    fn loader(&self) -> Option<&str> {
        self.libraries.iter().find_map(|l| l.name.strip_prefix(FABRIC_LOADER)?.strip_prefix(':'))
    }
}

pub fn find(root: &Path, wanted: Wanted, platform: Platform) -> Result<Installation> {
    let child = select(root, wanted)?;
    let loader = child.loader().unwrap_or_default().to_owned();
    let parent: VersionFile = read_json(&version_path(root, wanted.minecraft, "json"), "version file")?;

    let mut classpath = Vec::new();
    let mut seen = HashSet::new();
    // The child comes first: its libraries replace the parent's, and Fabric
    // refuses to start with two copies of ASM.
    for library in child.libraries.iter().chain(&parent.libraries) {
        if !allowed(library.rules.as_deref(), platform, Dialect::Mojang)
            || !seen.insert(library_key(&library.name).0)
        {
            continue;
        }
        let listed = library.downloads.as_ref().and_then(|d| d.artifact.as_ref()?.path.as_ref());
        let path = match listed {
            Some(path) => {
                frameport_core::paths::check_relative(path)?;
                PathBuf::from(path)
            }
            None => maven_path(&library.name).ok_or_else(|| unreadable("version file"))?,
        };
        classpath.push(root.join("libraries").join(path));
    }
    classpath.push(version_path(root, &parent.id, "jar"));

    let collect = |pick: fn(&Arguments) -> &Vec<Argument>| -> Vec<String> {
        [&parent, &child]
            .into_iter()
            .flat_map(|v| pick(&v.arguments))
            .filter_map(|a| match a {
                Argument::Plain(value) => Some(vec![value.clone()]),
                Argument::Conditional { rules, value } => allowed(Some(rules), platform, Dialect::Mojang)
                    .then(|| match value {
                        OneOrMany::One(v) => vec![v.clone()],
                        OneOrMany::Many(v) => v.clone(),
                    }),
            })
            .flatten()
            .collect()
    };
    let java = child.java_version.clone().or_else(|| parent.java_version.clone());
    let component = java.as_ref().map_or(JAVA_FALLBACK, |j| j.component.as_str());
    let missing = || unreadable("version file");
    Ok(Installation {
        minecraft: parent.id.clone(),
        loader,
        java_major: java.as_ref().map(|j| j.major_version).ok_or_else(missing)?,
        main_class: child.main_class.clone().ok_or_else(missing)?,
        classpath,
        jvm_args: collect(|a| &a.jvm),
        game_args: collect(|a| &a.game),
        assets_dir: root.join("assets"),
        asset_index: child.asset_index.or(parent.asset_index).ok_or_else(missing)?.id,
        version_type: parent.kind.unwrap_or_else(|| "release".into()),
        java_candidates: java_candidates(root, component, platform),
        mods_dir: root.join("mods"),
    })
}

fn version_path(root: &Path, id: &str, extension: &str) -> PathBuf {
    root.join("versions").join(id).join(format!("{id}.{extension}"))
}

/// Finds the Fabric version by content, because launchers let people rename it.
fn select(root: &Path, wanted: Wanted) -> Result<VersionFile> {
    let entries = std::fs::read_dir(root.join("versions")).map_err(|_| unreadable("versions folder"))?;
    let mut installed: Vec<VersionFile> = entries
        .filter_map(|entry| {
            let id = entry.ok()?.file_name().into_string().ok()?;
            read_json::<VersionFile>(&version_path(root, &id, "json"), "version file").ok()
        })
        .filter(|v| v.inherits_from.as_deref() == Some(wanted.minecraft) && v.loader().is_some())
        .collect();
    installed.sort_by_key(|v| (version_order(v.loader().unwrap_or_default()), v.id.clone()));
    let available = installed.iter().filter_map(|v| v.loader()).collect::<Vec<_>>().join(", ");
    installed.into_iter().rfind(|v| wanted.loader.is_none_or(|l| v.loader() == Some(l))).ok_or_else(|| {
        dependency(format!(
            "Fabric Loader for Minecraft {} is not installed in the source instance.",
            wanted.minecraft
        ))
        .versions(
            wanted.loader.unwrap_or("any"),
            if available.is_empty() { "none".into() } else { available },
        )
    })
}

fn java_candidates(root: &Path, component: &str, platform: Platform) -> Vec<PathBuf> {
    let mut runtimes = vec![root.join("runtime")];
    if platform.os == Os::Windows {
        // The Microsoft Store and the classic installer keep runtimes elsewhere.
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            runtimes.push(
                Path::new(&local)
                    .join("Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime"),
            );
        }
        if let Some(programs) = std::env::var_os("ProgramFiles(x86)") {
            runtimes.push(Path::new(&programs).join("Minecraft Launcher/runtime"));
        }
    }
    let systems: &[&str] = match (platform.os, platform.arm64) {
        (Os::MacOs, true) => &["mac-os-arm64", "mac-os"],
        (Os::MacOs, false) => &["mac-os"],
        (Os::Windows, true) => &["windows-arm64", "windows-x64"],
        (Os::Windows, false) => &["windows-x64"],
    };
    let mut out: Vec<PathBuf> = runtimes
        .iter()
        .flat_map(|r| systems.iter().map(move |s| r.join(component).join(s).join(component)))
        .flat_map(|dir| in_runtime(&dir, platform))
        .collect();
    out.extend(from_environment(platform));
    out
}
