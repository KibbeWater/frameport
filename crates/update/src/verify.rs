//! Checks that the operating system trusts a payload and that it was signed
//! by the expected publisher.

use crate::feed::rejected;
use async_trait::async_trait;
use frameport_core::Result;
use std::path::Path;

/// Tests replace this. Production code uses [`SystemVerifier`].
#[async_trait]
pub trait PlatformVerifier: Send + Sync {
    /// `payload` is an `.app` bundle on macOS and an installer on Windows.
    async fn verify(&self, payload: &Path) -> Result<()>;
}

/// Uses `codesign` and `spctl` on macOS and WinVerifyTrust on Windows.
pub struct SystemVerifier {
    identity: Option<String>,
}

impl SystemVerifier {
    /// `identity` is the Apple team identifier on macOS and the certificate's
    /// common name on Windows. Without one, every payload is refused.
    pub fn new(identity: Option<String>) -> Self {
        Self { identity: identity.filter(|i| !i.trim().is_empty()) }
    }

    /// Identity compiled in through `FRAMEPORT_MACOS_TEAM_ID` or
    /// `FRAMEPORT_WINDOWS_PUBLISHER`.
    pub fn embedded() -> Self {
        let identity = if cfg!(target_os = "macos") {
            option_env!("FRAMEPORT_MACOS_TEAM_ID")
        } else {
            option_env!("FRAMEPORT_WINDOWS_PUBLISHER")
        };
        Self::new(identity.map(str::to_owned))
    }
}

#[async_trait]
impl PlatformVerifier for SystemVerifier {
    async fn verify(&self, payload: &Path) -> Result<()> {
        let Some(identity) = &self.identity else {
            return Err(rejected(
                "This build does not know which publisher to expect, so it cannot install updates. \
                 Install the new version from the download page.",
            ));
        };
        platform::verify(payload, identity).await
    }
}

#[cfg(any(target_os = "macos", windows))]
fn untrusted() -> frameport_core::Error {
    rejected("The update is not signed by the Frameport publisher. Nothing was installed.")
}

#[cfg(target_os = "macos")]
mod platform {
    use super::*;
    use std::process::Stdio;
    use tokio::process::Command;

    pub async fn verify(bundle: &Path, team: &str) -> Result<()> {
        // The identifier becomes part of a requirement expression.
        if team.len() != 10 || !team.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit()) {
            return Err(rejected("The expected Apple team identifier in this build is not valid."));
        }
        // Apple's own Developer ID requirement, narrowed to one team.
        let requirement = format!(
            "=anchor apple generic and certificate 1[field.1.2.840.113635.100.6.2.6] \
             and certificate leaf[field.1.2.840.113635.100.6.1.13] \
             and certificate leaf[subject.OU] = \"{team}\""
        );
        let mut codesign = Command::new("/usr/bin/codesign");
        codesign.args(["--verify", "--deep", "--strict", "-R", &requirement]).arg(bundle);
        // Gatekeeper adds notarization and revocation.
        let mut gatekeeper = Command::new("/usr/sbin/spctl");
        gatekeeper.args(["--assess", "--type", "execute"]).arg(bundle);

        for mut command in [codesign, gatekeeper] {
            let output = command.stdin(Stdio::null()).kill_on_drop(true).output().await?;
            if !output.status.success() {
                tracing::warn!(status = %output.status, "platform signature check failed");
                return Err(super::untrusted());
            }
        }
        Ok(())
    }
}

#[cfg(windows)]
#[path = "verify_windows.rs"]
mod platform;

#[cfg(not(any(target_os = "macos", windows)))]
mod platform {
    use super::*;

    pub async fn verify(_: &Path, _: &str) -> Result<()> {
        Err(rejected("Automatic updates are not available on this operating system."))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use frameport_core::ErrorCode;

    #[tokio::test]
    async fn refuses_without_an_expected_publisher() {
        for identity in [None, Some(String::new()), Some("  ".into())] {
            let e = SystemVerifier::new(identity).verify(Path::new("Frameport.app")).await.unwrap_err();
            assert_eq!(e.code, ErrorCode::UpdateRejected);
        }
    }

    /// The system calculator is validly signed, but not by a Developer ID team.
    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn refuses_another_publisher_and_unsigned_code() {
        let dir = tempfile::tempdir().unwrap();
        let unsigned = dir.path().join("Frameport.app");
        std::fs::create_dir_all(unsigned.join("Contents/MacOS")).unwrap();
        let verifier = SystemVerifier::new(Some("ABCDE12345".into()));
        for app in [Path::new("/System/Applications/Calculator.app"), &unsigned] {
            assert_eq!(verifier.verify(app).await.unwrap_err().code, ErrorCode::UpdateRejected);
        }
        let injected = SystemVerifier::new(Some("A\" or true".into()));
        assert!(injected.verify(&unsigned).await.unwrap_err().message.contains("team identifier"));
    }
}
