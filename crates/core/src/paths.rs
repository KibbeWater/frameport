//! Path rules shared by every component that touches untrusted names.

use crate::{Error, ErrorCode, Result, Stage};

fn unsafe_path(message: impl Into<String>) -> Error {
    Error::new(ErrorCode::UnsafePath, Stage::Preflight, message)
}

/// Whether text can hide or reorder what stands around it: control characters,
/// line separators and Unicode's direction marks. A person who has to decide
/// about a name must not be shown any of them.
pub fn is_deceptive(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{61c}'
                | '\u{200b}'
                | '\u{200e}'
                | '\u{200f}'
                | '\u{2028}'..='\u{202e}'
                | '\u{2060}'..='\u{2069}'
                | '\u{feff}'
        )
}

/// Accepts one path component that is valid on macOS and Windows.
pub fn check_file_name(name: &str) -> Result<()> {
    const RESERVED: &[&str] = &["con", "prn", "aux", "nul", "conin$", "conout$"];
    if name.is_empty() || name.len() > 255 {
        return Err(unsafe_path("A file name must be 1 to 255 bytes."));
    }
    if name == "." || name == ".." || name.ends_with('.') || name.ends_with(' ') {
        return Err(unsafe_path(format!("File name '{name}' is not allowed.")));
    }
    if name.chars().any(|c| c.is_control() || "/\\:*?\"<>|".contains(c)) {
        return Err(unsafe_path("The file name contains a character that is not allowed."));
    }
    let stem = name.split('.').next().unwrap_or("").trim_end().to_ascii_lowercase();
    let numbered = |p: &str| {
        stem.strip_prefix(p).is_some_and(|n| {
            matches!(n, "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³")
        })
    };
    if RESERVED.contains(&stem.as_str()) || numbered("com") || numbered("lpt") {
        return Err(unsafe_path(format!("File name '{name}' is reserved on Windows.")));
    }
    Ok(())
}

/// Accepts a `/`-separated relative path whose every component is safe.
/// Used for archive entries and for paths received from a peer.
pub fn check_relative(path: &str) -> Result<()> {
    if path.is_empty() || path.len() > 1024 {
        return Err(unsafe_path("A relative path must be 1 to 1024 bytes."));
    }
    path.split('/').try_for_each(check_file_name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_paths() {
        for ok in ["a", "a/b.txt", "shaders/world0/x.fsh", "Complementary r5.10.zip"] {
            check_relative(ok).unwrap();
        }
        for bad in ["", "/a", "a//b", "../a", "a/../b", "a\\b", "C:/x", "a/NUL.txt", "a.", "com1", "x\0"] {
            assert!(check_relative(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn deceptive_characters() {
        assert!(!"Complementary r5.10 + Ünïcode 影.zip".contains(is_deceptive));
        for c in ['\n', '\u{1b}', '\u{202e}', '\u{2028}', '\u{2066}', '\u{200b}', '\u{200f}', '\u{61c}'] {
            assert!(is_deceptive(c), "{c:?}");
        }
    }
}
