//! Portable shot and batch manifests, plus offline validation.

use crate::{Error, ErrorCode, Result, Stage, paths};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// One shot. Relative input paths resolve against the manifest's directory.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ShotManifest {
    pub schema_version: u32,
    /// Caller-chosen name. Unique within a project; drives idempotency.
    pub external_id: String,
    /// For example `minecraft.flashback`.
    pub renderer: String,
    /// Profile name or ID. Bound to a frozen revision at submission.
    pub profile: String,
    pub inputs: Inputs,
    pub settings: ShotSettings,
    pub output: OutputSpec,
    /// Namespaced extra inputs, for example `com.example.actors`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extensions: BTreeMap<String, Extension>,
    /// Fields this version does not know. Reported as warnings.
    #[serde(flatten)]
    pub unknown: BTreeMap<String, Value>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Inputs {
    /// Flashback replay ZIP.
    pub replay: String,
    /// Flashback editor state JSON holding the camera track.
    pub editor_state: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ShotSettings {
    #[schemars(range(min = 2, max = 16384))]
    pub width: u32,
    #[schemars(range(min = 2, max = 16384))]
    pub height: u32,
    #[schemars(range(min = 1.0, max = 1000.0))]
    pub fps: f64,
    /// First replay tick, inclusive. There are 20 ticks per second.
    pub start_tick: u32,
    /// Last replay tick. See `frame_count` for the boundary rule.
    pub end_tick: u32,
    #[serde(default)]
    pub audio: bool,
    /// Overrides the profile's bitrate, in bits per second.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bitrate: Option<u32>,
    /// Exact encoder name, for example `libx264`. Never silently replaced.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encoder: Option<String>,
    /// Used before the first camera keyframe.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial_camera: Option<CameraPose>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CameraPose {
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub yaw: f32,
    pub pitch: f32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OutputSpec {
    /// Plain file name, no directories.
    pub filename: String,
    pub format: OutputFormat,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum OutputFormat {
    Mp4,
}

/// Versioned extension payload. `required` extensions the worker lacks are
/// rejected before dispatch; optional ones are dropped with a warning.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Extension {
    pub version: u32,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub data: Value,
    /// Logical name to a path relative to the manifest directory.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub assets: BTreeMap<String, String>,
}

/// Ordered shots sharing one frozen profile.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BatchManifest {
    pub schema_version: u32,
    pub external_id: String,
    pub shots: Vec<ShotManifest>,
}

/// Outcome of one validation pass.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ValidationReport {
    pub valid: bool,
    pub errors: Vec<Error>,
    pub warnings: Vec<String>,
    /// Checks that could not run, for example because the worker is offline.
    pub unverified: Vec<String>,
    /// Bytes that would have to be sent to the chosen worker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transfer_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_frames: Option<u64>,
}

pub const TICKS_PER_SECOND: f64 = 20.0;

impl ShotSettings {
    /// Seconds of footage between the two ticks.
    pub fn duration_seconds(&self) -> f64 {
        f64::from(self.end_tick.saturating_sub(self.start_tick)) / TICKS_PER_SECOND
    }

    /// Expected frame count, rounded to nearest. Renderers may differ by one
    /// frame at the boundary, so validation allows `FRAME_TOLERANCE`.
    pub fn frame_count(&self) -> u64 {
        (self.duration_seconds() * self.fps).round() as u64
    }
}

/// Allowed difference between expected and delivered frames.
pub const FRAME_TOLERANCE: u64 = 2;

fn bad(message: impl Into<String>) -> Error {
    Error::new(ErrorCode::InvalidManifest, Stage::Preflight, message)
}

impl ShotManifest {
    pub fn parse(json: &str) -> Result<Self> {
        let value: Value =
            serde_json::from_str(json).map_err(|e| bad(format!("Manifest is not valid JSON: {e}")))?;
        check_version(&value)?;
        serde_json::from_value(value).map_err(|e| bad(format!("Manifest does not match the schema: {e}")))
    }

    /// Format checks that need neither files nor a worker.
    pub fn check(&self) -> ValidationReport {
        let mut r = ValidationReport::default();
        let s = &self.settings;
        if self.schema_version != crate::MANIFEST_VERSION {
            r.errors.push(unsupported_version(u64::from(self.schema_version)));
        }
        if self.external_id.is_empty()
            || self.external_id.len() > 200
            || self.external_id.chars().any(crate::paths::is_deceptive)
        {
            r.errors.push(bad("external_id must be 1 to 200 printable characters."));
        }
        if self.renderer.is_empty() || self.profile.is_empty() {
            r.errors.push(bad("renderer and profile are required."));
        }
        for (name, v) in [("width", s.width), ("height", s.height)] {
            if !(2..=16384).contains(&v) || v % 2 != 0 {
                r.errors.push(bad(format!("{name} must be an even number from 2 to 16384.")));
            }
        }
        if !s.fps.is_finite() || !(1.0..=1000.0).contains(&s.fps) {
            r.errors.push(bad("fps must be between 1 and 1000."));
        }
        if s.end_tick <= s.start_tick {
            r.errors.push(bad("end_tick must be greater than start_tick."));
        } else {
            r.expected_frames = Some(s.frame_count());
            if s.frame_count() == 0 {
                r.errors.push(bad("The tick range is too short to produce a frame."));
            }
        }
        if s.bitrate == Some(0) {
            r.errors.push(bad("bitrate must be greater than zero."));
        }
        if let Err(e) = paths::check_file_name(&self.output.filename) {
            r.errors.push(e);
        } else if !self.output.filename.to_ascii_lowercase().ends_with(".mp4") {
            r.errors.push(bad("output.filename must end in .mp4."));
        }
        for name in self.extensions.keys() {
            if !name.contains('.') {
                r.errors.push(bad(format!("Extension name '{name}' must be namespaced.")));
            }
        }
        for name in self.unknown.keys() {
            r.warnings.push(format!("Unknown field '{name}' is ignored."));
        }
        r.valid = r.errors.is_empty();
        r
    }
}

impl BatchManifest {
    pub fn parse(json: &str) -> Result<Self> {
        let value: Value =
            serde_json::from_str(json).map_err(|e| bad(format!("Batch is not valid JSON: {e}")))?;
        check_version(&value)?;
        let batch: Self = serde_json::from_value(value)
            .map_err(|e| bad(format!("Batch does not match the schema: {e}")))?;
        if batch.shots.is_empty() {
            return Err(bad("A batch needs at least one shot."));
        }
        let mut ids = std::collections::HashSet::new();
        let mut files = std::collections::HashSet::new();
        for shot in &batch.shots {
            if !ids.insert(&shot.external_id) {
                return Err(bad(format!("Duplicate external_id '{}' in batch.", shot.external_id)));
            }
            // Case-insensitive: both target filesystems usually are.
            if !files.insert(shot.output.filename.to_lowercase()) {
                return Err(bad(format!("Duplicate output filename '{}' in batch.", shot.output.filename)));
            }
            if shot.profile != batch.shots[0].profile {
                return Err(bad("Every shot in a batch must use the same profile."));
            }
        }
        Ok(batch)
    }
}

fn unsupported_version(found: u64) -> Error {
    Error::new(ErrorCode::UnsupportedVersion, Stage::Preflight, "This manifest version is not supported.")
        .versions(crate::MANIFEST_VERSION.to_string(), found.to_string())
}

fn check_version(value: &Value) -> Result<()> {
    match value.get("schema_version").and_then(Value::as_u64) {
        Some(v) if v == u64::from(crate::MANIFEST_VERSION) => Ok(()),
        Some(v) => Err(unsupported_version(v)),
        None => Err(bad("schema_version is required.")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"{
      "schema_version": 1, "external_id": "sequence-01-shot-003-v2",
      "renderer": "minecraft.flashback", "profile": "cinematic",
      "inputs": {"replay": "assets/replay.zip", "editor_state": "assets/camera.json"},
      "settings": {"width": 1080, "height": 1920, "fps": 60, "start_tick": 40, "end_tick": 120, "audio": true},
      "output": {"filename": "shot-003-v2.mp4", "format": "mp4"}
    }"#;

    #[test]
    fn sample_is_valid() {
        let m = ShotManifest::parse(SAMPLE).unwrap();
        let r = m.check();
        assert!(r.valid, "{r:?}");
        assert_eq!(r.expected_frames, Some(240));
    }

    #[test]
    fn rejects_bad_values() {
        let mut m = ShotManifest::parse(SAMPLE).unwrap();
        m.settings.end_tick = 40;
        m.settings.width = 1081;
        m.output.filename = "../x.mp4".into();
        assert_eq!(m.check().errors.len(), 3);
    }

    #[test]
    fn rejects_future_version() {
        let e = ShotManifest::parse(&SAMPLE.replace("\"schema_version\": 1", "\"schema_version\": 9"))
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::UnsupportedVersion);
    }

    #[test]
    fn unknown_fields_warn_but_bad_settings_fail() {
        let m = ShotManifest::parse(&SAMPLE.replacen('{', r#"{"note": 1,"#, 1)).unwrap();
        assert_eq!(m.check().warnings.len(), 1);
        assert!(ShotManifest::parse(&SAMPLE.replace("\"fps\"", "\"fsp\"")).is_err());
    }

    #[test]
    fn batch_rejects_colliding_outputs() {
        let b = format!(
            r#"{{"schema_version":1,"external_id":"b","shots":[{SAMPLE},{}]}}"#,
            SAMPLE.replace("003-v2\",", "004\",")
        );
        assert!(BatchManifest::parse(&b).unwrap_err().message.contains("filename"));
    }
}
