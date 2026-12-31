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
pub mod scene;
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
pub const PEER_PROTOCOL_VERSION: u32 = 3;
/// Oldest peer protocol this build still accepts.
pub const PEER_PROTOCOL_MIN: u32 = 2;
/// Version of the contract between Rust and the in-game bridge.
pub const BRIDGE_VERSION: u32 = 3;
/// Renderer identifier for the public Flashback adapter.
pub const RENDERER_FLASHBACK: &str = "minecraft.flashback";
/// The Flashback versions the bridge works with, both included.
pub const FLASHBACK_OLDEST: &str = "0.43.6";
pub const FLASHBACK_NEWEST: &str = "0.50.0";
/// The same for people.
pub const FLASHBACK_VERSIONS: &str = "0.43.6 to 0.50.0";
/// Renderer identifier for the deterministic simulated renderer.
pub const RENDERER_SIMULATED: &str = "frameport.simulated";

/// Whether the bridge works with this Flashback. Ignores build metadata.
pub fn supports_flashback(version: &str) -> bool {
    let number = |text: &str| {
        let parts: Vec<u32> = text.split('.').map(|part| part.parse().ok()).collect::<Option<_>>()?;
        (parts.len() == 3).then_some(parts)
    };
    let version = number(version.split('+').next().unwrap_or_default());
    version.is_some() && (number(FLASHBACK_OLDEST)..=number(FLASHBACK_NEWEST)).contains(&version)
}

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn supports_a_range_of_flashback_versions() {
        for version in [FLASHBACK_OLDEST, "0.43.7", "0.44.0", FLASHBACK_NEWEST, "0.50.0+mc26.3"] {
            assert!(supports_flashback(version), "{version}");
        }
        for version in ["0.43.5", "0.50.1", "0.5.0", "1.0.0", "0.50", "0.50.0-beta.1", "none", ""] {
            assert!(!supports_flashback(version), "{version}");
        }
        assert_eq!(FLASHBACK_VERSIONS, format!("{FLASHBACK_OLDEST} to {FLASHBACK_NEWEST}"));
    }
}
