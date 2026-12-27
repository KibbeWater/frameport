//! Finds the `frameport` program that runs the service.

use frameport_core::{Error, ErrorCode, Result, Stage};
use std::path::{Path, PathBuf};

pub const CLI_ENV: &str = "FRAMEPORT_CLI";

/// `FRAMEPORT_CLI` if set, otherwise the copy that ships with this app.
pub fn find() -> Result<PathBuf> {
    let app = std::env::current_exe().map_err(|_| missing())?;
    let explicit = std::env::var_os(CLI_ENV).filter(|p| !p.is_empty()).map(PathBuf::from);
    find_near(&app, explicit)
}

fn find_near(app: &Path, explicit: Option<PathBuf>) -> Result<PathBuf> {
    if let Some(path) = explicit {
        return path.is_file().then_some(path).ok_or_else(|| {
            let text = format!("{CLI_ENV} does not point to a file. Correct it or remove it.");
            Error::new(ErrorCode::ServiceUnavailable, Stage::Request, text)
        });
    }
    let name = if cfg!(windows) { "frameport.exe" } else { "frameport" };
    let folder = app.parent().ok_or_else(missing)?;
    ["", "../Helpers", "../Resources", "../Resources/bin"]
        .map(|place| folder.join(place).join(name))
        .into_iter()
        // On macOS `frameport` also opens `Frameport`, which is this app.
        .find(|path| path.is_file() && !is_same(path, app))
        .ok_or_else(missing)
}

fn is_same(a: &Path, b: &Path) -> bool {
    matches!((std::fs::canonicalize(a), std::fs::canonicalize(b)), (Ok(a), Ok(b)) if a == b)
}

fn missing() -> Error {
    Error::new(
        ErrorCode::ServiceUnavailable,
        Stage::Request,
        "The frameport program is missing next to this app, so the service cannot start. Install Frameport again.",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn looks_beside_the_app_then_in_the_bundle_and_never_past_a_wrong_override() {
        let dir = tempfile::tempdir().unwrap();
        let name = if cfg!(windows) { "frameport.exe" } else { "frameport" };
        let folder = dir.path().join("Contents").join("MacOS");
        let helpers = dir.path().join("Contents").join("Helpers");
        fs::create_dir_all(&folder).unwrap();
        fs::create_dir_all(&helpers).unwrap();
        let app = folder.join("Frameport");
        assert_eq!(find_near(&app, None).unwrap_err().code, ErrorCode::ServiceUnavailable);

        fs::write(&app, "").unwrap();
        assert!(find_near(&app, None).is_err(), "the app is not its own service");
        fs::write(helpers.join(name), "").unwrap();
        assert!(find_near(&app, None).unwrap().ends_with(Path::new("Helpers").join(name)));
        let app = folder.join("frameport-desktop");
        fs::write(folder.join(name), "").unwrap();
        assert_eq!(find_near(&app, None).unwrap(), folder.join(name));

        assert!(find_near(&app, Some(dir.path().join("gone"))).is_err());
        let other = helpers.join(name);
        assert_eq!(find_near(&app, Some(other.clone())).unwrap(), other);
    }
}
