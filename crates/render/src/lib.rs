//! Renderers. See docs/architecture.md and docs/bridge-protocol.md.

mod flashback;
mod job;
mod process;
pub mod protocol;
mod simulated;
mod sleep;

pub use flashback::{FlashbackConfig, FlashbackRenderer, Timeouts};
pub use simulated::{EXTENSION as SIMULATION_EXTENSION, SimulatedRenderer, Simulation};
pub use sleep::SleepGuard;
