//! A deterministic renderer that needs no game, GPU or codec library.

mod h264;
mod mp4;

use crate::job::{OutputGuard, cancelled, cancelled_error, check_request, emit};
use async_trait::async_trait;
use frameport_core::{
    Error, ErrorCode, RENDERER_SIMULATED, Result, Stage,
    job::{CAMERA_TRACK, Progress, Timing},
    manifest::{ShotSettings, TICKS_PER_SECOND},
    peer::RendererInfo,
    profile::{EncoderPolicy, VideoCodec},
    traits::{RenderEvent, RenderOutcome, RenderRequest, Renderer},
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    collections::BTreeMap,
    io::SeekFrom,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncSeekExt, AsyncWriteExt},
    sync::{mpsc, watch},
};

/// Shot extension that selects failures.
pub const EXTENSION: &str = "frameport.simulation";
const EXTENSION_VERSION: u32 = 1;
const ENCODER: &str = "simulated-h264";
const MAX_SIDE: u32 = 8192;
/// Bounds the file size and the in-memory sample tables.
const MAX_FRAMES: u64 = 1_000_000;

/// Data of the `frameport.simulation` extension. Everything is off by default.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Simulation {
    /// `prepare` or `render`. Render failures happen halfway through.
    pub fail_at_stage: Option<Stage>,
    /// Code for the failure. Defaults to `RENDER_FAILED`.
    pub code: Option<ErrorCode>,
    pub delay_ms_per_frame: u64,
    /// Fails halfway with `RENDERER_CRASHED`.
    pub crash: bool,
    /// Reports success but leaves a truncated file.
    pub corrupt_output: bool,
    /// Reports success but renders at half the size.
    pub wrong_dimensions: bool,
    /// Playback speed, as a speed keyframe over the whole shot would set it.
    /// Half the speed doubles the frames.
    pub speed: Option<f64>,
    /// Applies the failures above to this many attempts only. With no failure
    /// chosen, those attempts fail while rendering.
    pub fail_first_attempts: Option<u32>,
}

impl Simulation {
    fn from_request(request: &RenderRequest) -> Result<Self> {
        let Some(extension) = request.offer.manifest.extensions.get(EXTENSION) else {
            return Ok(Self::default());
        };
        if extension.version != EXTENSION_VERSION {
            return Err(Error::new(
                ErrorCode::UnsupportedExtension,
                Stage::Prepare,
                format!("This version of '{EXTENSION}' is not supported."),
            )
            .versions(extension.version.to_string(), EXTENSION_VERSION.to_string()));
        }
        let mut simulation: Self = if extension.data.is_null() {
            Self::default()
        } else {
            serde_json::from_value(extension.data.clone())
                .map_err(|e| Error::invalid(format!("'{EXTENSION}' is not valid: {e}")).at(Stage::Prepare))?
        };
        if !matches!(simulation.fail_at_stage, None | Some(Stage::Prepare | Stage::Render)) {
            return Err(Error::invalid("fail_at_stage must be 'prepare' or 'render'.").at(Stage::Prepare));
        }
        if simulation.speed.is_some_and(|speed| !(0.01..=100.0).contains(&speed)) {
            return Err(Error::invalid("speed must be between 0.01 and 100.").at(Stage::Prepare));
        }
        if let Some(limit) = simulation.fail_first_attempts {
            if request.offer.attempt > limit {
                let Self { delay_ms_per_frame, speed, .. } = simulation;
                simulation = Self { delay_ms_per_frame, speed, ..Self::default() };
            } else if simulation.fail_at_stage.is_none()
                && !(simulation.crash || simulation.corrupt_output || simulation.wrong_dimensions)
            {
                simulation.fail_at_stage = Some(Stage::Render);
            }
        }
        Ok(simulation)
    }

    fn frames(&self, settings: &ShotSettings) -> u64 {
        let frames = settings.frame_count();
        self.speed.map_or(frames, |speed| (frames as f64 / speed).round() as u64)
    }

    fn failure(&self, stage: Stage) -> Result<()> {
        if self.fail_at_stage != Some(stage) {
            return Ok(());
        }
        Err(Error::new(self.code.unwrap_or(ErrorCode::RenderFailed), stage, "Simulated failure."))
    }
}

/// Renders synthetic but fully playable H.264 footage.
#[derive(Debug, Default)]
pub struct SimulatedRenderer;

impl SimulatedRenderer {
    pub fn new() -> Self {
        Self
    }
}

fn unsupported(message: impl Into<String>) -> Error {
    Error::new(ErrorCode::UnsupportedSetting, Stage::Prepare, message)
}

/// Returns the substitutions to report.
fn check_settings(request: &RenderRequest, frames: u64) -> Result<Vec<String>> {
    let settings = &request.offer.manifest.settings;
    let export = request.offer.manifest.export(&request.revision.spec.export)?;
    if export.codec != VideoCodec::H264 {
        return Err(unsupported("The simulated renderer only produces H.264."));
    }
    let (w, h) = (settings.width, settings.height);
    if w == 0 || h == 0 || w % 2 != 0 || h % 2 != 0 {
        return Err(unsupported("Width and height must be even and greater than zero."));
    }
    if w > MAX_SIDE || h > MAX_SIDE || w.div_ceil(16) * h.div_ceil(16) > h264::MAX_MACROBLOCKS {
        return Err(unsupported("The picture is too large for the simulated renderer.")
            .versions(format!("{w}x{h}"), format!("{MAX_SIDE}x4320")));
    }
    if !(1.0..=1000.0).contains(&settings.fps) {
        return Err(unsupported("The frame rate must be between 1 and 1000."));
    }
    match frames {
        0 => return Err(unsupported("The tick range is too short to produce a frame.")),
        n if n > MAX_FRAMES => {
            return Err(Error::new(
                ErrorCode::LimitExceeded,
                Stage::Prepare,
                "The shot has too many frames for the simulated renderer.",
            )
            .versions(n.to_string(), MAX_FRAMES.to_string()));
        }
        _ => {}
    }
    match export.encoder {
        EncoderPolicy::Exact(name) if name != ENCODER => {
            Err(unsupported("The requested encoder is not available.").versions(name, ENCODER))
        }
        EncoderPolicy::PreferHardware => {
            Ok(vec![format!("No hardware encoder is available, so {ENCODER} was used.")])
        }
        _ => Ok(Vec::new()),
    }
}

#[async_trait]
impl Renderer for SimulatedRenderer {
    fn id(&self) -> &str {
        RENDERER_SIMULATED
    }

    async fn probe(&self) -> Result<RendererInfo> {
        Ok(RendererInfo {
            id: RENDERER_SIMULATED.into(),
            version: env!("CARGO_PKG_VERSION").into(),
            available: true,
            problems: Vec::new(),
            encoders: vec![ENCODER.into()],
            extensions: BTreeMap::from([(EXTENSION.into(), EXTENSION_VERSION)]),
            max_width: MAX_SIDE,
            max_height: MAX_SIDE,
            reports_frames: true,
        })
    }

    async fn render(
        &self,
        request: RenderRequest,
        events: mpsc::Sender<RenderEvent>,
        mut cancel: watch::Receiver<bool>,
    ) -> Result<RenderOutcome> {
        let started = Instant::now();
        emit(&events, RenderEvent::Preparing).await;
        check_request(&request, &[(EXTENSION, EXTENSION_VERSION)])?;
        let simulation = Simulation::from_request(&request)?;
        let settings = &request.offer.manifest.settings;
        let frames = simulation.frames(settings);
        let substitutions = check_settings(&request, frames)?;
        simulation.failure(Stage::Prepare)?;

        let guard = OutputGuard::new(&request.output)?;
        encode(&request, &simulation, &events, &mut cancel).await?;
        if settings.camera_track {
            std::fs::write(request.files.join(CAMERA_TRACK), camera_track(settings, frames))?;
        }
        guard.keep();
        let elapsed = started.elapsed().as_millis() as u64;
        Ok(RenderOutcome {
            renderer_version: env!("CARGO_PKG_VERSION").into(),
            encoder: ENCODER.into(),
            substitutions,
            frames: (frames != settings.frame_count()).then_some(frames),
            applied: None,
            scene: None,
            timing: Timing { export_ms: Some(elapsed), total_ms: Some(elapsed), ..Timing::default() },
            usage: None,
        })
    }

    async fn shutdown(&self) -> Result<()> {
        Ok(())
    }
}

/// A camera that looks north and moves one block per second.
fn camera_track(s: &ShotSettings, frames: u64) -> String {
    let frames: Vec<_> = (0..frames)
        .map(|n| {
            let seconds = n as f64 / s.fps;
            json!({
                "tick": f64::from(s.start_tick) + seconds * TICKS_PER_SECOND,
                "position": [seconds, 64.0, 0.0],
                "rotation": [0.0, 0.0, 0.0, 1.0],
                "yaw": 180.0, "pitch": 0.0, "fov": 70.0
            })
        })
        .collect();
    let track = json!({
        "version": 1, "width": s.width, "height": s.height, "fps": s.fps, "start_tick": s.start_tick,
        "frames": frames, "near": 0.05, "far": 1024.0
    });
    track.to_string()
}

async fn encode(
    request: &RenderRequest,
    simulation: &Simulation,
    events: &mpsc::Sender<RenderEvent>,
    cancel: &mut watch::Receiver<bool>,
) -> Result<()> {
    let s = &request.offer.manifest.settings;
    let (mut width, mut height) = (s.width, s.height);
    if simulation.wrong_dimensions {
        (width, height) = ((width / 4 * 2).max(2), (height / 4 * 2).max(2));
    }
    let total = simulation.frames(s);
    // One key frame per second of footage.
    let gop = s.fps.ceil() as u64;
    let encoder = h264::Encoder::new(width, height, s.fps, gop);
    let mut muxer = mp4::Muxer::new(width, height, s.fps, encoder.decoder_config(), s.audio);
    let io = |e: std::io::Error| Error::from(e).at(Stage::Render);
    let mut file = tokio::fs::File::create_new(&request.output).await.map_err(io)?;
    file.write_all(&muxer.header()).await.map_err(io)?;

    emit(events, RenderEvent::Log(format!("Simulating {total} frames at {width}x{height}."))).await;
    emit(events, RenderEvent::Rendering).await;
    let report_every = total.div_ceil(20);
    let mut chunk = Vec::new();
    for index in 0..total {
        if simulation.delay_ms_per_frame > 0 {
            tokio::select! {
                biased;
                () = cancelled(cancel) => {}
                () = tokio::time::sleep(Duration::from_millis(simulation.delay_ms_per_frame)) => {}
            }
        }
        if *cancel.borrow() {
            return Err(cancelled_error());
        }
        if index == total / 2 {
            simulation.failure(Stage::Render)?;
            if simulation.crash {
                return Err(Error::new(
                    ErrorCode::RendererCrashed,
                    Stage::Render,
                    "The simulated renderer crashed.",
                ));
            }
        }
        chunk.push((encoder.frame(index), encoder.is_key(index)));
        let done = index + 1;
        if done % gop == 0 || done == total {
            file.write_all(&muxer.chunk(&chunk)).await.map_err(io)?;
            chunk.clear();
        }
        if done % report_every == 0 || done == total {
            let progress =
                Progress { frames_done: Some(done), frames_total: Some(total), ..Progress::default() };
            emit(events, RenderEvent::Progress(progress)).await;
            // Lets a canceller run on a single-threaded runtime.
            tokio::task::yield_now().await;
        }
    }

    let trailer = muxer.finish();
    file.write_all(&trailer.moov).await.map_err(io)?;
    file.seek(SeekFrom::Start(trailer.mdat_offset)).await.map_err(io)?;
    file.write_all(&trailer.mdat_header).await.map_err(io)?;
    file.flush().await.map_err(io)?;
    if simulation.corrupt_output {
        let length = file.metadata().await.map_err(io)?.len();
        file.set_len(length / 2).await.map_err(io)?;
    }
    file.sync_all().await.map_err(io)
}
