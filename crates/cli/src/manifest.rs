//! Reads manifests and checks what can be checked without the service.

use frameport_core::{
    Error, ErrorCode, RENDERER_FLASHBACK, Result, Stage,
    manifest::{BatchManifest, ShotManifest, ValidationReport},
};
use serde_json::{Value, json};
use std::{
    fs::File,
    io::{ErrorKind, Read},
    path::{Path, PathBuf},
};

/// A larger document would not fit in one local API request.
const MAX_BYTES: u64 = 8 * 1024 * 1024;

pub enum Manifest {
    Shot(Box<ShotManifest>),
    Batch(BatchManifest),
}

impl Manifest {
    /// A document with `shots` is a batch.
    pub fn parse(json: &str) -> Result<Self> {
        let is_batch = serde_json::from_str::<Value>(json).is_ok_and(|v| v.get("shots").is_some());
        if is_batch {
            BatchManifest::parse(json).map(Self::Batch)
        } else {
            ShotManifest::parse(json).map(|shot| Self::Shot(Box::new(shot)))
        }
    }

    pub fn shots(&self) -> &[ShotManifest] {
        match self {
            Self::Shot(shot) => std::slice::from_ref(&**shot),
            Self::Batch(batch) => &batch.shots,
        }
    }
}

/// Reads a UTF-8 document. `what` names it in messages.
pub fn read_text(path: &Path, what: &str) -> Result<String> {
    let failed = |e: std::io::Error| match e.kind() {
        ErrorKind::NotFound => {
            Error::new(ErrorCode::InputMissing, Stage::Preflight, format!("The {what} file was not found."))
        }
        kind => Error::new(
            ErrorCode::InputMissing,
            Stage::Preflight,
            format!("The {what} file could not be read: {kind}."),
        ),
    };
    let mut bytes = Vec::new();
    File::open(path).map_err(failed)?.take(MAX_BYTES + 1).read_to_end(&mut bytes).map_err(failed)?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(Error::new(
            ErrorCode::LimitExceeded,
            Stage::Preflight,
            format!("The {what} file is larger than {} MiB.", MAX_BYTES / 1024 / 1024),
        ));
    }
    let text = String::from_utf8(bytes)
        .map_err(|_| Error::invalid(format!("The {what} file must be UTF-8 text.")))?;
    // Some Windows editors add a byte order mark.
    Ok(text.strip_prefix('\u{feff}').map(str::to_owned).unwrap_or(text))
}

/// The local API takes absolute paths as text.
pub fn absolute(path: &Path) -> Result<String> {
    std::path::absolute(path)
        .map_err(|e| Error::invalid(format!("A path could not be resolved: {}.", e.kind())))?
        .into_os_string()
        .into_string()
        .map_err(|_| Error::invalid("Paths must be valid Unicode."))
}

/// The directory that relative inputs resolve against.
pub fn base_dir(file: &Path) -> Result<String> {
    let file = PathBuf::from(absolute(file)?);
    absolute(file.parent().unwrap_or(&file))
}

/// Format and referenced files. Needs neither the service nor a worker.
pub fn check_offline(manifest: &Manifest, base: &Path, output: Option<&Path>) -> ValidationReport {
    let reports = manifest.shots().iter().map(|shot| check_shot(shot, base, output)).collect();
    merge(manifest, reports)
}

pub fn rejected(error: Error) -> ValidationReport {
    ValidationReport { errors: vec![error], ..ValidationReport::default() }
}

fn check_shot(shot: &ShotManifest, base: &Path, output: Option<&Path>) -> ValidationReport {
    let mut report = shot.check();
    let flashback = shot.renderer == RENDERER_FLASHBACK;
    let mut check = |name: &str, path: &str, format: Format| {
        if let Err(error) = check_input(name, &base.join(path), format) {
            report.errors.push(error);
        }
    };
    check("replay", &shot.inputs.replay, if flashback { Format::Zip } else { Format::File });
    check("editor_state", &shot.inputs.editor_state, if flashback { Format::Json } else { Format::File });
    for (extension, content) in &shot.extensions {
        for (asset, path) in &content.assets {
            check(&format!("{extension}/{asset}"), path, Format::Any);
        }
    }
    report.unverified = [
        "The profile exists and works on the worker.",
        "The worker's permissions, dependencies and free space.",
        "The replay covers the requested ticks.",
        "How much has to be transferred.",
    ]
    .map(str::to_owned)
    .into();
    match output {
        Some(dir) if dir.join(&shot.output.filename).exists() => report.warnings.push(format!(
            "'{}' already exists in the output directory. It is only accepted if Frameport delivered it for \
             this shot.",
            shot.output.filename
        )),
        Some(_) => {}
        None => report.unverified.push("Output collisions, because --output was not given.".into()),
    }
    report.valid = report.errors.is_empty();
    report
}

enum Format {
    Zip,
    Json,
    File,
    /// An extension decides what its assets are, including folders.
    Any,
}

fn check_input(name: &str, path: &Path, format: Format) -> Result<()> {
    let missing = |message: String| Error::new(ErrorCode::InputMissing, Stage::Preflight, message);
    let invalid = |message: String| Error::new(ErrorCode::InvalidInput, Stage::Preflight, message);
    let unreadable = |e: std::io::Error| match e.kind() {
        ErrorKind::NotFound => {
            missing(format!("Input '{name}' was not found. Check its path in the manifest."))
        }
        kind => missing(format!("Input '{name}' could not be read: {kind}.")),
    };
    let metadata = std::fs::metadata(path).map_err(unreadable)?;
    if matches!(format, Format::Any) {
        return Ok(());
    }
    if !metadata.is_file() {
        return Err(invalid(format!("Input '{name}' must be a file.")));
    }
    let mut file = File::open(path).map_err(unreadable)?;
    match format {
        Format::Zip => {
            let mut magic = [0; 4];
            let read = file.read_exact(&mut magic);
            if read.is_err() || &magic != b"PK\x03\x04" {
                return Err(invalid(format!("Input '{name}' is not a ZIP file.")));
            }
        }
        Format::Json => {
            serde_json::from_reader::<_, serde::de::IgnoredAny>(std::io::BufReader::new(file))
                .map_err(|e| invalid(format!("Input '{name}' is not valid JSON at line {}.", e.line())))?;
        }
        Format::File | Format::Any => {}
    }
    Ok(())
}

/// One report for the whole manifest. In a batch, each problem names its shot.
pub fn merge(manifest: &Manifest, reports: Vec<ValidationReport>) -> ValidationReport {
    let Manifest::Batch(batch) = manifest else {
        return reports.into_iter().next().unwrap_or_default();
    };
    let mut merged = ValidationReport { valid: true, expected_frames: Some(0), ..Default::default() };
    let mut sized = false;
    for (shot, report) in batch.shots.iter().zip(reports) {
        let id = &shot.external_id;
        merged.valid &= report.valid;
        merged.errors.extend(report.errors.into_iter().map(|mut e| {
            e.message = format!("Shot '{id}': {}", e.message);
            let mut details = json!({ "external_id": id });
            if let Some(own) = e.details.take() {
                details["details"] = own;
            }
            e.with_details(details)
        }));
        merged.warnings.extend(report.warnings.into_iter().map(|w| format!("Shot '{id}': {w}")));
        for item in report.unverified {
            if !merged.unverified.contains(&item) {
                merged.unverified.push(item);
            }
        }
        merged.expected_frames = merged.expected_frames.zip(report.expected_frames).map(|(a, b)| a + b);
        sized |= report.transfer_bytes.is_some();
    }
    if sized {
        merged.unverified.push("The combined transfer size, because shots can share inputs.".into());
    }
    merged
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shot(id: &str) -> Value {
        json!({
            "schema_version": 1, "external_id": id, "renderer": "minecraft.flashback", "profile": "cinematic",
            "inputs": {"replay": "replay.zip", "editor_state": "camera.json"},
            "settings": {"width": 540, "height": 960, "fps": 15, "start_tick": 0, "end_tick": 20},
            "output": {"filename": format!("{id}.mp4"), "format": "mp4"}
        })
    }

    fn check(document: &Value, dir: &Path) -> ValidationReport {
        check_offline(&Manifest::parse(&document.to_string()).unwrap(), dir, Some(dir))
    }

    #[test]
    fn referenced_files_are_checked() {
        let dir = tempfile::tempdir().unwrap();
        let report = check(&shot("a"), dir.path());
        assert_eq!(report.errors.iter().map(|e| e.code).collect::<Vec<_>>(), [ErrorCode::InputMissing; 2]);

        std::fs::write(dir.path().join("replay.zip"), "not a zip").unwrap();
        std::fs::write(dir.path().join("camera.json"), "{").unwrap();
        let report = check(&shot("a"), dir.path());
        assert_eq!(report.errors.iter().map(|e| e.code).collect::<Vec<_>>(), [ErrorCode::InvalidInput; 2]);
        assert!(!serde_json::to_string(&report).unwrap().contains(dir.path().to_str().unwrap()));

        std::fs::write(dir.path().join("replay.zip"), b"PK\x03\x04rest").unwrap();
        std::fs::write(dir.path().join("camera.json"), "{}").unwrap();
        std::fs::write(dir.path().join("a.mp4"), "").unwrap();
        let report = check(&shot("a"), dir.path());
        assert!(report.valid, "{report:?}");
        assert_eq!((report.warnings.len(), report.expected_frames), (1, Some(15)));
        assert!(!report.unverified.is_empty());
    }

    #[test]
    fn batch_problems_name_their_shot() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("replay.zip"), b"PK\x03\x04rest").unwrap();
        std::fs::write(dir.path().join("camera.json"), "{}").unwrap();
        let mut bad = shot("b");
        bad["settings"]["width"] = json!(541);
        let batch = json!({"schema_version": 1, "external_id": "all", "shots": [shot("a"), bad]});
        let report = check(&batch, dir.path());
        assert!(!report.valid);
        assert_eq!(report.errors.len(), 1);
        assert_eq!(report.errors[0].details, Some(json!({"external_id": "b"})));
        assert_eq!(report.expected_frames, Some(30));
    }

    #[test]
    fn a_byte_order_mark_is_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("shot.json");
        std::fs::write(&file, format!("\u{feff}{}", shot("a"))).unwrap();
        assert!(Manifest::parse(&read_text(&file, "manifest").unwrap()).is_ok());
    }
}
