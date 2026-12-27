//! Fabric mod metadata.

use crate::{
    Limits,
    archive::{Inspected, Kind, MAX_TEXT_BYTES, inspect, open_zip},
    preflight,
    version::Predicate,
};
use frameport_core::{Error, ErrorCode, Result};
use serde::{Deserialize, Deserializer};
use serde_json::{Map, Value};
use std::{
    collections::BTreeMap,
    io::{Cursor, Read, Seek},
    path::Path,
};

/// How deep JARs may be nested inside JARs.
const MAX_DEPTH: u32 = 4;
const MAX_NESTED_BYTES: u64 = 128 << 20;

/// The parts of `fabric.mod.json` that decide whether a mod can load.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ModMetadata {
    pub id: String,
    pub version: String,
    pub name: Option<String>,
    /// False for mods that only run on dedicated servers.
    pub client: bool,
    /// Mod ID to accepted version ranges. One matching range is enough.
    pub depends: BTreeMap<String, Vec<String>>,
    /// Mod ID to version ranges that stop the game from starting.
    pub breaks: BTreeMap<String, Vec<String>>,
    /// Other mod IDs this mod stands in for.
    pub provides: Vec<String>,
    /// Mods bundled inside this JAR.
    pub nested: Vec<ModMetadata>,
    /// What the mod says about staging scenes. An error if it cannot be read.
    pub scene: Option<std::result::Result<SceneSupport, String>>,
    pub warnings: Vec<String>,
}

/// The custom value `frameport:scene`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct SceneSupport {
    /// Version of Frameport's Java interfaces.
    pub interface: u32,
    pub provider: String,
    /// Versions of the provider's own data format.
    #[serde(deserialize_with = "one_or_more")]
    pub api: Vec<u32>,
}

fn one_or_more<'de, D: Deserializer<'de>>(value: D) -> std::result::Result<Vec<u32>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Versions {
        One(u32),
        More(Vec<u32>),
    }
    Ok(match Versions::deserialize(value)? {
        Versions::One(version) => vec![version],
        Versions::More(versions) => versions,
    })
}

fn invalid(message: impl Into<String>) -> Error {
    preflight(ErrorCode::InvalidInput, message)
}

/// Checks a JAR and reads its metadata, including bundled mods.
pub fn read_mod(path: &Path, limits: &Limits) -> Result<ModMetadata> {
    read(open_zip(path, Kind::Mod, limits)?, limits, 0)
}

fn read<R: Read + Seek>(mut jar: Inspected<R>, limits: &Limits, depth: u32) -> Result<ModMetadata> {
    let Some(json) = jar.read("fabric.mod.json", MAX_TEXT_BYTES)? else {
        let other_loader = jar.entries.iter().any(|e| {
            matches!(e.name.as_str(), "META-INF/neoforge.mods.toml" | "META-INF/mods.toml" | "quilt.mod.json")
        });
        return Err(invalid(if other_loader {
            "This mod is for another loader. Import its Fabric version."
        } else {
            "This JAR is not a Fabric mod. It has no fabric.mod.json."
        }));
    };
    let (mut metadata, nested) = parse(&json)?;
    let native = |name: &str| {
        let name = name.to_ascii_lowercase();
        [".dll", ".dylib", ".jnilib", ".so"].iter().any(|e| name.ends_with(e))
    };
    if jar.entries.iter().any(|e| native(&e.name)) {
        metadata.warnings.push(format!("{} contains native libraries.", metadata.id));
    }
    for file in nested {
        if depth == MAX_DEPTH {
            return Err(preflight(
                ErrorCode::LimitExceeded,
                "The mod nests too many JARs inside each other.",
            ));
        }
        let Some(data) = jar.read(&file, MAX_NESTED_BYTES)? else {
            return Err(invalid(format!("{} lists a bundled JAR that is missing.", metadata.id)));
        };
        let size = data.len() as u64;
        let bundled =
            |e: Error| Error { message: format!("A JAR bundled in {}: {}", metadata.id, e.message), ..e };
        let inner = inspect(Cursor::new(data), size, Kind::Mod, limits).map_err(bundled)?;
        // Plain libraries are allowed. They are not mods and cannot satisfy a dependency.
        if !inner.entries.iter().any(|e| e.name == "fabric.mod.json") {
            continue;
        }
        let inner = read(inner, limits, depth + 1).map_err(bundled)?;
        metadata.warnings.extend(inner.warnings.iter().cloned());
        metadata.nested.push(inner);
    }
    Ok(metadata)
}

pub(crate) fn valid_id(id: &str) -> bool {
    (2..=64).contains(&id.len())
        && id.starts_with(|c: char| c.is_ascii_lowercase())
        && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

fn parse(json: &[u8]) -> Result<(ModMetadata, Vec<String>)> {
    // Fabric accepts raw line breaks inside strings. JSON does not. Outside
    // strings they are only whitespace, so replacing them changes nothing.
    let text: Vec<u8> = json.iter().map(|&b| if b < 0x20 { b' ' } else { b }).collect();
    let text = text.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&text);
    let root: Map<String, Value> =
        serde_json::from_slice(text).map_err(|_| invalid("The mod's fabric.mod.json is not valid JSON."))?;
    if root.get("schemaVersion").and_then(Value::as_u64) != Some(1) {
        return Err(preflight(ErrorCode::UnsupportedVersion, "The mod's metadata format is not supported.")
            .versions("1", root.get("schemaVersion").map_or("none".into(), Value::to_string)));
    }
    let string = |key: &str| root.get(key).and_then(Value::as_str).map(str::to_owned);
    let id = string("id").filter(|id| valid_id(id)).ok_or_else(|| invalid("The mod has no valid ID."))?;
    let version = string("version")
        .filter(|v| !v.is_empty())
        .ok_or_else(|| invalid(format!("{id} does not state its version.")))?;
    let mut metadata = ModMetadata {
        client: string("environment").is_none_or(|e| e != "server"),
        name: string("name"),
        scene: root
            .get("custom")
            .and_then(|c| c.get("frameport:scene"))
            .map(|value| SceneSupport::deserialize(value).map_err(|e| e.to_string())),
        provides: strings(root.get("provides")).into_iter().filter(|p| valid_id(p)).collect(),
        id,
        version,
        ..Default::default()
    };
    if !metadata.client {
        metadata.warnings.push(format!("{} only runs on servers and will not load.", metadata.id));
    }
    metadata.depends = ranges(&root, "depends", &mut metadata.warnings);
    metadata.breaks = ranges(&root, "breaks", &mut metadata.warnings);
    let nested = root
        .get("jars")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|j| j.get("file")?.as_str().map(str::to_owned))
        .collect();
    Ok((metadata, nested))
}

fn strings(value: Option<&Value>) -> Vec<String> {
    match value {
        Some(Value::String(s)) => vec![s.clone()],
        Some(Value::Array(a)) => a.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect(),
        _ => Vec::new(),
    }
}

fn ranges(root: &Map<String, Value>, key: &str, warnings: &mut Vec<String>) -> BTreeMap<String, Vec<String>> {
    let mut out = BTreeMap::new();
    for (id, value) in root.get(key).and_then(Value::as_object).into_iter().flatten() {
        let all = strings(Some(value));
        let good: Vec<_> = all.iter().filter(|r| Predicate::parse(r).is_ok()).cloned().collect();
        if good.is_empty() || good.len() != all.len() {
            warnings.push(format!("The '{key}' version range for {id} could not be read."));
        }
        if !good.is_empty() {
            out.insert(id.clone(), good);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lenient_where_fabric_is() {
        let json = "\u{feff}{\"schemaVersion\":1,\"id\":\"demo\",\"version\":\"${version}\",
            \"description\":\"two\nlines\",\"depends\":{\"minecraft\":[\"26.3\",\"26.4.x\"],\"java\":\">=25\",
            \"odd\":\">x\"},\"provides\":[\"alias\",\"Bad Id\"],\"environment\":\"client\"}";
        let (m, _) = parse(json.as_bytes()).unwrap();
        assert_eq!(m.depends["minecraft"], ["26.3", "26.4.x"]);
        assert_eq!(m.depends["java"], [">=25"]);
        assert_eq!(m.provides, ["alias"]);
        assert!(m.client);
        assert_eq!(m.warnings.len(), 1);
    }

    #[test]
    fn scene_support_is_read() {
        let read = |scene: &str| {
            let json = format!(
                r#"{{"schemaVersion":1,"id":"demo","version":"1","custom":{{"frameport:scene":{scene}}}}}"#
            );
            parse(json.as_bytes()).unwrap().0.scene.unwrap()
        };
        let api = |scene: &str| read(scene).unwrap().api;
        assert_eq!(api(r#"{"interface":1,"provider":"a.b","api":[1,3]}"#), [1, 3]);
        assert_eq!(api(r#"{"interface":1,"provider":"a.b","api":2}"#), [2]);
        assert!(read(r#"{"interface":1}"#).is_err());
    }

    #[test]
    fn rejects_bad_metadata() {
        for bad in [
            "[]",
            "{}",
            r#"{"schemaVersion":2,"id":"demo","version":"1"}"#,
            r#"{"schemaVersion":1,"id":"../demo","version":"1"}"#,
            r#"{"schemaVersion":1,"id":"demo"}"#,
        ] {
            assert!(parse(bad.as_bytes()).is_err(), "{bad}");
        }
    }
}
