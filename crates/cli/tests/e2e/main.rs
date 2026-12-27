//! The real `frameport` binary with a real service and the simulated renderer.

mod documents;
mod examples;
mod harness;
mod lifecycle;
mod recovery;
mod remote;
mod streams;
#[cfg(target_os = "macos")]
mod updates;
