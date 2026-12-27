use frameport_core::{Error, Result, Stage};
use semver::Version;
use std::path::{Path, PathBuf};
use url::Url;

include!(concat!(env!("OUT_DIR"), "/root.rs"));

/// Everything the updater needs to know about this build and installation.
#[derive(Clone, Debug)]
pub struct Config {
    pub feed: Option<Feed>,
    pub current_version: Version,
    /// `std::env::consts::OS` and `ARCH` values. Must match a target exactly.
    pub os: String,
    pub arch: String,
    /// The Frameport data directory. The updater writes only below `updates/`,
    /// except when it restores a state backup.
    pub data_dir: PathBuf,
    /// The `.app` bundle on macOS, the program folder on Windows. `None` for
    /// builds that were not installed, which can check but never install.
    pub install_path: Option<PathBuf>,
    /// Arguments that make the Windows installer run without a window.
    pub installer_args: Vec<String>,
}

/// Where signed metadata comes from and which root it must chain to.
#[derive(Clone, Debug)]
pub struct Feed {
    /// Pinned `root.json`.
    pub root: Vec<u8>,
    pub metadata_url: Url,
    /// Base URL of the payloads. `{version}` stands for the release version.
    pub targets_url: String,
}

impl Feed {
    /// Uses the `metadata/` and `targets/` folders below `base`.
    pub fn new(root: Vec<u8>, base: &str, targets_url: Option<&str>) -> Result<Self> {
        let base = base.trim_end_matches('/');
        let feed = Self {
            root,
            metadata_url: parse_url(&format!("{base}/metadata/"))?,
            targets_url: targets_url.map_or_else(|| format!("{base}/targets/"), str::to_owned),
        };
        feed.target_url(&Version::new(0, 0, 0), "file")?;
        Ok(feed)
    }

    pub(crate) fn target_url(&self, version: &Version, file: &str) -> Result<Url> {
        let base = self.targets_url.replace("{version}", &version.to_string());
        parse_url(&format!("{}/{file}", base.trim_end_matches('/')))
    }

    pub(crate) fn https_only(&self) -> bool {
        self.metadata_url.scheme() == "https" && self.targets_url.starts_with("https:")
    }
}

/// Plain HTTP is accepted from this machine only, for tests and rehearsals.
fn parse_url(url: &str) -> Result<Url> {
    let bad = || Error::invalid("The update URL must be a valid HTTPS address.").at(Stage::Preflight);
    let url = Url::parse(url).map_err(|_| bad())?;
    let loopback = match url.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        _ => false,
    };
    match url.scheme() {
        "https" => Ok(url),
        "http" if loopback => Ok(url),
        _ => Err(bad()),
    }
}

impl Config {
    /// Configuration compiled into this build. Without `FRAMEPORT_UPDATE_ROOT`
    /// and `FRAMEPORT_UPDATE_URL` at compile time the updater stays off.
    pub fn embedded(data_dir: PathBuf, current_version: Version, executable: &Path) -> Result<Self> {
        let feed = match (EMBEDDED_ROOT, option_env!("FRAMEPORT_UPDATE_URL").filter(|u| !u.is_empty())) {
            (Some(root), Some(url)) => Some(Feed::new(
                root.to_vec(),
                url,
                option_env!("FRAMEPORT_UPDATE_TARGETS_URL").filter(|u| !u.is_empty()),
            )?),
            _ => None,
        };
        Ok(Self {
            feed,
            current_version,
            os: std::env::consts::OS.into(),
            arch: std::env::consts::ARCH.into(),
            data_dir,
            install_path: locate_installation(executable, std::env::consts::OS),
            // Inno Setup's switches for an unattended install.
            installer_args: ["/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART", "/CLOSEAPPLICATIONS"]
                .map(String::from)
                .to_vec(),
        })
    }

    pub(crate) fn updates_dir(&self) -> PathBuf {
        updates_dir(&self.data_dir)
    }
}

pub(crate) fn updates_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("updates")
}

/// Finds the installation that `executable` belongs to. Development builds
/// have none.
pub fn locate_installation(executable: &Path, os: &str) -> Option<PathBuf> {
    match os {
        "macos" => executable.ancestors().skip(1).find_map(|dir| {
            let bundle = dir.extension()? == "app" && executable.starts_with(dir.join("Contents"));
            bundle.then(|| dir.to_path_buf())
        }),
        // Every installer leaves its uninstaller beside the program.
        "windows" => {
            let dir = executable.parent()?;
            dir.join("unins000.exe").is_file().then(|| dir.to_path_buf())
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_need_https_except_on_loopback() {
        let feed = |base: &str, targets| Feed::new(vec![], base, targets);
        assert!(feed("https://updates.example.org/frameport", None).unwrap().https_only());
        assert!(!feed("http://127.0.0.1:8080", None).unwrap().https_only());
        for bad in ["http://updates.example.org", "file:///tmp", "nonsense", "http://localhost.example.org"] {
            assert!(feed(bad, None).is_err(), "{bad}");
        }
        assert!(feed("https://updates.example.org", Some("http://cdn.example.org")).is_err());
    }

    #[test]
    fn targets_url_takes_the_signed_version() {
        let feed =
            Feed::new(vec![], "https://a.example.org", Some("https://b.example.org/v{version}/")).unwrap();
        let url = feed.target_url(&"1.2.3-beta.1".parse().unwrap(), "abc.file.zip").unwrap();
        assert_eq!(url.as_str(), "https://b.example.org/v1.2.3-beta.1/abc.file.zip");
    }

    #[test]
    fn finds_the_bundle_but_not_a_development_build() {
        let at = |p: &str| locate_installation(Path::new(p), "macos");
        assert_eq!(
            at("/Applications/Frameport.app/Contents/MacOS/frameport"),
            Some("/Applications/Frameport.app".into())
        );
        assert_eq!(at("/work/target/debug/frameport"), None);
        assert_eq!(at("/work/odd.app/frameport"), None);
    }
}
