//! Shared contract for every Frameport component.
//!
//! This crate holds data types, pure validation and the traits that connect the
//! controller, worker, renderer and transports. It performs no I/O of its own.

pub mod api;
pub mod error;
pub mod event;
pub mod ids;
pub mod job;
pub mod manifest;
pub mod paths;
pub mod peer;
pub mod profile;
pub mod traits;

pub use error::{Error, ErrorCode, ExitCode, Result, Stage};
pub use ids::*;

/// Version of the shot and batch manifest format.
pub const MANIFEST_VERSION: u32 = 1;
/// Version of the local API spoken over the Unix socket or named pipe.
pub const API_VERSION: u32 = 1;
/// Version of the event envelope.
pub const EVENT_VERSION: u32 = 1;
/// Newest peer protocol this build speaks.
pub const PEER_PROTOCOL_VERSION: u32 = 1;
/// Oldest peer protocol this build still accepts.
pub const PEER_PROTOCOL_MIN: u32 = 1;
/// Version of the contract between Rust and the in-game bridge.
pub const BRIDGE_VERSION: u32 = 1;
/// Renderer identifier for the public Flashback adapter.
pub const RENDERER_FLASHBACK: &str = "minecraft.flashback";
/// The only Flashback version the bridge works with.
pub const FLASHBACK_VERSION: &str = "0.50.0";
/// Renderer identifier for the deterministic simulated renderer.
pub const RENDERER_SIMULATED: &str = "frameport.simulated";

/// Wall-clock timestamp in RFC 3339 form, UTC.
#[derive(
    Clone, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[serde(transparent)]
pub struct Timestamp(pub String);

impl Timestamp {
    pub fn now() -> Self {
        Self::from_unix_millis((time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000) as i64)
    }

    /// Fixed-width millisecond precision, so string order is time order.
    pub fn from_unix_millis(ms: i64) -> Self {
        let t = time::OffsetDateTime::from_unix_timestamp_nanos(i128::from(ms) * 1_000_000)
            .unwrap_or(time::OffsetDateTime::UNIX_EPOCH);
        Self(format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
            t.year(),
            u8::from(t.month()),
            t.day(),
            t.hour(),
            t.minute(),
            t.second(),
            t.millisecond()
        ))
    }

    pub fn unix_millis(&self) -> Option<i64> {
        time::OffsetDateTime::parse(&self.0, &time::format_description::well_known::Rfc3339)
            .ok()
            .map(|t| (t.unix_timestamp_nanos() / 1_000_000) as i64)
    }
}
