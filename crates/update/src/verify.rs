//! Checks the platform signature of a payload.
//!
//! Every payload has already passed the signed update metadata. Builds with
//! platform signing also require the operating system to trust the payload and
//! the expected publisher to have signed it.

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
    expect: Expect,
}

enum Expect {
    Publisher(String),
    /// Releases for this platform have no publisher's signature.
    NoPublisher,
    /// The build does not say. Every payload is refused.
    Unknown,
}

impl SystemVerifier {
    /// `identity` is the Apple team identifier on macOS and the certificate's
    /// common name on Windows. Without one, every payload is refused.
    pub fn new(identity: Option<String>) -> Self {
        let identity = identity.filter(|i| !i.trim().is_empty());
        Self { expect: identity.map_or(Expect::Unknown, Expect::Publisher) }
    }

    /// For releases that are signed with the update keys only.
    pub fn without_publisher() -> Self {
        Self { expect: Expect::NoPublisher }
    }

    /// Identity compiled in through `FRAMEPORT_MACOS_TEAM_ID` or
    /// `FRAMEPORT_WINDOWS_PUBLISHER`. An identity always wins over
    /// `FRAMEPORT_PLATFORM_SIGNING=off`.
    pub fn embedded() -> Self {
        let identity = if cfg!(target_os = "macos") {
            option_env!("FRAMEPORT_MACOS_TEAM_ID")
        } else {
            option_env!("FRAMEPORT_WINDOWS_PUBLISHER")
        };
        match Self::new(identity.map(str::to_owned)) {
            Self { expect: Expect::Unknown } if option_env!("FRAMEPORT_PLATFORM_SIGNING") == Some("off") => {
                Self::without_publisher()
            }
            verifier => verifier,
        }
    }

    /// False if updates of this build are protected by the update keys alone.
    pub fn checks_publisher(&self) -> bool {
        !matches!(self.expect, Expect::NoPublisher)
    }
}

#[async_trait]
impl PlatformVerifier for SystemVerifier {
    async fn verify(&self, payload: &Path) -> Result<()> {
        match &self.expect {
            Expect::Publisher(identity) => platform::verify(payload, identity).await,
            Expect::NoPublisher => platform::verify_intact(payload).await,
            Expect::Unknown => Err(rejected(
                "This build does not know which publisher to expect, so it cannot install updates. \
                 Install the new version from the download page.",
            )),
        }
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

        for command in [codesign, gatekeeper] {
            if !succeeds(command).await? {
                return Err(super::untrusted());
            }
        }
        Ok(())
    }

    /// Apple silicon starts no program without at least an ad-hoc signature.
    pub async fn verify_intact(bundle: &Path) -> Result<()> {
        let mut codesign = Command::new("/usr/bin/codesign");
        codesign.args(["--verify", "--deep", "--strict"]).arg(bundle);
        if succeeds(codesign).await? {
            Ok(())
        } else {
            Err(rejected("The update is damaged. Nothing was installed."))
        }
    }

    async fn succeeds(mut command: Command) -> Result<bool> {
        let output = command.stdin(Stdio::null()).kill_on_drop(true).output().await?;
        if !output.status.success() {
            tracing::warn!(status = %output.status, "platform signature check failed");
        }
        Ok(output.status.success())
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

    pub async fn verify_intact(_: &Path) -> Result<()> {
        verify(Path::new(""), "").await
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

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn without_a_publisher_only_intact_apps_pass() {
        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().join("Frameport.app");
        let program = app.join("Contents/MacOS/Frameport");
        std::fs::create_dir_all(program.parent().unwrap()).unwrap();
        std::fs::copy("/usr/bin/true", &program).unwrap();
        std::fs::write(
            app.join("Contents/Info.plist"),
            "<plist version=\"1.0\"><dict><key>CFBundleExecutable</key><string>Frameport</string>\
             <key>CFBundleIdentifier</key><string>invalid.frameport.test</string></dict></plist>",
        )
        .unwrap();
        let signed = std::process::Command::new("/usr/bin/codesign")
            .args(["--force", "--sign", "-"])
            .arg(&app)
            .output()
            .unwrap();
        assert!(signed.status.success(), "{signed:?}");

        let verifier = SystemVerifier::without_publisher();
        assert!(!verifier.checks_publisher());
        verifier.verify(&app).await.unwrap();
        let strict = SystemVerifier::new(Some("ABCDE12345".into()));
        assert!(strict.checks_publisher());
        assert_eq!(strict.verify(&app).await.unwrap_err().code, ErrorCode::UpdateRejected);

        std::fs::write(app.join("Contents/Info.plist"), "changed").unwrap();
        assert_eq!(verifier.verify(&app).await.unwrap_err().code, ErrorCode::UpdateRejected);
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
