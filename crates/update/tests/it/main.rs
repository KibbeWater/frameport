//! End-to-end tests against a signed TUF repository on this machine.

mod feed;
// The stand-in installer is a shell script.
#[cfg(unix)]
mod install;
mod support;
