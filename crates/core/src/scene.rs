//! Scenes that a mod in the profile stages for one shot.
//!
//! Frameport carries the options and files and never looks inside them. Only
//! the provider, a Fabric mod, knows what they mean.

use crate::{
    Digest, Error, ErrorCode, Result, Stage,
    job::InputRef,
    manifest::{Extension, ShotManifest},
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;

/// Name of the manifest extension.
pub const EXTENSION: &str = "dev.frameport.scene";
pub const VERSION: u32 = 1;
/// Version of the Java interfaces that providers implement.
pub const INTERFACE_VERSION: u32 = 1;

pub const MAX_ASSETS: usize = 256;
pub const MAX_ASSET_BYTES: u64 = 64 << 20;
pub const MAX_TOTAL_BYTES: u64 = 256 << 20;
/// The options travel to the game in one message.
pub const MAX_OPTIONS_BYTES: usize = 64 << 10;

/// The extension's `data`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SceneData {
    /// Which provider stages the shot, for example `com.example.staging`.
    pub provider: String,
    /// Version of the provider's own data format.
    #[schemars(range(min = 1))]
    pub provider_api: u32,
    /// Passed to the provider as they are.
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub options: Map<String, Value>,
}

/// What became of a scene.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SceneReport {
    pub provider: String,
    pub provider_api: u32,
    /// The mod that offered the provider.
    #[serde(rename = "mod")]
    pub mod_id: String,
    pub mod_version: String,
    pub assets: u32,
    /// From the start of the provider until it was ready.
    pub setup_ms: u64,
    /// Blocks that the scene changed.
    pub blocks: u32,
    pub textures: u32,
    pub warnings: Vec<String>,
}

fn bad(message: impl Into<String>) -> Error {
    Error::new(ErrorCode::InvalidManifest, Stage::Preflight, message)
}

fn too_large(message: String) -> Error {
    Error::new(ErrorCode::LimitExceeded, Stage::Preflight, message)
}

fn plain(text: &str, most: usize) -> bool {
    text.len() <= most
        && text.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && text.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b))
}

/// Whether a file that comes with a video may have this name.
pub fn is_file_name(name: &str) -> bool {
    plain(name, 64) && crate::paths::check_file_name(name).is_ok()
}

/// The shot's scene, if it has one that this version can read.
pub fn of(manifest: &ShotManifest) -> Option<(&Extension, SceneData)> {
    let extension = manifest.extensions.get(EXTENSION).filter(|e| e.version == VERSION)?;
    Some((extension, SceneData::deserialize(&extension.data).ok()?))
}

/// Checks the extension without files. Newer versions are left to the worker,
/// which refuses or ignores them.
pub fn check(extension: &Extension) -> Vec<Error> {
    if extension.version > VERSION {
        return Vec::new();
    }
    if extension.version != VERSION {
        return vec![bad(format!("Version {} of {EXTENSION} does not exist.", extension.version))];
    }
    let data = match SceneData::deserialize(&extension.data) {
        Ok(data) => data,
        Err(e) => return vec![bad(format!("The data of {EXTENSION} is not valid: {e}."))],
    };
    let mut errors = Vec::new();
    if !plain(&data.provider, 100) {
        errors.push(bad(
            "A scene provider's name needs lower-case letters, digits, dots, dashes or underscores.",
        ));
    }
    if data.provider_api == 0 {
        errors.push(bad("provider_api starts at 1."));
    }
    if serde_json::to_vec(&data.options).map_or(0, |o| o.len()) > MAX_OPTIONS_BYTES {
        errors.push(too_large(format!(
            "The scene's options are larger than {} KiB. Put large data into an asset.",
            MAX_OPTIONS_BYTES >> 10
        )));
    }
    if extension.assets.len() > MAX_ASSETS {
        errors.push(too_large(format!("A scene can have at most {MAX_ASSETS} assets.")));
    }
    if let Some(name) = extension.assets.keys().find(|name| !plain(name, 64)) {
        errors.push(bad(format!(
            "'{name}' cannot name a scene asset. Use up to 64 lower-case letters, digits, dots, dashes or \
             underscores."
        )));
    }
    errors
}

/// Checks the sizes of a scene's files. `inputs` has the keys of
/// `JobOffer::inputs`.
pub fn check_sizes(inputs: &BTreeMap<String, InputRef>) -> Result<()> {
    let prefix = format!("ext/{EXTENSION}/");
    // Assets may share a file. It is sent once.
    let mut files: BTreeMap<&Digest, u64> = BTreeMap::new();
    for (name, input) in inputs {
        let Some(asset) = name.strip_prefix(&prefix) else { continue };
        if input.size > MAX_ASSET_BYTES {
            return Err(too_large(format!(
                "The scene asset '{asset}' is larger than {} MiB.",
                MAX_ASSET_BYTES >> 20
            )));
        }
        files.insert(&input.digest, input.size);
    }
    if files.values().fold(0, |sum: u64, size| sum.saturating_add(*size)) > MAX_TOTAL_BYTES {
        return Err(too_large(format!("The scene's files are larger than {} MiB.", MAX_TOTAL_BYTES >> 20)));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn extension(change: impl FnOnce(&mut Value)) -> Extension {
        let mut value = json!({
            "version": 1, "required": true,
            "data": {"provider": "com.example.staging", "provider_api": 1, "options": {"crowd": true}},
            "assets": {"cast": "scene/cast.tsv", "skin_0": "scene/skins/0.png"}
        });
        change(&mut value);
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn finds_what_is_wrong() {
        assert_eq!(check(&extension(|_| {})), []);
        assert_eq!(check(&extension(|v| v["version"] = json!(2))), []);
        type Change = fn(&mut Value);
        let cases: [(Change, &str); 8] = [
            (|v| v["version"] = json!(0), "does not exist"),
            (|v| v["data"] = Value::Null, "is not valid"),
            (|v| v["data"]["extra"] = json!(1), "is not valid"),
            (|v| v["data"]["provider"] = json!("Bad Name"), "provider's name"),
            (|v| v["data"]["provider_api"] = json!(0), "starts at 1"),
            (|v| v["data"]["options"]["text"] = json!("x".repeat(70_000)), "options are larger"),
            (|v| v["assets"]["../a"] = json!("a"), "cannot name"),
            (|v| (0..300).for_each(|n| v["assets"][format!("a{n}")] = json!("a")), "at most 256"),
        ];
        for (change, expected) in cases {
            let errors = check(&extension(change));
            assert!(errors.len() == 1 && errors[0].message.contains(expected), "{expected}: {errors:?}");
        }
    }

    #[test]
    fn sizes_count_shared_files_once() {
        let input = |content: &str, size| InputRef {
            digest: Digest::of(content.as_bytes()),
            size,
            filename: "a.png".into(),
        };
        let name = |asset: &str| format!("ext/{EXTENSION}/{asset}");
        let mut inputs = BTreeMap::from([("replay".to_owned(), input("r", 1 << 40))]);
        for n in 0..5 {
            inputs.insert(name(&n.to_string()), input("same", MAX_ASSET_BYTES));
        }
        check_sizes(&inputs).unwrap();
        for n in 0..5 {
            inputs.insert(name(&n.to_string()), input(&n.to_string(), MAX_ASSET_BYTES));
        }
        assert!(check_sizes(&inputs).unwrap_err().message.contains("256 MiB"));
        let large = BTreeMap::from([(name("a"), input("a", MAX_ASSET_BYTES + 1))]);
        assert!(check_sizes(&large).unwrap_err().message.contains("'a'"));
    }

    #[test]
    fn file_names_are_safe() {
        for name in ["camera.json", "chat-1.png", "0"] {
            assert!(is_file_name(name), "{name}");
        }
        for name in ["", ".", "..", ".hidden", "a/b", "a\\b", "A.png", "nul.txt", "a.", &"x".repeat(65)] {
            assert!(!is_file_name(name), "{name}");
        }
    }
}
