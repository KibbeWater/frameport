//! Repository tasks. Run with `cargo xtask <task>`.

mod docs;
mod privacy;
mod schemas;

use anyhow::{Context, Result, bail};
use clap::Parser;
use std::{
    collections::BTreeSet,
    fs, io,
    path::{Path, PathBuf},
    process::ExitCode,
};

#[derive(Parser)]
#[command(name = "xtask")]
enum Task {
    /// Write the JSON Schemas in `schemas/`
    Schemas {
        /// Only fail if they are out of date
        #[arg(long)]
        check: bool,
    },
    /// Write the command reference in `docs/`
    Docs {
        /// Only fail if it is out of date
        #[arg(long)]
        check: bool,
        /// Ask this executable instead of building one
        #[arg(long)]
        frameport: Option<PathBuf>,
    },
    /// Look for home directories, e-mail addresses and private terms
    ///
    /// Reads every file that git tracks or would add. Findings are reported
    /// without the text, so the output is safe in a public log.
    PrivacyCheck(privacy::Args),
}

fn root() -> PathBuf {
    let xtask = Path::new(env!("CARGO_MANIFEST_DIR"));
    xtask.parent().expect("xtask is inside the workspace").to_owned()
}

fn main() -> Result<ExitCode> {
    let root = root();
    match Task::parse() {
        Task::Schemas { check } => {
            let files = schemas::files()?;
            let wanted: BTreeSet<_> = files.iter().map(|(name, _)| name.clone()).collect();
            let dir = root.join("schemas");
            let stale: Vec<_> = list(&dir, "")?.into_iter().filter(|name| !wanted.contains(name)).collect();
            if check && !stale.is_empty() {
                bail!(
                    "These schemas are no longer generated: {}. Run `cargo xtask schemas`.",
                    stale.join(", ")
                );
            }
            for name in &stale {
                fs::remove_file(dir.join(name))?;
            }
            sync(&dir, &files, check, "cargo xtask schemas")?;
        }
        Task::Docs { check, frameport } => {
            let text = docs::reference(&root, frameport.as_deref())?;
            sync(&root.join("docs"), &[(docs::FILE.into(), text)], check, "cargo xtask docs")?;
        }
        Task::PrivacyCheck(args) => return privacy::run(&root, &args),
    }
    Ok(ExitCode::SUCCESS)
}

/// Writes the files, or fails if one of them differs.
fn sync(dir: &Path, files: &[(String, String)], check: bool, fix: &str) -> Result<()> {
    for (name, wanted) in files {
        let path = dir.join(name);
        // Git may have changed the line endings.
        let current = match fs::read_to_string(&path) {
            Ok(text) => text.replace("\r\n", "\n"),
            Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(e).with_context(|| format!("{name} cannot be read")),
        };
        if current == *wanted {
            continue;
        }
        if check {
            bail!("{name} is out of date. Run `{fix}`.");
        }
        fs::create_dir_all(path.parent().expect("the file is in a directory"))?;
        fs::write(&path, wanted).with_context(|| format!("{name} cannot be written"))?;
        println!("wrote {name}");
    }
    Ok(())
}

/// JSON files below `dir`, as `/`-separated relative names.
fn list(dir: &Path, prefix: &str) -> Result<Vec<String>> {
    let mut found = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = format!("{prefix}{}", entry.file_name().to_string_lossy());
        if entry.file_type()?.is_dir() {
            found.extend(list(&entry.path(), &format!("{name}/"))?);
        } else if name.ends_with(".json") {
            found.push(name);
        }
    }
    Ok(found)
}
