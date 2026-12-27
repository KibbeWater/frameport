//! End-to-end tests against a signed TUF repository on this machine.

mod feed;
// The stand-in installer is a shell script.
#[cfg(unix)]
mod install;
#[cfg(target_os = "macos")]
mod lifecycle;
mod support;
