//! Decoding through an external ffmpeg, for streams the built-in decoder
//! cannot judge. ffmpeg runs as a separate program and is never bundled.

use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    process::Stdio,
};
use tokio::{io::AsyncReadExt, process::Command};

/// Finds ffmpeg on `PATH`. Relative entries are skipped, because they would
/// run whatever is in the current directory.
pub fn find() -> Option<PathBuf> {
    let name = format!("ffmpeg{}", std::env::consts::EXE_SUFFIX);
    std::env::split_paths(&std::env::var_os("PATH")?)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(&name))
        .find(|path| path.is_file())
}

pub enum Outcome {
    /// Picture size of the decoded frames.
    Decoded(u32, u32),
    /// Which frame failed.
    Damaged(&'static str),
    /// ffmpeg could not be started.
    Unavailable,
}

/// Dropping the future kills ffmpeg.
pub async fn decode(program: &Path, file: &Path, duration: f64, fps: f64) -> Outcome {
    let near_end = if fps > 0.0 { (duration - 3.0 / fps).max(0.0) } else { 0.0 };
    let mut size = (0, 0);
    for (name, start, only_one) in
        [("first", 0.0, true), ("middle", duration / 2.0, true), ("last", near_end, false)]
    {
        match run(program, file, start, only_one).await {
            Err(_) => return Outcome::Unavailable,
            Ok(None) => return Outcome::Damaged(name),
            Ok(Some(found)) => size = found,
        }
    }
    Outcome::Decoded(size.0, size.1)
}

async fn run(program: &Path, file: &Path, start: f64, only_one: bool) -> std::io::Result<Option<(u32, u32)>> {
    let mut input = OsString::from("file:");
    input.push(file);
    let mut command = Command::new(program);
    command
        .args(["-nostdin", "-v", "quiet", "-xerror", "-err_detect", "explode"])
        .args(["-protocol_whitelist", "file", "-f", "mov", "-ss", &format!("{start:.6}"), "-i"])
        .arg(input)
        .args(["-map", "0:v:0"]);
    if only_one {
        command.args(["-frames:v", "1"]);
    }
    command
        .args(["-f", "framemd5", "pipe:1"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW

    let mut child = command.spawn()?;
    let mut listing = String::new();
    if let Some(stdout) = child.stdout.take() {
        stdout.take(1 << 20).read_to_string(&mut listing).await?;
    }
    let status = child.wait().await?;
    Ok(if status.success() { parse_listing(&listing) } else { None })
}

/// Reads the picture size from a `framemd5` listing with at least one frame.
fn parse_listing(listing: &str) -> Option<(u32, u32)> {
    listing.lines().find(|l| !l.starts_with('#') && !l.is_empty())?;
    let size = listing.lines().find_map(|l| l.strip_prefix("#dimensions 0: "))?;
    let (width, height) = size.trim().split_once('x')?;
    Some((width.parse().ok()?, height.parse().ok()?))
}
