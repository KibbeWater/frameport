//! Renderers. See docs/architecture.md and docs/bridge-protocol.md.

mod flashback;
mod job;
mod monitor;
mod process;
pub mod protocol;
mod simulated;
mod sleep;
mod spare;

pub use flashback::{FlashbackConfig, FlashbackRenderer, Timeouts};
pub use simulated::{EXTENSION as SIMULATION_EXTENSION, SimulatedRenderer, Simulation};
pub use sleep::SleepGuard;

/// This computer's parts, with the settings that suit them.
pub fn hardware() -> frameport_core::api::Hardware {
    spare::advise(monitor::parts())
}
