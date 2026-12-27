//! Euphoria Patches, a mod that changes Complementary shader packs.
//!
//! The mod writes the patched pack into `shaderpacks/` when the game starts.
//! Its presets and options are not in the original pack, so this module makes
//! the same patch in memory and reads them from the result. Nothing patched is
//! stored or sent.
//!
//! The patch file in the mod's JAR is a short text header and a `BSDIFF40`
//! patch between two tar archives. The header states the size and SHA-256 of
//! both, so a result is either exactly the mod's or refused.

use crate::{
    archive::{self, corrupt, damaged},
    diff::installed_mod,
    objects::{InstalledContent, Locate, is_worker_provided, pack_name},
    preflight,
    shader::{self, ShaderPackInfo},
};
use bzip2::read::BzDecoder;
use frameport_core::{
    Error, ErrorCode, Result,
    profile::{ModEntry, PackContent, ProfileSpec},
};
use sha2::{Digest as _, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::Read,
    path::{Path, PathBuf},
};

pub const MOD_ID: &str = "euphoria_patcher";
pub(crate) const SETTINGS_FILE: &str = "config/euphoria_patcher/settings.toml";
/// Messages would end up in the video, and a render needs no update check.
pub(crate) const QUIET_SETTINGS: &str = "[display]\ndoPopUpLogging = false\n\
    doDisplayShaderInGameMessage = false\n\n[updates]\ndoUpdateChecking = \"none\"\n";

const MAGIC: &[u8] = b"SPTCHEAGLE\0\x01";
const COMMON: &str = "shaders/lib/common.glsl";
/// Only in packs that are already patched.
const PATCHED_FILE: &str = "shaders/lib/misc/myFile.glsl";
const STYLE: &str = "SHADER_STYLE ";
/// Far above the real sizes, which are 2 and 11 MiB.
const MAX_ARCHIVE_BYTES: u64 = 256 << 20;
const BLOCK: usize = 512;

/// What the mod calls things, known without making the patch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Names {
    /// The mod and its version, for messages.
    pub label: String,
    /// The original pack, named the way the mod expects it. It renames others.
    pub original: String,
    /// The folder the mod creates.
    pub patched: String,
    /// Settings the mod uses to tell for which version a file was made.
    pub marks: [(String, String); 2],
}

pub(crate) enum Effect {
    /// The mod is off, or the pack is already patched.
    None,
    /// The mod does nothing for this pack.
    Unrelated,
    Patches(Box<Patch>),
}

pub(crate) struct Patch {
    pub names: Names,
    style: char,
    patch: PatchFile,
}

/// The enabled mod, if the profile also has a shader pack.
pub fn patcher(spec: &ProfileSpec) -> Option<&ModEntry> {
    spec.shader.as_ref().filter(|s| s.enabled)?;
    spec.mods.iter().find(|m| m.enabled && m.id == MOD_ID)
}

/// Where the mod's JAR is on this machine.
pub(crate) fn locate_jar(m: &ModEntry, installed: &[InstalledContent], locate: Locate) -> Result<PathBuf> {
    match is_worker_provided(m) {
        true => Ok(installed_mod(m, installed)?.path.clone()),
        false => locate(&m.asset.digest),
    }
}

/// Finds out what the mod in `jar` does to a pack. Cheap: it does not make the
/// patch, so a pack of another version is only noticed by [`Patch::read`].
pub(crate) fn effect(jar: Option<&Path>, content: &PackContent, locate: Locate) -> Result<Effect> {
    let Some(jar) = jar else { return Ok(Effect::None) };
    if pack_file(content, PATCHED_FILE, locate)?.is_some() {
        return Ok(Effect::None);
    }
    let Some(common) = pack_file(content, COMMON, locate)? else { return Ok(Effect::Unrelated) };
    let Some(style) = style_of(&common) else { return Ok(Effect::Unrelated) };
    let patch = PatchFile::open(jar)?;
    // The mod trusts the file name more than the pack.
    let (style, style_name) = match pack_name(content) {
        n if n.contains("Unbound") => ('4', "Unbound"),
        n if n.contains("Reimagined") => ('1', "Reimagined"),
        _ if style == '4' => ('4', "Unbound"),
        _ => ('1', "Reimagined"),
    };
    let base = format!("{}{style_name}{}", patch.base_name, patch.base_version);
    let version = patch.patch_version.trim_start_matches('_');
    let names = Names {
        label: format!("Euphoria Patches {version}"),
        patched: format!("{base} + {}{}", patch.patch_name, patch.patch_version),
        original: match content {
            PackContent::Zip { .. } => format!("{base}.zip"),
            PackContent::Folder { .. } => base,
        },
        marks: [
            ("AAA_THIS_IS_A_EUPHORIA_PATCHES_SETTINGS_FILE".into(), "true".into()),
            (format!("AAB_FOR_EUPHORIA_PATCHES_VERSION_{}", version.replace('.', "_")), "true".into()),
        ],
    };
    Ok(Effect::Patches(Box::new(Patch { names, style, patch })))
}

impl Patch {
    /// Options and presets of the patched pack. Fails if the mod could not
    /// patch this one.
    pub fn read(&self, content: &PackContent, locate: Locate) -> Result<ShaderPackInfo> {
        let mut pack = Files::load(content, locate)?;
        pack.set_style('1');
        let original = pack.to_tar()?;
        if !self.patch.base.matches(&original) {
            return Err(preflight(
                ErrorCode::ProfileMismatch,
                format!(
                    "{} cannot change '{}'. It needs the original {} {}. Choose that pack or another \
                     version of the mod.",
                    self.names.label,
                    pack_name(content),
                    self.patch.base_name,
                    self.patch.base_version.trim_start_matches('_'),
                ),
            )
            .versions(self.names.original.clone(), pack_name(content)));
        }
        let patched = self.patch.apply(&original)?;
        let mut pack = Files::from_tar(&patched)?;
        pack.set_style(self.style);
        let mut info = shader::read_files(&pack.files)?;
        // A second list of presets. Only the mod knows it, not Iris.
        info.warnings.retain(|w| !w.contains("<profile2>"));
        Ok(info)
    }
}

/// A shader pack as the game will see it.
pub(crate) struct View {
    pub names: Option<Names>,
    pub info: ShaderPackInfo,
}

pub(crate) fn view(content: &PackContent, jar: Option<&Path>, locate: Locate) -> Result<View> {
    Ok(match effect(jar, content, locate)? {
        Effect::Patches(patch) => View { info: patch.read(content, locate)?, names: Some(patch.names) },
        other => {
            let mut info = shader::read_pack(content, locate)?;
            if let Effect::Unrelated = other {
                info.warnings.push(format!(
                    "Euphoria Patches does not change '{}', only Complementary shader packs.",
                    pack_name(content)
                ));
            }
            View { info, names: None }
        }
    })
}

/// Whether an entry of a settings file only says who wrote it.
pub(crate) fn is_mark(name: &str) -> bool {
    name.starts_with("AAA_THIS_IS_A_EUPHORIA") || name.starts_with("AAB_FOR_EUPHORIA")
}

fn unreadable() -> Error {
    preflight(
        ErrorCode::UnsupportedVersion,
        "Frameport cannot read the patch in this version of Euphoria Patches. Use another version of the mod.",
    )
}

/// `1` for Reimagined, `4` for Unbound.
fn style_of(common: &[u8]) -> Option<char> {
    let at = find_style(common)?;
    Some(char::from(common[at]))
}

fn find_style(common: &[u8]) -> Option<usize> {
    let windows = common.windows(STYLE.len() + 1);
    let found = windows
        .into_iter()
        .position(|w| w.starts_with(STYLE.as_bytes()) && matches!(w[STYLE.len()], b'1' | b'4'))?;
    Some(found + STYLE.len())
}

fn pack_file(content: &PackContent, name: &str, locate: Locate) -> Result<Option<Vec<u8>>> {
    let mut data = Vec::new();
    match content {
        PackContent::Folder { files, .. } => {
            let Some(file) = files.iter().find(|f| f.path == name) else { return Ok(None) };
            File::open(locate(&file.digest)?)?.take(archive::MAX_TEXT_BYTES).read_to_end(&mut data)?;
        }
        PackContent::Zip { asset } => {
            let mut zip = zip::ZipArchive::new(File::open(locate(&asset.digest)?)?).map_err(corrupt)?;
            let Some(index) = zip.index_for_name(name) else { return Ok(None) };
            let entry = zip.by_index(index).map_err(corrupt)?;
            entry.take(archive::MAX_TEXT_BYTES).read_to_end(&mut data).map_err(damaged)?;
        }
    }
    Ok(Some(data))
}

/// A pack in memory.
#[derive(Default)]
struct Files {
    files: BTreeMap<String, Vec<u8>>,
    /// Without a slash at the end. The pack itself is the empty name.
    folders: BTreeSet<String>,
}

impl Files {
    fn load(content: &PackContent, locate: Locate) -> Result<Self> {
        let mut out = Self::default();
        let mut left = MAX_ARCHIVE_BYTES;
        let mut read = |reader: &mut dyn Read| -> Result<Vec<u8>> {
            let mut data = Vec::new();
            reader.take(left + 1).read_to_end(&mut data).map_err(damaged)?;
            left = left.checked_sub(data.len() as u64).ok_or_else(too_large)?;
            Ok(data)
        };
        match content {
            PackContent::Folder { files, .. } => {
                for file in files {
                    let data = read(&mut File::open(locate(&file.digest)?)?)?;
                    out.add(&file.path, Some(data));
                }
            }
            PackContent::Zip { asset } => {
                let mut zip = zip::ZipArchive::new(File::open(locate(&asset.digest)?)?).map_err(corrupt)?;
                for i in 0..zip.len() {
                    let mut entry = zip.by_index(i).map_err(corrupt)?;
                    let name = String::from_utf8_lossy(entry.name_raw()).replace('\\', "/");
                    let data = if entry.is_file() { Some(read(&mut entry)?) } else { None };
                    out.add(&name, data);
                }
            }
        }
        Ok(out)
    }

    /// Without data, `path` is a folder.
    fn add(&mut self, path: &str, data: Option<Vec<u8>>) {
        let path = path.trim_matches('/');
        // The mod leaves these out.
        if [".git", ".svn", ".hg"].contains(&path.split('/').next().unwrap_or_default()) {
            return;
        }
        self.folders.insert(String::new());
        self.folders.extend(path.match_indices('/').map(|(at, _)| path[..at].to_owned()));
        match data {
            Some(data) => drop(self.files.insert(path.to_owned(), data)),
            None => drop(self.folders.insert(path.to_owned())),
        }
    }

    /// The patch is made for one style. The mod switches back afterwards.
    fn set_style(&mut self, style: char) {
        if let Some(common) = self.files.get_mut(COMMON)
            && let Some(at) = find_style(common)
        {
            common[at] = style as u8;
        }
    }

    /// The archive the patch was made from: sorted, with every other property
    /// of a file set to the same value.
    fn to_tar(&self) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        let folders = self.folders.iter().map(|name| (name, None));
        let mut entries: Vec<_> = folders.chain(self.files.iter().map(|(n, d)| (n, Some(d)))).collect();
        entries.sort();
        for (name, data) in entries {
            let name = if data.is_some() { name.clone() } else { format!("{name}/") };
            out.extend(tar_header(&name, data.map(Vec::len)).ok_or_else(|| {
                preflight(ErrorCode::InvalidInput, "The shader pack has a file name that is too long.")
            })?);
            out.extend(data.into_iter().flatten());
            out.resize(out.len().next_multiple_of(BLOCK), 0);
        }
        out.resize(out.len() + 2 * BLOCK, 0);
        Ok(out)
    }

    fn from_tar(mut tar: &[u8]) -> Result<Self> {
        let mut out = Self::default();
        loop {
            let (header, rest) = tar.split_at_checked(BLOCK).ok_or_else(unreadable)?;
            if header.iter().all(|b| *b == 0) {
                break;
            }
            let field = |from: usize, to: usize| {
                let bytes = header[from..to].split(|b| *b == 0).next().unwrap_or_default();
                std::str::from_utf8(bytes).map_err(|_| unreadable())
            };
            let size = field(124, 136)?.trim();
            let size = usize::from_str_radix(size, 8).map_err(|_| unreadable())?;
            let name = match field(345, 500)? {
                "" => field(0, 100)?.to_owned(),
                prefix => format!("{prefix}/{}", field(0, 100)?),
            };
            let data = rest.get(..size).ok_or_else(unreadable)?;
            match header[156] {
                b'0' | 0 => out.add(&name, Some(data.to_vec())),
                b'5' => out.add(&name, None),
                _ => return Err(unreadable()),
            }
            tar = rest.get(size.next_multiple_of(BLOCK)..).ok_or_else(unreadable)?;
        }
        Ok(out)
    }
}

/// `size` is `None` for a folder. `None` if the name does not fit.
fn tar_header(name: &str, size: Option<usize>) -> Option<[u8; BLOCK]> {
    let mut out = [0; BLOCK];
    out.get_mut(..100)?.get_mut(..name.len())?.copy_from_slice(name.as_bytes());
    let mut put = |at: usize, text: &str| out[at..at + text.len()].copy_from_slice(text.as_bytes());
    put(100, "0100644 ");
    for at in [108, 116, 329, 337] {
        put(at, "0000000 ");
    }
    put(124, &format!("{:011o} ", size.unwrap_or(0)));
    put(136, "00000000000 ");
    put(148, "        ");
    put(156, if size.is_some() { "0" } else { "5" });
    put(257, "ustar\x0000");
    let sum: u32 = out.iter().map(|b| u32::from(*b)).sum();
    out[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
    Some(out)
}

fn too_large() -> Error {
    preflight(ErrorCode::LimitExceeded, "The shader pack is too large to be patched.")
}

struct Expected {
    size: u64,
    sha256: String,
}

impl Expected {
    fn matches(&self, data: &[u8]) -> bool {
        let hex = |bytes: &[u8]| bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
        data.len() as u64 == self.size && hex(&Sha256::digest(data)) == self.sha256
    }
}

struct PatchFile {
    patch_name: String,
    /// Starts with an underscore, like `base_version`.
    patch_version: String,
    base_name: String,
    base_version: String,
    base: Expected,
    patched: Expected,
    bsdiff: Vec<u8>,
}

impl PatchFile {
    fn open(jar: &Path) -> Result<Self> {
        let mut zip = zip::ZipArchive::new(File::open(jar)?).map_err(corrupt)?;
        let is_patch = |n: &str| !n.contains('/') && n.ends_with(".patch");
        let names = zip.file_names().filter_map(|n| n.ok()).map(|n| n.into_owned());
        let name = names.into_iter().find(|n| is_patch(n)).ok_or_else(unreadable)?;
        let mut data = Vec::new();
        let entry = zip.by_name(&name).map_err(corrupt)?;
        entry.take(MAX_ARCHIVE_BYTES).read_to_end(&mut data).map_err(damaged)?;
        Self::parse(&data).ok_or_else(unreadable)
    }

    fn parse(data: &[u8]) -> Option<Self> {
        let (length, rest) = data.strip_prefix(MAGIC)?.split_first_chunk::<4>()?;
        let (text, rest) = rest.split_at_checked(u32::from_be_bytes(*length) as usize)?;
        // A checksum of the header. The hashes in it are checked instead.
        let (_, rest) = rest.split_first_chunk::<4>()?;
        let (length, rest) = rest.split_first_chunk::<8>()?;
        // A checksum of the whole file follows.
        let (bsdiff, _) = rest.split_at_checked(usize::try_from(u64::from_be_bytes(*length)).ok()?)?;
        let fields: BTreeMap<&str, &str> =
            std::str::from_utf8(text).ok()?.lines().filter_map(|l| l.split_once('=')).collect();
        if fields.get("tarFormat") != Some(&"1") {
            return None;
        }
        // They become part of a path.
        let name = |key: &str| {
            let text = *fields.get(key)?;
            let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.');
            ((1..=40).contains(&text.len()) && text.chars().all(plain)).then(|| text.to_owned())
        };
        let expected = |size: &str, sha256: &str| {
            let size = fields.get(size)?.parse().ok().filter(|s| *s <= MAX_ARCHIVE_BYTES)?;
            Some(Expected { size, sha256: fields.get(sha256)?.to_ascii_lowercase() })
        };
        Some(Self {
            patch_name: name("patchName")?,
            patch_version: name("patchVersion")?,
            base_name: name("baseName")?,
            base_version: name("baseVersion")?,
            base: expected("baseTarSize", "baseTarSha256")?,
            patched: expected("patchedTarSize", "patchedTarSha256")?,
            bsdiff: bsdiff.to_owned(),
        })
    }

    fn apply(&self, original: &[u8]) -> Result<Vec<u8>> {
        let patched = apply_bsdiff(original, &self.bsdiff, self.patched.size).ok_or_else(unreadable)?;
        if self.patched.matches(&patched) { Ok(patched) } else { Err(unreadable()) }
    }
}

/// `None` if the patch is damaged or does not produce exactly `size` bytes.
fn apply_bsdiff(old: &[u8], patch: &[u8], size: u64) -> Option<Vec<u8>> {
    /// Eight bytes, with the sign in the highest bit.
    fn number(bytes: [u8; 8]) -> i64 {
        let value = u64::from_le_bytes(bytes);
        let magnitude = (value & !(1 << 63)) as i64;
        if value >> 63 == 1 { -magnitude } else { magnitude }
    }
    fn next(reader: &mut impl Read) -> Option<i64> {
        let mut bytes = [0; 8];
        reader.read_exact(&mut bytes).ok()?;
        Some(number(bytes))
    }
    let mut head = patch.strip_prefix(b"BSDIFF40")?;
    let mut length = || usize::try_from(next(&mut head)?).ok();
    let (control, difference, total) = (length()?, length()?, length()?);
    if total as u64 != size {
        return None;
    }
    let (control, rest) = patch.get(32..)?.split_at_checked(control)?;
    let (difference, extra) = rest.split_at_checked(difference)?;
    let [mut control, mut difference, mut extra] = [control, difference, extra].map(BzDecoder::new);

    let mut new: Vec<u8> = Vec::with_capacity(total);
    let (mut at, mut steps) = (0i64, 0);
    while new.len() < total {
        let (add, copy, skip) = (next(&mut control)?, next(&mut control)?, next(&mut control)?);
        let start = new.len();
        let middle = start.checked_add(usize::try_from(add).ok()?)?;
        let end = middle.checked_add(usize::try_from(copy).ok()?).filter(|end| *end <= total)?;
        // Steps may be empty, but not without end.
        steps += 1;
        if steps > total {
            return None;
        }
        new.resize(end, 0);
        difference.read_exact(&mut new[start..middle]).ok()?;
        for (byte, position) in new[start..middle].iter_mut().zip(at..) {
            let known = usize::try_from(position).ok().and_then(|p| old.get(p));
            *byte = byte.wrapping_add(known.copied().unwrap_or(0));
        }
        extra.read_exact(&mut new[middle..end]).ok()?;
        at = at.checked_add(add)?.checked_add(skip)?;
    }
    Some(new)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn damaged_patches_are_refused() {
        for bad in [&b""[..], b"BSDIFF40", &[b"BSDIFF40".as_slice(), &[0xff; 24]].concat()] {
            assert_eq!(apply_bsdiff(b"old", bad, 3), None);
        }
        assert!(PatchFile::parse(MAGIC).is_none());
        assert!(PatchFile::parse(&[MAGIC, &[0xff; 40]].concat()).is_none());
    }

    #[test]
    fn archives_survive_a_round_trip() {
        let mut pack = Files::default();
        pack.add("shaders/lib/common.glsl", Some(b"#define SHADER_STYLE 4 //[1 4]\n".to_vec()));
        pack.add("shaders/empty/", None);
        pack.add(".git/config", Some(b"x".to_vec()));
        pack.set_style('1');
        let tar = pack.to_tar().unwrap();
        let read = Files::from_tar(&tar).unwrap();
        assert_eq!(read.folders, ["", "shaders", "shaders/empty", "shaders/lib"].map(str::to_owned).into());
        assert_eq!(style_of(&read.files[COMMON]), Some('1'));
        assert_eq!(read.files.len(), 1);
        assert_eq!(read.to_tar().unwrap(), tar);
        assert!(Files::from_tar(&tar[..700]).is_err());
    }

    /// Compares with real files, which cannot be part of this repository:
    /// `EUPHORIA_JAR`, `EUPHORIA_BASE` and `EUPHORIA_SETTINGS`.
    #[test]
    #[ignore = "needs real files"]
    fn a_real_pack() {
        use frameport_core::{
            Digest,
            profile::{AssetRef, ContentSource},
        };
        let path = |name: &str| PathBuf::from(std::env::var_os(name).expect(name));
        let base = path("EUPHORIA_BASE");
        let filename = base.file_name().unwrap().to_str().unwrap().to_owned();
        let source = ContentSource::Local { label: filename.clone() };
        let asset = AssetRef { digest: Digest::of(b""), size: 0, filename, source };
        let content = PackContent::Zip { asset };
        let locate: Locate = &|_| Ok(base.clone());
        let started = std::time::Instant::now();
        let jar = path("EUPHORIA_JAR");
        let Effect::Patches(patch) = effect(Some(&jar), &content, locate).unwrap() else {
            panic!("the mod has no effect");
        };
        println!("{:?} after {:?}", patch.names, started.elapsed());
        let info = patch.read(&content, locate).unwrap();
        println!("read after {:?}", started.elapsed());
        let presets: Vec<_> = info.presets.iter().map(|p| p.name.as_str()).collect();
        println!("{} options, {} controls, {presets:?}", info.options.len(), info.controls().len());
        println!("{} warnings: {:#?}", info.warnings.len(), &info.warnings[..info.warnings.len().min(5)]);
        let (values, unknown) =
            info.read_settings(&std::fs::read_to_string(path("EUPHORIA_SETTINGS")).unwrap());
        println!("{} settings, unknown: {unknown:?}", values.len());
    }
}
