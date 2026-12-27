//! Profiles, frozen revisions and difference reports.

use crate::{Digest, Error, ProfileId, Timestamp, peer::Permission};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Editable description of a reproducible Minecraft environment.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProfileSpec {
    pub schema_version: u32,
    /// Unique, for example `cinematic`.
    pub name: String,
    pub renderer: String,
    pub runtime: RuntimeSpec,
    #[serde(default)]
    pub mods: Vec<ModEntry>,
    #[serde(default)]
    pub shader: Option<ShaderSelection>,
    /// Highest priority first.
    #[serde(default)]
    pub resource_packs: Vec<PackEntry>,
    #[serde(default)]
    pub game: GameSettings,
    #[serde(default)]
    pub export: ExportDefaults,
    /// Text configuration files, keyed by path relative to the game directory.
    /// Only paths under `config/` and `shaderpacks/*.txt` are accepted.
    #[serde(default)]
    pub config_files: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RuntimeSpec {
    pub minecraft: String,
    pub fabric_loader: String,
    pub java_major: u32,
    /// Heap limit in MiB.
    pub memory_mb: u32,
}

/// Where content comes from. Paths never leave the machine that owns them.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ContentSource {
    Modrinth {
        project_id: String,
        version_id: String,
    },
    /// Imported on the controller. `label` is a display name, not a path.
    Local {
        label: String,
    },
    /// Must already be installed on the worker, for example Flashback itself,
    /// whose licence does not permit redistribution.
    WorkerProvided {
        label: String,
    },
}

/// One content-addressed file.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AssetRef {
    pub digest: Digest,
    pub size: u64,
    pub filename: String,
    pub source: ContentSource,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ModEntry {
    /// Fabric mod ID, for example `sodium`.
    pub id: String,
    pub version: String,
    pub enabled: bool,
    pub asset: AssetRef,
}

/// A ZIP is one object. A folder is a tree of files, so only changes transfer.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PackContent {
    Zip { asset: AssetRef },
    Folder { name: String, files: Vec<AssetFile>, source: ContentSource },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AssetFile {
    /// `/`-separated path inside the pack.
    pub path: String,
    pub digest: Digest,
    pub size: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PackEntry {
    pub enabled: bool,
    pub content: PackContent,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ShaderSelection {
    pub enabled: bool,
    pub content: PackContent,
    /// Preset named by the pack's own `shaders.properties`.
    #[serde(default)]
    pub preset: Option<String>,
    /// Option overrides, written to the pack's Iris settings file.
    #[serde(default)]
    pub options: BTreeMap<String, String>,
}

/// `None` leaves the game default in place.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct GameSettings {
    pub render_distance: Option<u32>,
    pub simulation_distance: Option<u32>,
    /// Multiplier, 0.5 to 5.0.
    pub entity_distance: Option<f64>,
    /// `fast`, `fancy` or `fabulous`.
    pub graphics: Option<String>,
    /// `off`, `fast` or `fancy`.
    pub clouds: Option<String>,
    /// `all`, `decreased` or `minimal`.
    pub particles: Option<String>,
    pub biome_blend: Option<u32>,
    pub gui_scale: Option<u32>,
    pub pause_on_lost_focus: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExportDefaults {
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub bitrate: u32,
    pub codec: VideoCodec,
    pub encoder: EncoderPolicy,
    pub audio: bool,
    /// Frames rendered and discarded before the first full take.
    pub warmup_frames: u32,
    pub supersampling: bool,
}

impl Default for ExportDefaults {
    fn default() -> Self {
        Self::cinematic()
    }
}

impl ExportDefaults {
    pub fn preview() -> Self {
        Self {
            width: 540,
            height: 960,
            fps: 15.0,
            bitrate: 8_000_000,
            warmup_frames: 10,
            ..Self::cinematic()
        }
    }
    pub fn cinematic() -> Self {
        Self {
            width: 1080,
            height: 1920,
            fps: 60.0,
            bitrate: 32_000_000,
            codec: VideoCodec::H264,
            encoder: EncoderPolicy::PreferSoftware,
            audio: true,
            warmup_frames: 60,
            supersampling: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum VideoCodec {
    H264,
    H265,
    Av1,
    /// Nearly lossless, for editing. Only in MOV files.
    Prores,
}

impl VideoCodec {
    /// As it is written in manifests.
    pub fn name(self) -> &'static str {
        match self {
            Self::H264 => "h264",
            Self::H265 => "h265",
            Self::Av1 => "av1",
            Self::Prores => "prores",
        }
    }

    /// Whether FFmpeg's encoder of this name writes the codec.
    pub fn is_written_by(self, encoder: &str) -> bool {
        let parts: &[&str] = match self {
            Self::H264 => &["264"],
            Self::H265 => &["265", "hevc"],
            Self::Av1 => &["av1", "librav1e"],
            Self::Prores => &["prores"],
        };
        parts.iter().any(|part| encoder.contains(part))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "policy", content = "name", rename_all = "snake_case")]
pub enum EncoderPolicy {
    /// libx264 where available, otherwise the worker's first encoder.
    PreferSoftware,
    PreferHardware,
    /// Fails preflight when the worker lacks it.
    Exact(String),
}

/// Immutable resolved inputs. `digest` covers the canonical JSON of `spec`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ProfileRevision {
    pub profile_id: ProfileId,
    /// 1, 2, 3… within the profile.
    pub number: u32,
    pub digest: Digest,
    pub created_at: Timestamp,
    pub spec: ProfileSpec,
}

impl ProfileSpec {
    /// Stable digest of the resolved environment. The profile's name and its
    /// export defaults do not affect the installed instance but do affect the
    /// result, so the whole spec is covered.
    pub fn digest(&self) -> Digest {
        // serde_json maps are ordered here because every map is a BTreeMap.
        Digest::of(&serde_json::to_vec(self).expect("profile spec serializes"))
    }

    /// Every referenced object with its size, without duplicates.
    pub fn assets(&self) -> BTreeMap<Digest, u64> {
        let mut out = BTreeMap::new();
        for m in self.mods.iter().filter(|m| m.enabled) {
            out.insert(m.asset.digest.clone(), m.asset.size);
        }
        let shader = self.shader.iter().filter(|s| s.enabled).map(|s| &s.content);
        let packs = self.resource_packs.iter().filter(|p| p.enabled).map(|p| &p.content);
        for content in shader.chain(packs) {
            match content {
                PackContent::Zip { asset } => {
                    out.insert(asset.digest.clone(), asset.size);
                }
                PackContent::Folder { files, .. } => {
                    out.extend(files.iter().map(|f| (f.digest.clone(), f.size)));
                }
            }
        }
        out
    }
}

/// What a worker needs before it can activate a revision.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct DiffReport {
    /// True when nothing is missing, unapproved or incompatible.
    pub ready: bool,
    pub missing: Vec<MissingAsset>,
    pub transfer_bytes: u64,
    /// Content needing local approval on the worker.
    pub approvals: Vec<ApprovalNeed>,
    pub problems: Vec<Error>,
    /// Requested values the worker will change, with the reason.
    pub substitutions: Vec<String>,
    pub free_bytes: u64,
    pub required_bytes: u64,
    pub restart: RestartNeed,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct MissingAsset {
    pub digest: Digest,
    pub size: u64,
    pub label: String,
    pub source: ContentSource,
}

/// What the worker's user is asked. An approval covers exactly this, so the
/// same file under another name or for another purpose needs its own.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ApprovalNeed {
    pub permission: Permission,
    pub digest: Digest,
    pub label: String,
    pub version: String,
    pub source: ContentSource,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RestartNeed {
    #[default]
    None,
    ReloadResources,
    RestartClient,
}
