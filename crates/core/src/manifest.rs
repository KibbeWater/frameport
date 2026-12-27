//! Portable shot and batch manifests, plus offline validation.

use crate::{
    Error, ErrorCode, RENDERER_FLASHBACK, Result, Stage, paths,
    profile::{EncoderPolicy, ExportDefaults, VideoCodec},
    scene,
};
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
    /// Overrides the profile's codec.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codec: Option<VideoCodec>,
    /// Exact encoder name, for example `libx264`. Never silently replaced.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encoder: Option<String>,
    /// Used before the first camera keyframe.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial_camera: Option<CameraPose>,
    /// Overrides whether the profile renders at twice the size and scales down.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supersampling: Option<bool>,
    /// Overrides the profile's number of frames that are rendered and thrown
    /// away first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(max = 3600))]
    pub warmup_frames: Option<u32>,
    /// What the picture shows.
    #[serde(default, skip_serializing_if = "Pass::is_color")]
    pub pass: Pass,
    /// Distance in blocks at which a depth pass is white. 128 if absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 4096))]
    pub depth_range: Option<f64>,
    /// Keeps the alpha channel. Needs `prores`, and an editor state that does
    /// not draw the sky.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub transparent: bool,
    /// Also delivers `camera.json` with the camera of every frame.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub camera_track: bool,
}

/// Renders of the same shot fit on top of each other, so passes can be
/// combined later.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Pass {
    #[default]
    Color,
    /// Distance from the camera as grey. Black is at the camera, white at
    /// `depth_range` and beyond.
    Depth,
}

impl Pass {
    fn is_color(&self) -> bool {
        *self == Self::Color
    }
}

/// Export settings after a shot's own have replaced the profile's.
#[derive(Clone, Debug, PartialEq)]
pub struct Export {
    pub codec: VideoCodec,
    pub encoder: EncoderPolicy,
    pub bitrate: u32,
    pub supersampling: bool,
    pub warmup_frames: u32,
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
    /// QuickTime, which can also hold ProRes.
    Mov,
}

impl OutputSpec {
    /// The filename without its ending. The report and the log share it.
    pub fn stem(&self) -> &str {
        self.filename.rsplit_once('.').map_or(&self.filename, |(stem, _)| stem)
    }
}

impl OutputFormat {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Mp4 => "mp4",
            Self::Mov => "mov",
        }
    }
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
    /// Where a depth pass is white. `None` for a pass in colour.
    pub fn depth_range(&self) -> Option<f64> {
        (self.pass == Pass::Depth).then(|| self.depth_range.unwrap_or(DEFAULT_DEPTH_RANGE))
    }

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
        if s.warmup_frames.is_some_and(|n| n > MAX_WARMUP_FRAMES) {
            r.errors.push(bad(format!("warmup_frames can be at most {MAX_WARMUP_FRAMES}.")));
        }
        if s.depth_range.is_some_and(|d| !(1.0..=MAX_DEPTH_RANGE).contains(&d)) {
            r.errors.push(bad(format!("depth_range must be between 1 and {MAX_DEPTH_RANGE} blocks.")));
        } else if s.depth_range.is_some() && s.pass != Pass::Depth {
            r.errors.push(bad("depth_range needs the pass depth."));
        }
        if s.pass == Pass::Depth && s.transparent {
            r.errors.push(bad("A depth pass has no transparency."));
        }
        if let Some(codec) = s.codec {
            r.errors.extend(self.check_codec(codec));
        }
        let ending = format!(".{}", self.output.format.extension());
        if let Err(e) = paths::check_file_name(&self.output.filename) {
            r.errors.push(e);
        } else if !self.output.filename.to_ascii_lowercase().ends_with(&ending) {
            r.errors.push(bad(format!("output.filename must end in {ending}.")));
        }
        for name in self.extensions.keys() {
            if !name.contains('.') {
                r.errors.push(bad(format!("Extension name '{name}' must be namespaced.")));
            }
        }
        if self.renderer == RENDERER_FLASHBACK
            && let Some(extension) = self.extensions.get(scene::EXTENSION)
        {
            r.errors.extend(scene::check(extension));
        }
        for name in self.unknown.keys() {
            r.warnings.push(format!("Unknown field '{name}' is ignored."));
        }
        r.valid = r.errors.is_empty();
        r
    }

    fn check_codec(&self, codec: VideoCodec) -> Option<Error> {
        let problem = match (codec, self.output.format) {
            (VideoCodec::Prores, OutputFormat::Mp4) => "ProRes needs the format mov.",
            (VideoCodec::Av1, OutputFormat::Mov) => "AV1 needs the format mp4.",
            (VideoCodec::Prores, _) => return None,
            _ if self.settings.transparent => "Transparency needs the codec prores and the format mov.",
            _ => return None,
        };
        Some(bad(problem))
    }

    /// Combines the shot's settings with its profile's.
    pub fn export(&self, profile: &ExportDefaults) -> Result<Export> {
        let s = &self.settings;
        let codec = s.codec.unwrap_or(profile.codec);
        if let Some(e) = self.check_codec(codec) {
            return Err(e);
        }
        let encoder = match (&s.encoder, &profile.encoder) {
            (Some(name), _) => EncoderPolicy::Exact(name.clone()),
            // The profile's encoder is for its own codec.
            (None, EncoderPolicy::Exact(_)) if codec != profile.codec => EncoderPolicy::PreferSoftware,
            (None, policy) => policy.clone(),
        };
        Ok(Export {
            codec,
            encoder,
            bitrate: s.bitrate.unwrap_or(profile.bitrate),
            supersampling: s.supersampling.unwrap_or(profile.supersampling),
            warmup_frames: s.warmup_frames.unwrap_or(profile.warmup_frames),
        })
    }
}

const MAX_WARMUP_FRAMES: u32 = 3600;
/// The game never draws farther than this.
const MAX_DEPTH_RANGE: f64 = 4096.0;
const DEFAULT_DEPTH_RANGE: f64 = 128.0;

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
            // The reports of a.mp4 and a.mov would have the same name.
            if !files.insert(shot.output.stem().to_lowercase()) {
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
    use serde_json::json;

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
        // Both would write shot-003-v2.json.
        let other = b.replacen("-v2.mp4\", \"format\": \"mp4", "-v2.mov\", \"format\": \"mov", 1);
        assert_ne!(b, other);
        assert!(BatchManifest::parse(&other).unwrap_err().message.contains("filename"));
    }

    fn with(settings: Value, output: Value) -> ShotManifest {
        let mut m: Value = serde_json::from_str(SAMPLE).unwrap();
        for (key, value) in settings.as_object().unwrap() {
            m["settings"][key] = value.clone();
        }
        m["output"] = output;
        ShotManifest::parse(&m.to_string()).unwrap()
    }

    #[test]
    fn output_settings_have_to_fit_together() {
        let (mp4, mov) =
            (json!({"filename": "a.mp4", "format": "mp4"}), json!({"filename": "a.MOV", "format": "mov"}));
        let prores = json!({"codec": "prores", "transparent": true, "camera_track": true});
        for (settings, output) in [
            (json!({}), &mov),
            (json!({"pass": "depth", "supersampling": false, "warmup_frames": 0}), &mp4),
            (json!({"pass": "depth", "depth_range": 32.5}), &mp4),
            (prores.clone(), &mov),
        ] {
            let report = with(settings, output.clone()).check();
            assert!(report.valid, "{report:?}");
        }
        for (settings, output, expected) in [
            (json!({}), json!({"filename": "a.mp4", "format": "mov"}), "must end in .mov"),
            (json!({"codec": "prores"}), mp4.clone(), "ProRes needs"),
            (json!({"codec": "av1"}), mov.clone(), "AV1 needs"),
            (json!({"codec": "h264", "transparent": true}), mov.clone(), "Transparency needs"),
            (json!({"codec": "prores", "transparent": true, "pass": "depth"}), mov.clone(), "depth pass"),
            (json!({"depth_range": 32}), mp4.clone(), "depth_range needs"),
            (json!({"pass": "depth", "depth_range": 0}), mp4.clone(), "depth_range must"),
            (json!({"warmup_frames": 5000}), mp4.clone(), "at most 3600"),
        ] {
            let errors = with(settings, output).check().errors;
            assert!(errors.len() == 1 && errors[0].message.contains(expected), "{expected}: {errors:?}");
        }
    }

    #[test]
    fn a_shot_overrides_its_profile() {
        let mp4 = json!({"filename": "a.mp4", "format": "mp4"});
        let profile =
            ExportDefaults { encoder: EncoderPolicy::Exact("libx264".into()), ..ExportDefaults::cinematic() };
        let plain = with(json!({}), mp4.clone()).export(&profile).unwrap();
        assert_eq!((plain.codec, &plain.encoder), (profile.codec, &profile.encoder));
        assert_eq!(plain.warmup_frames, profile.warmup_frames);
        let settings = json!({"codec": "h265", "warmup_frames": 3, "supersampling": !profile.supersampling});
        let own = with(settings, mp4.clone()).export(&profile).unwrap();
        assert_eq!((own.codec, own.warmup_frames), (VideoCodec::H265, 3));
        assert_eq!((own.encoder, own.supersampling), (EncoderPolicy::PreferSoftware, !profile.supersampling));
        // Only the profile's codec shows that this cannot work.
        let transparent = with(json!({"transparent": true}), mp4);
        assert!(transparent.check().valid && transparent.export(&profile).is_err());
    }
}
