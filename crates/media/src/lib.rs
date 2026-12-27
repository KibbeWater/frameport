//! Checks a finished MP4 against the shot that asked for it.
//!
//! The container is always checked. Representative frames are decoded with a
//! built-in H.264 decoder, and with ffmpeg for anything that decoder cannot
//! judge. If neither can, the check still runs, `MediaInfo::decoded` is false
//! and [`Inspection::note`] says why.

mod ffmpeg;
mod h264;
mod mp4;

use async_trait::async_trait;
use frameport_core::{
    Digest, Error, ErrorCode, Result, Stage,
    job::{MediaCheck, MediaInfo},
    manifest::FRAME_TOLERANCE,
    profile::VideoCodec,
    traits::{MediaExpectation, MediaVerifier},
};
use mp4::{Movie, ProbeError};
use std::{
    fs::File,
    io::{ErrorKind, Read},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};

const DECODE_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Clone, Debug)]
pub struct Mp4Verifier {
    decoding: Decoding,
    timeout: Duration,
}

#[derive(Clone, Debug)]
enum Decoding {
    Off,
    On { ffmpeg: Option<PathBuf> },
}

/// A check plus what could not be checked.
#[derive(Clone, Debug)]
pub struct Inspection {
    pub check: MediaCheck,
    /// Why no frames were decoded. This is not a defect of the file.
    pub note: Option<String>,
}

impl Mp4Verifier {
    /// Uses `ffmpeg` if given, otherwise the first one on `PATH`, as the
    /// second decoder.
    pub fn new(ffmpeg: Option<PathBuf>) -> Self {
        Self::with(Decoding::On { ffmpeg: ffmpeg.or_else(ffmpeg::find) })
    }

    /// Never starts another program, so results do not depend on the machine.
    pub fn built_in_only() -> Self {
        Self::with(Decoding::On { ffmpeg: None })
    }

    /// Checks the container only. For renderers whose frames are placeholders.
    pub fn container_only() -> Self {
        Self::with(Decoding::Off)
    }

    fn with(decoding: Decoding) -> Self {
        Self { decoding, timeout: DECODE_TIMEOUT }
    }

    /// Limits how long each decoder may run.
    pub fn decode_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub async fn inspect(&self, file: &Path, expect: &MediaExpectation) -> Result<Inspection> {
        let stop = Arc::new(AtomicBool::new(false));
        let _stop_on_drop = StopOnDrop(stop.clone());
        let path = file.to_owned();
        let built_in = matches!(self.decoding, Decoding::On { .. }).then_some(self.timeout);
        let (movie, mut info, mut frames) =
            tokio::task::spawn_blocking(move || measure(&path, built_in, &stop)).await.map_err(|_| {
                Error::internal("The media check stopped unexpectedly.").at(Stage::Validate)
            })??;

        if !matches!(frames, Frames::Decoded(..))
            && !movie.truncated
            && let Decoding::On { ffmpeg: Some(program) } = &self.decoding
        {
            let run = ffmpeg::decode(program, file, info.duration_seconds, info.fps);
            match tokio::time::timeout(self.timeout, run).await {
                Ok(ffmpeg::Outcome::Decoded(w, h)) => frames = Frames::Decoded(w, h),
                Ok(ffmpeg::Outcome::Damaged(name)) => frames = Frames::Damaged(name),
                Ok(ffmpeg::Outcome::Unavailable) => frames.explain("ffmpeg could not be started"),
                Err(_) => frames.explain("ffmpeg took too long"),
            }
        }

        let mut discrepancies = compare(&info, expect);
        if movie.truncated {
            discrepancies.push("The file is incomplete. It ends before its last frame.".into());
        }
        let mut note = None;
        match frames {
            Frames::Decoded(w, h) => {
                info.decoded = true;
                if (w, h) != (info.width, info.height) {
                    discrepancies.push(format!(
                        "Decoded frames are {w}x{h}, but the file declares {}x{}.",
                        info.width, info.height
                    ));
                }
            }
            Frames::Damaged(name) => {
                discrepancies.push(format!("The {name} frame could not be decoded."));
            }
            Frames::Unknown(reason) => {
                note = Some(format!("No frames were decoded: {reason}. Only the container was checked."));
            }
        }
        let passed = discrepancies.is_empty();
        Ok(Inspection { check: MediaCheck { info, passed, discrepancies }, note })
    }
}

#[async_trait]
impl MediaVerifier for Mp4Verifier {
    async fn verify(&self, file: &Path, expect: &MediaExpectation) -> Result<MediaCheck> {
        let Inspection { check, note } = self.inspect(file, expect).await?;
        if let Some(note) = note {
            tracing::info!("{note}");
        }
        Ok(check)
    }
}

/// Result of decoding representative frames.
enum Frames {
    Decoded(u32, u32),
    Damaged(&'static str),
    Unknown(String),
}

impl Frames {
    /// Adds why ffmpeg gave no answer. A built-in verdict stands.
    fn explain(&mut self, why: &str) {
        if let Self::Unknown(reason) = self {
            *reason = format!("{reason}, and {why}");
        }
    }
}

struct StopOnDrop(Arc<AtomicBool>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Relaxed);
    }
}

/// Hashes, indexes and decodes through one handle, so all three see the same file.
fn measure(path: &Path, decode: Option<Duration>, stop: &AtomicBool) -> Result<(Movie, MediaInfo, Frames)> {
    match path.metadata() {
        Ok(meta) if meta.is_file() => {}
        Err(e) if e.kind() != ErrorKind::NotFound => return Err(io_error(e)),
        _ => return Err(unusable("the renderer did not write it")),
    }
    let mut file = File::open(path).map_err(io_error)?;

    let mut hasher = blake3::Hasher::new();
    let mut buffer = vec![0; 1 << 20];
    loop {
        if stop.load(Relaxed) {
            return Err(Error::new(ErrorCode::Cancelled, Stage::Validate, "The media check was cancelled."));
        }
        match file.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => hasher.update(&buffer[..n]),
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Err(io_error(e)),
        };
    }
    let bytes = hasher.count();

    let movie = mp4::probe(&mut file, bytes).map_err(|e| match e {
        ProbeError::Io(e) => io_error(e),
        ProbeError::Invalid(reason) => unusable(reason),
    })?;
    let video = &movie.video;
    let info = MediaInfo {
        bytes,
        digest: Digest::from_hash(hasher.finalize()),
        width: video.width,
        height: video.height,
        fps: video.fps(),
        duration_seconds: video.duration_seconds(),
        frames: Some(video.samples.len() as u64),
        video_codec: video.codec.clone(),
        audio: movie.audio,
        decoded: false,
    };

    let frames = match decode {
        None => Frames::Unknown("decoding is turned off".into()),
        Some(_) if movie.truncated => Frames::Unknown("the file is incomplete".into()),
        Some(_) if video.codec != "h264" => {
            Frames::Unknown(format!("there is no built-in decoder for {}", video.codec))
        }
        Some(timeout) => {
            let deadline = Instant::now() + timeout;
            let stopped = || stop.load(Relaxed) || Instant::now() >= deadline;
            match h264::decode(&mut file, video, &stopped) {
                Ok((w, h)) => Frames::Decoded(w, h),
                Err(h264::Fault::Damaged(name)) => Frames::Damaged(name),
                Err(h264::Fault::Unsupported(reason)) => Frames::Unknown(reason.into()),
                Err(h264::Fault::Stopped) => Frames::Unknown("the built-in decoder took too long".into()),
                Err(h264::Fault::Io(e)) => return Err(io_error(e)),
            }
        }
    };
    Ok((movie, info, frames))
}

fn io_error(e: std::io::Error) -> Error {
    Error::from(e).at(Stage::Validate)
}

fn unusable(reason: &str) -> Error {
    Error::new(
        ErrorCode::OutputInvalid,
        Stage::Validate,
        format!("The rendered file is not a usable MP4: {reason}."),
    )
}

fn compare(info: &MediaInfo, expect: &MediaExpectation) -> Vec<String> {
    let want = &expect.settings;
    let mut found = Vec::new();

    let codec = match expect.codec {
        VideoCodec::H264 => "h264",
        VideoCodec::H265 => "h265",
        VideoCodec::Av1 => "av1",
    };
    if info.video_codec != codec {
        found.push(format!("Expected {codec} video, found {}.", info.video_codec));
    }
    if (info.width, info.height) != (want.width, want.height) {
        found.push(format!(
            "Expected {}x{} pixels, found {}x{}.",
            want.width, want.height, info.width, info.height
        ));
    }
    // Tells 59.94 from 60 on anything longer than two seconds, and allows a
    // rounding error of one millisecond over the whole file.
    let slack = want.fps * 0.0005 + 0.001 * want.fps / info.duration_seconds.max(0.001);
    if (info.fps - want.fps).abs() > slack {
        found.push(format!("Expected {} fps, found {:.3}.", want.fps, info.fps));
    }
    // Within the tolerance of such a small total, an empty file would pass.
    let changed = expect.frames.filter(|frames| *frames > FRAME_TOLERANCE);
    let (planned, seconds) = match changed {
        Some(frames) => (frames, frames as f64 / want.fps),
        None => (want.frame_count(), want.duration_seconds()),
    };
    let frames = info.frames.unwrap_or(0);
    if frames.abs_diff(planned) > FRAME_TOLERANCE {
        found.push(format!("Expected {planned} frames, found {frames}."));
    }
    if (info.duration_seconds - seconds).abs() > (FRAME_TOLERANCE as f64 + 0.5) / want.fps {
        found.push(format!("Expected {seconds:.3} seconds, found {:.3}.", info.duration_seconds));
    }
    if want.audio && !info.audio {
        found.push("Audio was requested, but the file has none.".into());
    }
    found
}
