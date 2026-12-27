//! What the owner's launcher instance offers. Nothing here writes to it.

use crate::lock;
use frameport_core::{Digest, Result, paths};
use frameport_profiles::{
    InstalledContent, Limits, diff::InstalledRuntime, scan_installed, settings::BaseConfig,
};
use serde::{Deserialize, de::DeserializeOwned};
use std::{
    fs::File,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::SystemTime,
};
use zip::ZipArchive;

const FABRIC_LOADER: &str = "net.fabricmc:fabric-loader:";

/// Name, length and modification time of each file.
type Fingerprint = Vec<(PathBuf, u64, Option<SystemTime>)>;
type Scan = (Fingerprint, Arc<Vec<InstalledContent>>);

/// Read again on every use, because the owner may update the instance.
pub struct Environment {
    source: Option<PathBuf>,
    limits: Limits,
    installed: Mutex<Option<Scan>>,
}

impl Environment {
    pub fn new(source: Option<PathBuf>, limits: Limits) -> Self {
        Self { source, limits, installed: Mutex::default() }
    }

    /// Mods and packed resource or shader packs. Hashing them is slow, so the
    /// list is kept until a file changes.
    pub fn installed(&self) -> Result<Arc<Vec<InstalledContent>>> {
        let Some(game) = self.source.as_deref().map(game_dir) else { return Ok(Arc::default()) };
        let dirs = ["mods", "shaderpacks", "resourcepacks"].map(|d| game.join(d));
        let mut found = Fingerprint::new();
        for dir in &dirs {
            for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                if let Ok(meta) = entry.path().metadata()
                    && meta.is_file()
                {
                    found.push((entry.path(), meta.len(), meta.modified().ok()));
                }
            }
        }
        found.sort();
        let mut known = lock(&self.installed);
        if let Some((fingerprint, list)) = known.as_ref()
            && *fingerprint == found
        {
            return Ok(list.clone());
        }
        let mut list = if dirs[0].is_dir() { scan_installed(&dirs[0], &self.limits)? } else { Vec::new() };
        for (path, size, _) in found.iter().filter(|(path, ..)| !path.starts_with(&dirs[0])) {
            let Some(id) = path.file_name().and_then(|n| n.to_str()).filter(|n| n.ends_with(".zip")) else {
                continue;
            };
            let mut hasher = blake3::Hasher::new();
            hasher.update_reader(File::open(path)?)?;
            list.push(InstalledContent {
                id: id.to_owned(),
                version: String::new(),
                digest: Digest::from_hash(hasher.finalize()),
                size: *size,
                path: path.clone(),
            });
        }
        let list = Arc::new(list);
        *known = Some((found, list.clone()));
        Ok(list)
    }

    /// Versions this instance can start. `None` if it cannot be read; the
    /// renderer's own check then explains the problem.
    pub fn runtime(&self) -> Option<InstalledRuntime> {
        let source = self.source.as_deref()?;
        if source.join("mmc-pack.json").is_file() { prism_runtime(source) } else { vanilla_runtime(source) }
    }

    /// The owner's own options are left out on purpose: a profile has to look
    /// the same on every worker.
    pub fn base_config(&self, minecraft: &str) -> BaseConfig {
        let version = self.source.as_deref().and_then(|s| data_version(&client_jar(s, minecraft)?));
        BaseConfig { data_version: version, ..BaseConfig::default() }
    }
}

fn game_dir(source: &Path) -> PathBuf {
    if !source.join("mmc-pack.json").is_file() {
        return source.to_owned();
    }
    let candidates = ["minecraft", ".minecraft"].map(|d| source.join(d));
    candidates.iter().find(|d| d.is_dir()).unwrap_or(&candidates[0]).clone()
}

fn read<T: DeserializeOwned>(path: &Path) -> Option<T> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

/// Prism keeps `meta` and `libraries` some levels above the instance.
fn prism_root(instance: &Path) -> Option<&Path> {
    instance.ancestors().skip(1).take(4).find(|p| p.join("meta").is_dir() && p.join("libraries").is_dir())
}

fn prism_runtime(instance: &Path) -> Option<InstalledRuntime> {
    #[derive(Deserialize)]
    struct Pack {
        components: Vec<Component>,
    }
    #[derive(Deserialize)]
    struct Component {
        uid: String,
        version: Option<String>,
        #[serde(default)]
        disabled: bool,
    }
    #[derive(Deserialize)]
    struct Meta {
        #[serde(rename = "compatibleJavaMajors", default)]
        java: Vec<u32>,
    }
    let pack: Pack = read(&instance.join("mmc-pack.json"))?;
    let version = |uid: &str| {
        let component = pack.components.iter().find(|c| c.uid == uid && !c.disabled)?;
        component.version.clone().filter(|v| paths::check_file_name(v).is_ok())
    };
    let (minecraft, loader) = (version("net.minecraft")?, version("net.fabricmc.fabric-loader")?);
    let meta = prism_root(instance)?.join("meta/net.minecraft").join(format!("{minecraft}.json"));
    // The first entry is the one Prism starts the game with.
    let java = read::<Meta>(&meta)?.java.into_iter().take(1).collect();
    Some(InstalledRuntime {
        minecraft: [minecraft].into(),
        fabric_loader: [loader].into(),
        java_major: java,
        max_memory_mb: None,
    })
}

fn vanilla_runtime(root: &Path) -> Option<InstalledRuntime> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Version {
        inherits_from: Option<String>,
        java_version: Option<Java>,
        #[serde(default)]
        libraries: Vec<Library>,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Java {
        major_version: u32,
    }
    #[derive(Deserialize)]
    struct Library {
        name: String,
    }
    let load = |id: &str| read::<Version>(&root.join("versions").join(id).join(format!("{id}.json")));
    let mut out = InstalledRuntime::default();
    for entry in std::fs::read_dir(root.join("versions")).ok()?.flatten() {
        let Some(version) = entry.file_name().to_str().and_then(load) else { continue };
        let loader = version.libraries.iter().find_map(|l| l.name.strip_prefix(FABRIC_LOADER));
        let (Some(loader), Some(minecraft)) = (loader, version.inherits_from) else { continue };
        if paths::check_file_name(&minecraft).is_err() {
            continue;
        }
        let Some(java) = version.java_version.or_else(|| load(&minecraft)?.java_version) else { continue };
        out.fabric_loader.insert(loader.to_owned());
        out.minecraft.insert(minecraft);
        out.java_major.insert(java.major_version);
    }
    Some(out)
}

/// `minecraft` comes from a profile, so it is checked before it joins a path.
fn client_jar(source: &Path, minecraft: &str) -> Option<PathBuf> {
    paths::check_file_name(minecraft).ok()?;
    if source.join("mmc-pack.json").is_file() {
        let libraries = prism_root(source)?.join("libraries/com/mojang/minecraft");
        return Some(libraries.join(minecraft).join(format!("minecraft-{minecraft}-client.jar")));
    }
    Some(source.join("versions").join(minecraft).join(format!("{minecraft}.jar")))
}

fn data_version(jar: &Path) -> Option<u32> {
    #[derive(Deserialize)]
    struct Version {
        world_version: u32,
    }
    let mut archive = ZipArchive::new(File::open(jar).ok()?).ok()?;
    let entry = archive.by_name("version.json").ok()?;
    if entry.size() > 1 << 20 {
        return None;
    }
    serde_json::from_reader::<_, Version>(entry).ok().map(|v| v.world_version)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, io::Write};
    use zip::{ZipWriter, write::SimpleFileOptions};

    fn write(path: PathBuf, data: &[u8]) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, data).unwrap();
    }

    fn jar(name: &str, text: &str) -> Vec<u8> {
        let mut out = ZipWriter::new(std::io::Cursor::new(Vec::new()));
        out.start_file(name, SimpleFileOptions::default()).unwrap();
        out.write_all(text.as_bytes()).unwrap();
        out.finish().unwrap().into_inner()
    }

    fn check(source: PathBuf) {
        let environment = Environment::new(Some(source.clone()), Limits::default());
        let runtime = environment.runtime().unwrap();
        assert_eq!(runtime.minecraft, ["26.3".to_owned()].into());
        assert_eq!(runtime.fabric_loader, ["0.19.5".to_owned()].into());
        assert_eq!(runtime.java_major, [25].into());
        assert_eq!(environment.base_config("26.3").data_version, Some(4900));
        assert_eq!(environment.base_config("../26.3").data_version, None);

        let mods = game_dir(&source).join("mods");
        write(
            mods.join("a.jar"),
            &jar("fabric.mod.json", r#"{"schemaVersion":1,"id":"demo","version":"1"}"#),
        );
        write(mods.join("notes.txt"), b"not a mod");
        write(game_dir(&source).join("shaderpacks/Demo.zip"), b"pack");
        let list = environment.installed().unwrap();
        assert_eq!(list.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(), ["demo", "Demo.zip"]);
        assert_eq!(list[1].digest, Digest::of(b"pack"));
        assert!(Arc::ptr_eq(&list, &environment.installed().unwrap()), "unchanged files are not read again");
        write(game_dir(&source).join("shaderpacks/Demo.zip"), b"newer pack");
        assert_eq!(environment.installed().unwrap()[1].digest, Digest::of(b"newer pack"));
    }

    #[test]
    fn reads_the_official_launcher() {
        let dir = tempfile::tempdir().unwrap();
        let versions = dir.path().join("versions");
        write(
            versions.join("custom name/custom name.json"),
            br#"{"id":"custom name","inheritsFrom":"26.3","libraries":[{"name":"net.fabricmc:fabric-loader:0.19.5"}]}"#,
        );
        write(versions.join("26.3/26.3.json"), br#"{"id":"26.3","javaVersion":{"majorVersion":25}}"#);
        write(versions.join("26.3/26.3.jar"), &jar("version.json", r#"{"world_version":4900}"#));
        check(dir.path().to_owned());
    }

    #[test]
    fn reads_a_prism_instance() {
        let dir = tempfile::tempdir().unwrap();
        let instance = dir.path().join("instances/Demo");
        write(
            instance.join("mmc-pack.json"),
            br#"{"components":[{"uid":"net.minecraft","version":"26.3"},
                {"uid":"net.fabricmc.fabric-loader","version":"0.19.5"}]}"#,
        );
        write(dir.path().join("meta/net.minecraft/26.3.json"), br#"{"compatibleJavaMajors":[25,26]}"#);
        write(
            dir.path().join("libraries/com/mojang/minecraft/26.3/minecraft-26.3-client.jar"),
            &jar("version.json", r#"{"world_version":4900}"#),
        );
        check(instance);
    }

    #[test]
    fn nothing_is_required() {
        let environment = Environment::new(None, Limits::default());
        assert!(environment.runtime().is_none() && environment.installed().unwrap().is_empty());
    }
}
