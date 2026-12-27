//! Limits and safety checks for untrusted archives and folders.

use crate::{objects::too_large, preflight};
use frameport_core::{Error, ErrorCode, Result, paths};
use std::{
    collections::HashSet,
    fs::{self, File},
    io::{self, Read, Seek},
    path::{Path, PathBuf},
};
use zip::{ZipArchive, result::ZipError};

/// Applied before anything is stored.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Limits {
    pub max_entries: usize,
    /// Largest archive, archive entry or folder file.
    pub max_file_bytes: u64,
    /// Expanded size of an archive, or total size of a folder.
    pub max_total_bytes: u64,
    /// Expanded size divided by compressed size.
    pub max_ratio: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self { max_entries: 65_536, max_file_bytes: 2 << 30, max_total_bytes: 4 << 30, max_ratio: 200 }
    }
}

/// Small entries compress well for honest reasons, so the ratio limit starts here.
const RATIO_FLOOR: u64 = 16 << 20;
/// Longest JSON, GLSL or properties file worth reading.
pub(crate) const MAX_TEXT_BYTES: u64 = 8 << 20;

const EXECUTABLE_EXTENSIONS: &[&str] = &[
    "app", "bat", "class", "cmd", "com", "command", "dll", "dylib", "exe", "hta", "jar", "jnilib", "jse",
    "lnk", "msi", "pif", "ps1", "reg", "scr", "sh", "so", "vbe", "vbs", "wsf", "wsh",
];

/// Written by file managers. Never part of a pack.
const JUNK: &[&str] = &[".ds_store", "thumbs.db", "desktop.ini", ".git"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// Java code. Loaded in place, so entry names only have to stay inside.
    Mod,
    /// Shader or resource pack. Must be data only, with portable names.
    Pack,
}

pub(crate) struct Entry {
    pub index: usize,
    pub name: String,
}

pub(crate) struct Inspected<R> {
    pub archive: ZipArchive<R>,
    /// Files only, in archive order.
    pub entries: Vec<Entry>,
}

impl<R: Read + Seek> Inspected<R> {
    /// Bytes of a small entry, or `None` if there is no such entry.
    pub fn read(&mut self, name: &str, limit: u64) -> Result<Option<Vec<u8>>> {
        let Some(index) = self.entries.iter().find(|e| e.name == name).map(|e| e.index) else {
            return Ok(None);
        };
        let mut data = Vec::new();
        self.archive
            .by_index(index)
            .map_err(corrupt)?
            .take(limit + 1)
            .read_to_end(&mut data)
            .map_err(damaged)?;
        if data.len() as u64 > limit {
            return Err(too_large(&format!("'{name}'"), limit));
        }
        Ok(Some(data))
    }
}

pub(crate) fn corrupt(e: ZipError) -> Error {
    let message = match e {
        ZipError::Io(e) if e.kind() != io::ErrorKind::UnexpectedEof => return e.into(),
        ZipError::UnsupportedArchive(_) => "The archive uses a ZIP feature that Minecraft cannot read.",
        _ => "The archive is damaged or is not a ZIP file.",
    };
    preflight(ErrorCode::InvalidInput, message)
}

pub(crate) fn damaged(_: io::Error) -> Error {
    preflight(ErrorCode::InvalidInput, "The archive is damaged. Download or export it again.")
}

fn unsafe_entry(message: impl Into<String>) -> Error {
    preflight(ErrorCode::UnsafePath, message)
}

/// Opens an archive and checks every entry. `size` is the archive's length.
pub(crate) fn inspect<R: Read + Seek>(
    reader: R,
    size: u64,
    kind: Kind,
    limits: &Limits,
) -> Result<Inspected<R>> {
    if size > limits.max_file_bytes {
        return Err(too_large("The archive", limits.max_file_bytes));
    }
    let mut archive = ZipArchive::new(reader).map_err(corrupt)?;
    if archive.has_duplicate_names() {
        return Err(unsafe_entry("The archive contains two entries with the same name."));
    }
    if archive.len() > limits.max_entries {
        return Err(too_many(limits));
    }

    let mut entries = Vec::new();
    let mut names = Names::default();
    let mut total = 0u64;
    for index in 0..archive.len() {
        let entry = archive.by_index_raw(index).map_err(corrupt)?;
        let name = match (std::str::from_utf8(entry.name_raw()), kind) {
            (Ok(name), _) => name.to_owned(),
            (Err(_), Kind::Mod) => String::from_utf8_lossy(entry.name_raw()).into_owned(),
            (Err(_), Kind::Pack) => return Err(unsafe_entry("An archive entry name is not valid UTF-8.")),
        };
        let path = name.strip_suffix('/').unwrap_or(&name);
        check_name(path, kind)?;
        // The type bits are zero in archives made on Windows.
        let file_type = entry.unix_mode().unwrap_or(0) & 0o170_000;
        if entry.is_symlink() || !matches!(file_type, 0 | 0o040_000 | 0o100_000) {
            return Err(unsafe_entry(format!("'{path}' is a link or special file.")));
        }
        if entry.encrypted() {
            return Err(preflight(ErrorCode::InvalidInput, "The archive is password protected."));
        }
        if name.ends_with('/') {
            continue;
        }
        if kind == Kind::Pack {
            names.add(path)?;
        }
        total = total.saturating_add(entry.size());
        if entry.size() > limits.max_file_bytes {
            return Err(too_large(&format!("'{path}'"), limits.max_file_bytes));
        }
        check_ratio(entry.size(), entry.compressed_size(), limits)?;
        entries.push(Entry { index, name });
    }
    if total > limits.max_total_bytes {
        return Err(too_large("The expanded archive", limits.max_total_bytes));
    }
    // Overlapping entries can each look harmless.
    check_ratio(total, size, limits)?;

    // Sizes above are only claims. Reading everything proves them and checks each CRC.
    for Entry { index, name } in &entries {
        let mut entry = archive.by_index(*index).map_err(corrupt)?;
        let claimed = entry.size();
        let mut head = [0; 4];
        let got = read_head(&mut entry, &mut head).map_err(damaged)?;
        if kind == Kind::Pack {
            check_data_only(name, &head[..got])?;
        }
        let rest = io::copy(&mut entry.take(claimed + 1), &mut io::sink()).map_err(damaged)?;
        if got as u64 + rest != claimed {
            return Err(preflight(
                ErrorCode::InvalidInput,
                format!("'{name}' does not have the size it claims."),
            ));
        }
    }
    Ok(Inspected { archive, entries })
}

pub(crate) fn open_zip(path: &Path, kind: Kind, limits: &Limits) -> Result<Inspected<File>> {
    let file = File::open(path)?;
    let size = file.metadata()?.len();
    inspect(file, size, kind, limits)
}

fn too_many(limits: &Limits) -> Error {
    preflight(ErrorCode::LimitExceeded, format!("There are more than {} files.", limits.max_entries))
}

fn check_ratio(expanded: u64, compressed: u64, limits: &Limits) -> Result<()> {
    if expanded > RATIO_FLOOR && expanded / compressed.max(1) > limits.max_ratio {
        return Err(preflight(ErrorCode::LimitExceeded, "The archive expands to a suspicious size."));
    }
    Ok(())
}

fn check_name(path: &str, kind: Kind) -> Result<()> {
    if kind == Kind::Pack {
        return paths::check_relative(path);
    }
    let bad = |c: &str| c.is_empty() || c == "." || c == "..";
    if path.split('/').any(bad) || path.contains(['\\', '\0']) || path.as_bytes().get(1) == Some(&b':') {
        return Err(unsafe_entry("An archive entry points outside the archive."));
    }
    Ok(())
}

/// Finds names that collide on case-insensitive file systems.
#[derive(Default)]
struct Names {
    files: HashSet<String>,
    dirs: HashSet<String>,
}

impl Names {
    fn add(&mut self, path: &str) -> Result<()> {
        let lower = path.to_lowercase();
        let clash = |p: &str| unsafe_entry(format!("'{p}' conflicts with another file name."));
        if self.dirs.contains(&lower) {
            return Err(clash(path));
        }
        for (at, _) in lower.match_indices('/') {
            if self.files.contains(&lower[..at]) {
                return Err(clash(path));
            }
            self.dirs.insert(lower[..at].to_owned());
        }
        if !self.files.insert(lower) {
            return Err(clash(path));
        }
        Ok(())
    }
}

pub(crate) fn read_head(reader: &mut impl Read, head: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < head.len() {
        match reader.read(&mut head[filled..])? {
            0 => break,
            n => filled += n,
        }
    }
    Ok(filled)
}

/// Packs are data. Anything an operating system or Java would run is refused.
pub(crate) fn check_data_only(name: &str, head: &[u8]) -> Result<()> {
    let extension = name.rsplit(['/', '.']).next().unwrap_or("").to_ascii_lowercase();
    let magic = head.starts_with(b"MZ")
        || head.starts_with(b"#!")
        || matches!(
            head,
            b"\x7fELF"
                | b"\xca\xfe\xba\xbe"
                | b"\xfe\xed\xfa\xce"
                | b"\xfe\xed\xfa\xcf"
                | b"\xce\xfa\xed\xfe"
                | b"\xcf\xfa\xed\xfe"
        );
    if magic || (name.contains('.') && EXECUTABLE_EXTENSIONS.contains(&extension.as_str())) {
        return Err(preflight(
            ErrorCode::InvalidInput,
            format!("'{name}' is executable. Packs may only contain data. Remove it and import again."),
        ));
    }
    Ok(())
}

pub(crate) struct FolderFile {
    /// `/`-separated path inside the folder.
    pub path: String,
    pub source: PathBuf,
}

/// Lists a folder's files, sorted by path. Links are refused, not followed.
pub(crate) fn walk(root: &Path, limits: &Limits) -> Result<Vec<FolderFile>> {
    let mut out = Vec::new();
    let mut names = Names::default();
    let mut total = 0u64;
    let mut pending = vec![(root.to_owned(), String::new())];
    while let Some((dir, prefix)) = pending.pop() {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                return Err(unsafe_entry("A file name in the folder is not valid Unicode."));
            };
            if JUNK.contains(&name.to_lowercase().as_str()) {
                continue;
            }
            let path = format!("{prefix}{name}");
            paths::check_relative(&path)?;
            let kind = entry.file_type()?;
            if kind.is_dir() {
                pending.push((entry.path(), format!("{path}/")));
                continue;
            }
            if !kind.is_file() {
                return Err(unsafe_entry(format!("'{path}' is a link or special file.")));
            }
            names.add(&path)?;
            let size = entry.metadata()?.len();
            if size > limits.max_file_bytes {
                return Err(too_large(&format!("'{path}'"), limits.max_file_bytes));
            }
            total = total.saturating_add(size);
            if total > limits.max_total_bytes {
                return Err(too_large("The folder", limits.max_total_bytes));
            }
            if out.len() == limits.max_entries {
                return Err(too_many(limits));
            }
            out.push(FolderFile { path, source: entry.path() });
        }
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(out)
}
