//! Operating system rules in launcher version files.

use serde::Deserialize;
use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Os {
    MacOs,
    Windows,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Platform {
    pub os: Os,
    pub arm64: bool,
}

impl Platform {
    pub fn host() -> Self {
        Self { os: if cfg!(windows) { Os::Windows } else { Os::MacOs }, arm64: cfg!(target_arch = "aarch64") }
    }

    pub fn classpath_separator(self) -> &'static str {
        match self.os {
            Os::MacOs => ":",
            Os::Windows => ";",
        }
    }

    fn os_name(self) -> &'static str {
        match self.os {
            Os::MacOs => "osx",
            Os::Windows => "windows",
        }
    }
}

/// The two launchers read the same rules differently.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dialect {
    /// `osx` means any Mac. Other libraries sort out the architecture.
    Mojang,
    /// `osx` means an Intel Mac and `osx-arm64` Apple silicon.
    Prism,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Rule {
    action: String,
    os: Option<OsRule>,
    features: Option<Value>,
}

#[derive(Clone, Debug, Deserialize)]
struct OsRule {
    name: Option<String>,
    arch: Option<String>,
    version: Option<Value>,
    #[serde(rename = "versionRange")]
    version_range: Option<Value>,
}

impl Rule {
    fn matches(&self, platform: Platform, dialect: Dialect) -> bool {
        // Every optional launcher feature, such as demo mode, is off.
        if self.features.is_some() {
            return false;
        }
        let Some(os) = &self.os else { return true };
        // Only outdated systems are singled out by version.
        if os.version.is_some() || os.version_range.is_some() {
            return false;
        }
        let name = os.name.as_deref().is_none_or(|name| {
            let plain = platform.os_name();
            let exact = name.strip_prefix(plain) == Some(if platform.arm64 { "-arm64" } else { "-x86_64" });
            exact || name == plain && (dialect == Dialect::Mojang || !platform.arm64)
        });
        let arch = os.arch.as_deref().is_none_or(|arch| match arch {
            "arm64" | "aarch64" => platform.arm64,
            "x86_64" | "amd64" => !platform.arm64,
            _ => false,
        });
        name && arch
    }
}

/// The last matching rule decides. No rules at all means yes.
pub fn allowed(rules: Option<&[Rule]>, platform: Platform, dialect: Dialect) -> bool {
    rules.is_none_or(|rules| {
        rules.iter().rfind(|r| r.matches(platform, dialect)).is_some_and(|r| r.action == "allow")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAC_ARM: Platform = Platform { os: Os::MacOs, arm64: true };
    const MAC_INTEL: Platform = Platform { os: Os::MacOs, arm64: false };
    const WINDOWS: Platform = Platform { os: Os::Windows, arm64: false };

    fn check(rules: &str, platform: Platform, dialect: Dialect) -> bool {
        let rules: Vec<Rule> = serde_json::from_str(rules).unwrap();
        allowed(Some(&rules), platform, dialect)
    }

    #[test]
    fn launchers_disagree_about_plain_osx() {
        let osx = r#"[{"action":"allow","os":{"name":"osx"}}]"#;
        assert!(check(osx, MAC_ARM, Dialect::Mojang));
        assert!(!check(osx, MAC_ARM, Dialect::Prism));
        assert!(check(osx, MAC_INTEL, Dialect::Prism));
        assert!(!check(osx, WINDOWS, Dialect::Mojang));
        let arm = r#"[{"action":"allow","os":{"name":"osx-arm64"}}]"#;
        assert!(check(arm, MAC_ARM, Dialect::Prism));
        assert!(!check(arm, MAC_INTEL, Dialect::Prism));
    }

    #[test]
    fn last_match_wins_and_features_are_off() {
        let not_mac = r#"[{"action":"allow"},{"action":"disallow","os":{"name":"osx"}}]"#;
        assert!(check(not_mac, WINDOWS, Dialect::Mojang));
        assert!(!check(not_mac, MAC_ARM, Dialect::Mojang));
        assert!(!check(r#"[{"action":"allow","features":{"is_demo_user":true}}]"#, WINDOWS, Dialect::Mojang));
        assert!(!check(r#"[{"action":"allow","os":{"arch":"x86"}}]"#, WINDOWS, Dialect::Mojang));
        assert!(allowed(None, WINDOWS, Dialect::Mojang));
    }
}
