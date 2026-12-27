//! Finds a Java runtime without running it. On macOS the system's `java` stub
//! opens a dialog when no Java is installed.

use super::{Os, Platform, dependency, mismatch};
use frameport_core::Result;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Java {
    pub executable: PathBuf,
    pub major: u32,
}

impl Java {
    /// Uses exactly the configured executable, or else the first candidate
    /// with the right version.
    pub fn find(configured: Option<&Path>, candidates: &[PathBuf], major: u32) -> Result<Self> {
        if let Some(path) = configured {
            if !path.is_file() {
                return Err(dependency("The configured Java executable does not exist."));
            }
            let java = Self::inspect(path).ok_or_else(|| {
                dependency(
                    "The version of the configured Java cannot be determined. \
                     Choose the java executable inside a Java installation's bin folder.",
                )
            })?;
            if java.major != major {
                return Err(mismatch("The configured Java has the wrong version.")
                    .versions(major.to_string(), java.major.to_string()));
            }
            return Ok(java);
        }
        let mut found: Vec<u32> = Vec::new();
        for java in candidates.iter().filter_map(|p| Self::inspect(p)) {
            if java.major == major {
                return Ok(java);
            }
            found.push(java.major);
        }
        found.sort_unstable();
        found.dedup();
        let available = found.iter().map(u32::to_string).collect::<Vec<_>>().join(", ");
        Err(dependency(format!(
            "Java {major} was not found. Start the source instance once in its launcher, \
             or set the Java executable in settings."
        ))
        .versions(major.to_string(), if available.is_empty() { "none".into() } else { available }))
    }

    /// Reads the `release` file next to `bin`.
    fn inspect(executable: &Path) -> Option<Self> {
        let real = executable.canonicalize().ok().filter(|p| p.is_file())?;
        let release = std::fs::read_to_string(real.parent()?.parent()?.join("release")).ok()?;
        let version = release.lines().find_map(|l| l.strip_prefix("JAVA_VERSION="))?.trim().trim_matches('"');
        let mut parts = version.split(['.', '-', '+', '_']).map_while(|p| p.parse().ok());
        let major = match parts.next()? {
            1 => parts.next()?,
            n => n,
        };
        Some(Self { executable: executable.to_owned(), major })
    }
}

/// Possible executables inside one runtime directory.
pub fn in_runtime(dir: &Path, platform: Platform) -> Vec<PathBuf> {
    match platform.os {
        Os::MacOs => vec![dir.join("jre.bundle/Contents/Home/bin/java"), dir.join("bin/java")],
        Os::Windows => vec![dir.join("bin").join("java.exe")],
    }
}

/// `JAVA_HOME`, tried after the launcher's own runtimes.
pub fn from_environment(platform: Platform) -> Vec<PathBuf> {
    std::env::var_os("JAVA_HOME").map_or_else(Vec::new, |home| in_runtime(Path::new(&home), platform))
}

#[cfg(test)]
mod tests {
    use super::*;
    use frameport_core::ErrorCode;

    fn fake(root: &Path, name: &str, version: &str) -> PathBuf {
        let home = root.join(name);
        std::fs::create_dir_all(home.join("bin")).unwrap();
        std::fs::write(home.join("bin/java"), "").unwrap();
        std::fs::write(home.join("release"), format!("IMPLEMENTOR=\"x\"\nJAVA_VERSION=\"{version}\"\n"))
            .unwrap();
        home.join("bin/java")
    }

    #[test]
    fn picks_the_matching_version() {
        let dir = tempfile::tempdir().unwrap();
        let candidates = [
            dir.path().join("absent"),
            fake(dir.path(), "eight", "1.8.0_402"),
            fake(dir.path(), "twentyfive", "25.0.1"),
        ];
        assert_eq!(Java::find(None, &candidates, 25).unwrap().executable, candidates[2]);
        let e = Java::find(None, &candidates, 21).unwrap_err();
        assert_eq!(e.code, ErrorCode::DependencyMissing);
        assert_eq!((e.required.as_deref(), e.available.as_deref()), (Some("21"), Some("8, 25")));
    }

    #[test]
    fn a_configured_java_is_never_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let old = fake(dir.path(), "old", "21.0.3");
        let good = fake(dir.path(), "good", "25-ea");
        let e = Java::find(Some(&old), std::slice::from_ref(&good), 25).unwrap_err();
        assert_eq!(e.code, ErrorCode::ProfileMismatch);
        assert_eq!(e.available.as_deref(), Some("21"));
        assert_eq!(Java::find(Some(&good), &[], 25).unwrap().major, 25);
    }
}
