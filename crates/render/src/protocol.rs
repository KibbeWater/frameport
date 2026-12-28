//! Messages between Frameport and the in-game bridge.
//! docs/bridge-protocol.md is the specification.

use frameport_core::{
    Digest, ErrorCode, JobId,
    job::Applied,
    manifest::CameraPose,
    profile::VideoCodec,
    scene::{SceneData, SceneReport},
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf};

/// JVM system property holding the path of the connection file.
pub const CONNECTION_PROPERTY: &str = "frameport.bridge";
/// Tells the bridge to keep the game's window hidden.
pub const HIDE_WINDOW: &str = "-Dframeport.window=hidden";
/// Longest accepted line, including the newline.
pub const MAX_LINE: usize = 1024 * 1024;

/// Written for the bridge before the game starts. Has no `Debug`, so the
/// token cannot end up in a log.
#[derive(Clone, Serialize, Deserialize)]
pub struct ConnectionFile {
    pub bridge_version: u32,
    pub host: String,
    pub port: u16,
    pub token: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HostMessage {
    Welcome {
        bridge_version: u32,
    },
    Reject {
        code: RejectCode,
        message: String,
    },
    Start(Box<StartJob>),
    Cancel(JobKey),
    /// Ends the wait of a job that was started with `hold`.
    Proceed(JobKey),
    Ping {
        seq: u64,
    },
    Shutdown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum RejectCode {
    VersionMismatch,
    InvalidHello,
}

/// Identifies one attempt. Every job message carries it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobKey {
    pub job_id: JobId,
    pub attempt: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StartJob {
    #[serde(flatten)]
    pub key: JobKey,
    pub replay_path: PathBuf,
    /// Equal digests mean equal replays, so the bridge may keep one open.
    pub replay_digest: Digest,
    pub editor_state_path: PathBuf,
    pub output_path: PathBuf,
    pub start_tick: u32,
    pub end_tick: u32,
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub bitrate: u32,
    pub codec: VideoCodec,
    /// Exact name taken from `Hello::encoders`.
    pub encoder: String,
    pub audio: bool,
    pub supersampling: bool,
    pub initial_camera: Option<CameraPose>,
    pub warmup_frames: u32,
    pub transparent: bool,
    /// Draws the distance instead of the colours, white from this many blocks on.
    pub depth_range: Option<f64>,
    /// A shader pack has to draw. The bridge fails the job if none does.
    pub shaders: bool,
    /// Empty directory for files that belong to the video.
    pub files_path: PathBuf,
    pub camera_track: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scene: Option<StartScene>,
    /// Load everything, then wait for `Proceed` before the first frame.
    #[serde(default)]
    pub hold: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StartScene {
    #[serde(flatten)]
    pub data: SceneData,
    /// Absolute paths by the asset's name.
    pub assets: BTreeMap<String, PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)] // There is only ever one of them.
pub enum BridgeMessage {
    Accepted(JobKey),
    /// Everything before the first frame is done and the job waits.
    Held(JobKey),
    Progress {
        #[serde(flatten)]
        key: JobKey,
        phase: Phase,
        #[serde(default)]
        frames_done: Option<u64>,
        #[serde(default)]
        frames_total: Option<u64>,
    },
    Completed {
        #[serde(flatten)]
        key: JobKey,
        encoder: String,
        output_bytes: u64,
        frames: u64,
        #[serde(default)]
        substitutions: Vec<String>,
        #[serde(default)]
        timings: Option<BridgeTimings>,
        #[serde(default)]
        applied: Option<Applied>,
        #[serde(default)]
        scene: Option<SceneReport>,
    },
    Failed {
        #[serde(flatten)]
        key: JobKey,
        code: FailureCode,
        message: String,
    },
    Cancelled(JobKey),
    Log {
        level: LogLevel,
        message: String,
    },
    Pong {
        seq: u64,
    },
    #[serde(other)]
    Unknown,
}

impl BridgeMessage {
    /// The attempt a message belongs to. `None` for connection-level messages.
    pub fn key(&self) -> Option<&JobKey> {
        match self {
            Self::Accepted(key)
            | Self::Held(key)
            | Self::Cancelled(key)
            | Self::Progress { key, .. }
            | Self::Completed { key, .. }
            | Self::Failed { key, .. } => Some(key),
            Self::Log { .. } | Self::Pong { .. } | Self::Unknown => None,
        }
    }
}

/// First line on the connection. Kept apart from `BridgeMessage` and without
/// `Debug` because it holds the token.
#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename = "hello")]
pub struct Hello {
    pub bridge_version: u32,
    pub token: String,
    pub versions: Versions,
    pub encoders: Vec<EncoderInfo>,
    pub max_texture_size: u32,
    /// Absent from bridges that cannot stage scenes.
    #[serde(default)]
    pub scene_providers: Option<Vec<SceneProvider>>,
}

/// A loaded mod that can stage scenes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SceneProvider {
    pub provider: String,
    /// Version of the Java interfaces it was built for.
    pub interface: u32,
    pub api: Vec<u32>,
    #[serde(rename = "mod")]
    pub mod_id: String,
    pub version: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Versions {
    pub minecraft: String,
    pub loader: String,
    pub flashback: String,
    pub bridge: String,
    #[serde(default)]
    pub iris: Option<String>,
    #[serde(default)]
    pub sodium: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EncoderInfo {
    pub name: String,
    pub codec: VideoCodec,
    #[serde(default)]
    pub hardware: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Loading,
    Warmup,
    Rendering,
    Finishing,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BridgeTimings {
    pub load_ms: Option<u64>,
    pub held_ms: Option<u64>,
    pub warmup_ms: Option<u64>,
    pub export_ms: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogLevel {
    Debug,
    Info,
    Warn,
    Error,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum FailureCode {
    InvalidRequest,
    Busy,
    ReplayLoadFailed,
    EditorStateInvalid,
    UnsupportedSetting,
    UnsupportedEncoder,
    SceneUnsupported,
    SceneFailed,
    EncoderFailed,
    OutOfDisk,
    ExportFailed,
    #[serde(other)]
    Internal,
}

impl FailureCode {
    pub fn error_code(self) -> ErrorCode {
        match self {
            Self::InvalidRequest | Self::Busy | Self::Internal => ErrorCode::Internal,
            Self::ReplayLoadFailed | Self::EditorStateInvalid => ErrorCode::InvalidInput,
            Self::UnsupportedSetting | Self::UnsupportedEncoder => ErrorCode::UnsupportedSetting,
            Self::SceneUnsupported => ErrorCode::UnsupportedExtension,
            Self::EncoderFailed | Self::ExportFailed | Self::SceneFailed => ErrorCode::RenderFailed,
            Self::OutOfDisk => ErrorCode::InsufficientDisk,
        }
    }

    /// Whether the client can take the next job after this failure.
    pub fn keeps_client(self) -> bool {
        matches!(
            self,
            Self::ReplayLoadFailed
                | Self::EditorStateInvalid
                | Self::UnsupportedSetting
                | Self::UnsupportedEncoder
                | Self::SceneUnsupported
        )
    }

    /// Shown when the bridge's own message cannot be used.
    pub fn default_message(self) -> &'static str {
        match self {
            Self::InvalidRequest => "The bridge did not understand the request.",
            Self::Busy => "The game was still busy with another render.",
            Self::ReplayLoadFailed => "Flashback could not open the replay.",
            Self::EditorStateInvalid => "Flashback could not read the editor state.",
            Self::UnsupportedSetting => "Flashback cannot use one of the export settings.",
            Self::UnsupportedEncoder => "Flashback cannot use the requested encoder.",
            Self::SceneUnsupported => "No loaded mod can stage this scene.",
            Self::SceneFailed => "The mod that stages the scene stopped with an error.",
            Self::EncoderFailed => "The video encoder stopped with an error.",
            Self::OutOfDisk => "The disk is full.",
            Self::ExportFailed => "Flashback ended the export without a usable file.",
            Self::Internal => "The bridge reported an unexpected error.",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every JSON example in the specification must match these types.
    #[test]
    fn documented_examples_parse() {
        let doc = include_str!("../../../docs/bridge-protocol.md");
        let mut seen = std::collections::BTreeSet::new();
        for block in doc.split("```json\n").skip(1) {
            let block = block.split("```").next().unwrap();
            for message in serde_json::Deserializer::from_str(block).into_iter::<serde_json::Value>() {
                let message = message.unwrap();
                let Some(kind) = message["type"].as_str().map(str::to_owned) else {
                    serde_json::from_value::<ConnectionFile>(message).ok().unwrap();
                    continue;
                };
                let message = placeholder_digest(message);
                match kind.as_str() {
                    "hello" => assert!(serde_json::from_value::<Hello>(message).is_ok()),
                    "welcome" | "reject" | "start" | "proceed" | "cancel" | "ping" | "shutdown" => {
                        serde_json::from_value::<HostMessage>(message).unwrap();
                    }
                    _ => {
                        let parsed: BridgeMessage = serde_json::from_value(message).unwrap();
                        assert_ne!(parsed, BridgeMessage::Unknown, "{kind}");
                    }
                }
                seen.insert(kind);
            }
        }
        assert_eq!(seen.len(), 16, "{seen:?}");
    }

    fn placeholder_digest(mut message: serde_json::Value) -> serde_json::Value {
        if message.get("replay_digest").is_some() {
            message["replay_digest"] = Digest::of(b"replay").as_str().into();
        }
        message
    }

    #[test]
    fn unknown_types_codes_and_fields_are_tolerated() {
        let parse = |s: &str| serde_json::from_str::<BridgeMessage>(s).unwrap();
        assert_eq!(parse(r#"{"type":"future","x":1}"#), BridgeMessage::Unknown);
        assert_eq!(parse(r#"{"type":"pong","seq":1,"extra":2}"#), BridgeMessage::Pong { seq: 1 });
        let failed = parse(r#"{"type":"failed","job_id":"job_1","attempt":2,"code":"NEW","message":"m"}"#);
        assert!(matches!(failed, BridgeMessage::Failed { code: FailureCode::Internal, .. }));
    }

    #[test]
    fn start_is_flat() {
        let start = serde_json::json!({
            "type": "cancel", "job_id": "job_1", "attempt": 3
        });
        let message = HostMessage::Cancel(JobKey { job_id: "job_1".into(), attempt: 3 });
        assert_eq!(serde_json::to_value(message).unwrap(), start);
    }
}
