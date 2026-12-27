//! Turns a launcher's existing installation into a command line.
//!
//! The installation is only ever read. Everything the game writes goes to the
//! isolated instance or to Frameport's own runtime directory.

mod java;
mod mods;
mod prism;
mod rules;
mod vanilla;

#[cfg(test)]
mod fixture_tests;

pub use java::Java;
pub use mods::{find_mod, same_version};
pub use rules::{Os, Platform};

use crate::process::LaunchSpec;
use frameport_core::{Error, ErrorCode, Result, Stage};
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

/// Used for the offline session. The game never contacts an account service.
const PLAYER_NAME: &str = "Frameport";
/// The UUID Minecraft derives from "OfflinePlayer:Frameport".
const PLAYER_UUID: &str = "fe3c63b5a8fd3d7b9485095d6bf50d96";
const FABRIC_LOADER: &str = "net.fabricmc:fabric-loader";

/// What a launcher has installed, with argument placeholders still in place.
#[derive(Clone, Debug)]
pub struct Installation {
    pub minecraft: String,
    pub loader: String,
    pub java_major: u32,
    pub main_class: String,
    pub classpath: Vec<PathBuf>,
    pub jvm_args: Vec<String>,
    pub game_args: Vec<String>,
    pub assets_dir: PathBuf,
    pub asset_index: String,
    pub version_type: String,
    /// Where this launcher keeps Java, best first.
    pub java_candidates: Vec<PathBuf>,
    pub mods_dir: PathBuf,
}

/// Versions to look for. A missing loader version accepts the newest.
#[derive(Clone, Copy, Debug)]
pub struct Wanted<'a> {
    pub minecraft: &'a str,
    pub loader: Option<&'a str>,
}

pub struct LaunchOptions<'a> {
    pub java: &'a Java,
    pub instance_dir: &'a Path,
    pub runtime_dir: &'a Path,
    pub connection_file: &'a Path,
    pub bridge_jar: &'a Path,
    pub memory_mb: u32,
    pub hide_window: bool,
    pub extra_jvm_args: &'a [String],
}

pub fn dependency(message: impl Into<String>) -> Error {
    Error::new(ErrorCode::DependencyMissing, Stage::Preflight, message)
}

pub fn mismatch(message: impl Into<String>) -> Error {
    Error::new(ErrorCode::ProfileMismatch, Stage::Preflight, message)
}

fn unreadable(what: &str) -> Error {
    dependency(format!("The source instance's {what} cannot be read. Start it once in its launcher."))
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path, what: &str) -> Result<T> {
    let bytes = std::fs::read(path).map_err(|_| unreadable(what))?;
    serde_json::from_slice(&bytes).map_err(|_| unreadable(what))
}

impl Installation {
    pub fn find(source: &Path, wanted: Wanted, platform: Platform) -> Result<Self> {
        // The version comes from a profile and becomes part of a path.
        frameport_core::paths::check_file_name(wanted.minecraft)?;
        if !source.is_dir() {
            return Err(dependency("The source instance does not exist. Choose it again in settings."));
        }
        if source.join("mmc-pack.json").is_file() {
            prism::find(source, wanted, platform)
        } else if source.join("versions").is_dir() && source.join("libraries").is_dir() {
            vanilla::find(source, wanted, platform)
        } else {
            Err(dependency(
                "The source instance is not recognized. Choose a Prism Launcher instance folder \
                 or the Minecraft launcher's game folder.",
            ))
        }
    }

    /// Problems with files the launcher should have downloaded.
    pub fn missing_files(&self) -> Vec<Error> {
        const FIX: &str = "Start the source instance once in its launcher.";
        let mut problems = Vec::new();
        let missing: Vec<String> = self
            .classpath
            .iter()
            .filter(|p| !p.is_file())
            .filter_map(|p| Some(p.file_name()?.to_string_lossy().into_owned()))
            .collect();
        if !missing.is_empty() {
            problems.push(
                dependency(format!("{} game libraries are missing. {FIX}", missing.len()))
                    .with_details(serde_json::json!({ "files": missing })),
            );
        }
        match self.asset_objects() {
            Err(e) => problems.push(e),
            Ok(objects) => {
                let root = self.assets_dir.join("objects");
                let missing = objects.iter().filter(|o| !root.join(o).is_file()).count();
                if missing > 0 {
                    problems.push(dependency(format!("{missing} game asset files are missing. {FIX}")));
                }
            }
        }
        problems
    }

    /// Asset files as `ab/abcdef…`, relative to the `objects` directory.
    fn asset_objects(&self) -> Result<Vec<String>> {
        #[derive(Deserialize)]
        struct Index {
            objects: BTreeMap<String, Object>,
        }
        #[derive(Deserialize)]
        struct Object {
            hash: String,
        }
        let index: Index = read_json(&self.index_file(), "asset index")?;
        index
            .objects
            .into_values()
            .map(|o| match o.hash.get(..2) {
                Some(prefix) if o.hash.bytes().all(|b| b.is_ascii_hexdigit()) => {
                    Ok(format!("{prefix}/{}", o.hash))
                }
                _ => Err(unreadable("asset index")),
            })
            .collect()
    }

    fn index_file(&self) -> PathBuf {
        self.assets_dir.join("indexes").join(format!("{}.json", self.asset_index))
    }

    /// Gives the game its own assets directory, because it caches skins there.
    fn prepare_assets(&self, runtime_dir: &Path) -> Result<PathBuf> {
        let private = runtime_dir.join("assets");
        let indexes = private.join("indexes");
        std::fs::create_dir_all(&indexes)?;
        std::fs::copy(self.index_file(), indexes.join(format!("{}.json", self.asset_index)))?;
        link_objects(&self.assets_dir.join("objects"), &private.join("objects"), || self.asset_objects())?;
        Ok(private)
    }

    /// Creates the writable directories and builds the command line.
    pub fn launch_spec(&self, options: &LaunchOptions, platform: Platform) -> Result<LaunchSpec> {
        let natives = options.runtime_dir.join("natives");
        for dir in ["java", "jna", "lwjgl", "netty"] {
            std::fs::create_dir_all(natives.join(dir))?;
        }
        let assets = self.prepare_assets(options.runtime_dir)?;
        let separator = platform.classpath_separator();
        let classpath = self.classpath.iter().map(|p| text(p)).collect::<Result<Vec<_>>>()?.join(separator);
        let values = BTreeMap::from([
            ("classpath", classpath),
            ("classpath_separator", separator.to_owned()),
            ("natives_directory", text(&natives)?),
            ("launcher_name", "frameport".into()),
            ("launcher_version", env!("CARGO_PKG_VERSION").into()),
            ("auth_player_name", PLAYER_NAME.into()),
            ("auth_uuid", PLAYER_UUID.into()),
            ("auth_access_token", "0".into()),
            ("user_type", "legacy".into()),
            ("version_name", self.minecraft.clone()),
            ("version_type", self.version_type.clone()),
            ("game_directory", text(options.instance_dir)?),
            ("assets_root", text(&assets)?),
            ("assets_index_name", self.asset_index.clone()),
        ]);

        const FIRST_THREAD: &str = "-XstartOnFirstThread";
        let mut args = Vec::new();
        if platform.os == Os::MacOs {
            args.push(FIRST_THREAD.to_owned());
        }
        // Replaces the launcher's `default-user-jvm` arguments.
        args.push(format!("-Xmx{}m", options.memory_mb));
        let mut jvm = fill(&self.jvm_args, &values)?;
        jvm.retain(|a| a != FIRST_THREAD);
        args.extend(jvm);
        args.push(format!("-D{}={}", crate::protocol::CONNECTION_PROPERTY, text(options.connection_file)?));
        // macOS may slow down a program without a window.
        if options.hide_window && platform.os == Os::Windows {
            args.push(crate::protocol::HIDE_WINDOW.into());
        }
        args.push(format!("-Dfabric.addMods={}", text(options.bridge_jar)?));
        args.extend(options.extra_jvm_args.iter().filter(|a| *a != FIRST_THREAD).cloned());
        args.push(self.main_class.clone());
        args.extend(fill(&self.game_args, &values)?);
        Ok(LaunchSpec {
            program: options.java.executable.clone(),
            args,
            working_dir: options.instance_dir.to_owned(),
        })
    }
}

/// Java arguments must be text. A lossy path would point somewhere else.
fn text(path: &Path) -> Result<String> {
    path.to_str().map(str::to_owned).ok_or_else(|| {
        Error::new(
            ErrorCode::UnsafePath,
            Stage::Preflight,
            "A folder name used for rendering is not valid Unicode. Rename or move it.",
        )
    })
}

/// Replaces `${name}`. Account options are dropped together with their flag.
fn fill(templates: &[String], values: &BTreeMap<&str, String>) -> Result<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    for template in templates {
        if matches!(template.as_str(), "${clientid}" | "${auth_xuid}") {
            out.pop();
            continue;
        }
        let mut done = String::new();
        let mut rest = template.as_str();
        while let Some((before, after)) = rest.split_once("${") {
            let known = after.split_once('}').and_then(|(name, tail)| Some((values.get(name)?, tail)));
            let Some((value, tail)) = known else {
                return Err(mismatch("The launcher uses a launch option Frameport does not know.")
                    .with_details(serde_json::json!({ "option": template })));
            };
            done.push_str(before);
            done.push_str(value);
            rest = tail;
        }
        done.push_str(rest);
        out.push(done);
    }
    Ok(out)
}

#[cfg(unix)]
fn link_objects(source: &Path, target: &Path, _objects: impl FnOnce() -> Result<Vec<String>>) -> Result<()> {
    if target.symlink_metadata().is_ok() {
        std::fs::remove_file(target)?;
    }
    Ok(std::os::unix::fs::symlink(source, target)?)
}

/// Directory links need extra rights on Windows, so link each file instead.
#[cfg(windows)]
fn link_objects(source: &Path, target: &Path, objects: impl FnOnce() -> Result<Vec<String>>) -> Result<()> {
    for object in objects()? {
        let to = target.join(&object);
        if to.is_file() {
            continue;
        }
        if let Some(parent) = to.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let from = source.join(&object);
        // Hard links fail across volumes.
        if std::fs::hard_link(&from, &to).is_err() {
            std::fs::copy(&from, &to)?;
        }
    }
    Ok(())
}

/// Path of a library below `libraries`, from `group:artifact:version[:classifier][@ext]`.
fn maven_path(name: &str) -> Option<PathBuf> {
    let (name, extension) = name.split_once('@').unwrap_or((name, "jar"));
    let parts: Vec<&str> = name.split(':').collect();
    let (group, artifact, version, classifier) = match parts[..] {
        [g, a, v] => (g, a, v, String::new()),
        [g, a, v, c] => (g, a, v, format!("-{c}")),
        _ => return None,
    };
    let mut path: PathBuf = group.split('.').collect();
    path.extend([artifact, version]);
    path.push(format!("{artifact}-{version}{classifier}.{extension}"));
    Some(path)
}

/// Identity of a library without its version, and the version.
fn library_key(name: &str) -> (String, &str) {
    let mut parts = name.split(':');
    let (group, artifact) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    let version = parts.next().unwrap_or("");
    (format!("{group}:{artifact}:{}", parts.next().unwrap_or("")), version)
}

/// Sorts `0.19.10` above `0.19.9`.
pub fn version_order(version: &str) -> Vec<(u64, String)> {
    version
        .split(|c: char| !c.is_ascii_alphanumeric())
        .map(|part| (part.parse().unwrap_or(0), part.to_owned()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maven_paths() {
        let p = |n| maven_path(n).map(|p| p.to_string_lossy().replace('\\', "/"));
        assert_eq!(p("org.a.b:c:1.0").unwrap(), "org/a/b/c/1.0/c-1.0.jar");
        assert_eq!(p("a:c:1:natives-macos").unwrap(), "a/c/1/c-1-natives-macos.jar");
        assert_eq!(p("a:c:1@zip").unwrap(), "a/c/1/c-1.zip");
        assert_eq!(p("nonsense"), None);
    }

    #[test]
    fn account_options_are_dropped() {
        let args: Vec<String> =
            ["--clientId", "${clientid}", "--xuid", "${auth_xuid}", "--name", "${auth_player_name}"]
                .map(Into::into)
                .to_vec();
        let values = BTreeMap::from([("auth_player_name", "Frameport".to_owned())]);
        assert_eq!(fill(&args, &values).unwrap(), ["--name", "Frameport"]);
        assert_eq!(fill(&["${new}".into()], &values).unwrap_err().code, ErrorCode::ProfileMismatch);
    }

    #[test]
    fn versions_sort_by_number() {
        assert!(version_order("0.19.10") > version_order("0.19.9"));
    }
}
