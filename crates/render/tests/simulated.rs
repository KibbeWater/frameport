mod common;

use common::{offer, revision};
use frameport_core::{
    Error, ErrorCode, Stage,
    manifest::Extension,
    traits::{RenderEvent, RenderOutcome, RenderRequest, Renderer},
};
use frameport_render::{SIMULATION_EXTENSION, SimulatedRenderer};
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::Path, time::Duration};
use tokio::sync::{mpsc, watch};

fn request(dir: &Path, simulation: Option<Value>) -> RenderRequest {
    let mut offer = offer("job_a", b"replay");
    if let Some(data) = simulation {
        let extension = Extension { version: 1, required: true, data, assets: BTreeMap::new() };
        offer.manifest.extensions.insert(SIMULATION_EXTENSION.into(), extension);
    }
    RenderRequest {
        offer,
        revision: revision("26.3"),
        inputs: BTreeMap::new(),
        instance_dir: dir.to_owned(),
        spare_dir: None,
        job_dir: dir.to_owned(),
        output: dir.join("out.mp4"),
        files: dir.to_owned(),
    }
}

async fn run(request: RenderRequest) -> (Result<RenderOutcome, Error>, Vec<String>) {
    let (tx, mut rx) = mpsc::channel(256);
    let (_stop, cancel) = watch::channel(false);
    let output = request.output.clone();
    let result = SimulatedRenderer::new().render(request, tx, cancel).await;
    assert_eq!(output.exists(), result.is_ok());
    let mut events = Vec::new();
    while let Some(event) = rx.recv().await {
        events.push(format!("{event:?}"));
    }
    (result, events)
}

/// Returns a box's payload, following `path` from the top level.
fn find<'a>(mut data: &'a [u8], path: &[&[u8; 4]]) -> Option<&'a [u8]> {
    let (kind, rest) = path.split_first()?;
    while data.len() >= 8 {
        let size = u32::from_be_bytes(data[..4].try_into().unwrap()) as usize;
        assert!(size >= 8 && size <= data.len(), "broken box structure");
        if &data[4..8] == *kind {
            let body = &data[8..size];
            return if rest.is_empty() { Some(body) } else { find(body, rest) };
        }
        data = &data[size..];
    }
    None
}

fn u32_at(data: &[u8], at: usize) -> u32 {
    u32::from_be_bytes(data[at..at + 4].try_into().unwrap())
}

#[tokio::test]
async fn output_matches_the_request_and_is_deterministic() {
    let dir = tempfile::tempdir().unwrap();
    let (result, events) = run(request(dir.path(), None)).await;
    assert!(result.unwrap().substitutions.is_empty());
    let bytes = std::fs::read(dir.path().join("out.mp4")).unwrap();
    assert!(bytes.len() < 100_000, "{} bytes", bytes.len());

    let stbl: &[&[u8; 4]] = &[b"moov", b"trak", b"mdia", b"minf", b"stbl"];
    let table = |name| find(&bytes, &[stbl, &[name]].concat()).unwrap();
    let entry = &table(b"stsd")[8..];
    assert_eq!(&entry[4..8], b"avc1");
    assert_eq!((entry[32..34].to_vec(), entry[34..36].to_vec()), (vec![4, 56], vec![7, 128]));
    let sizes = table(b"stsz");
    assert_eq!(u32_at(sizes, 8), 60);
    // Ticks per frame against the timescale is the frame rate.
    let timescale = u32_at(find(&bytes, &[b"moov", b"trak", b"mdia", b"mdhd"]).unwrap(), 20);
    assert_eq!(timescale / u32_at(table(b"stts"), 12), 60);
    // Every sample is one length-prefixed NAL unit where the tables say.
    let mut offset = u32_at(table(b"stco"), 8) as usize;
    for i in 0..60 {
        let size = u32_at(sizes, 12 + i * 4) as usize;
        assert_eq!(u32_at(&bytes, offset) as usize + 4, size);
        assert_eq!(bytes[offset + 4], if i == 0 { 0x65 } else { 0x61 });
        offset += size;
    }
    assert!(bytes.windows(4).any(|w| w == b"mp4a"));

    std::fs::remove_file(dir.path().join("out.mp4")).unwrap();
    let mut silent = request(dir.path(), None);
    let (_, again) = run(silent.clone()).await;
    assert_eq!(events, again);
    assert_eq!(std::fs::read(dir.path().join("out.mp4")).unwrap(), bytes);
    std::fs::remove_file(dir.path().join("out.mp4")).unwrap();
    silent.offer.manifest.settings.audio = false;
    run(silent).await.0.unwrap();
    let bytes = std::fs::read(dir.path().join("out.mp4")).unwrap();
    assert!(!bytes.windows(4).any(|w| w == b"mp4a"));
}

#[tokio::test]
async fn failures_are_selectable() {
    let dir = tempfile::tempdir().unwrap();
    for (data, code, stage) in [
        (json!({"fail_at_stage": "prepare"}), ErrorCode::RenderFailed, Stage::Prepare),
        (json!({"fail_at_stage": "render", "code": "TIMEOUT"}), ErrorCode::Timeout, Stage::Render),
        (json!({"crash": true}), ErrorCode::RendererCrashed, Stage::Render),
        (json!({"fail_first_attempts": 1}), ErrorCode::RenderFailed, Stage::Render),
        (json!({"fail_at_stage": "return"}), ErrorCode::InvalidInput, Stage::Prepare),
        (json!({"speed": 0}), ErrorCode::InvalidInput, Stage::Prepare),
        (json!({"unknown_option": 1}), ErrorCode::InvalidInput, Stage::Prepare),
    ] {
        let error = run(request(dir.path(), Some(data.clone()))).await.0.unwrap_err();
        assert_eq!((error.code, error.stage), (code, stage), "{data}");
    }
    let mut second = request(dir.path(), Some(json!({"crash": true, "fail_first_attempts": 1})));
    second.offer.attempt = 2;
    run(second).await.0.unwrap();
}

#[tokio::test]
async fn bad_output_is_reported_as_success() {
    let dir = tempfile::tempdir().unwrap();
    run(request(dir.path(), Some(json!({"wrong_dimensions": true})))).await.0.unwrap();
    let bytes = std::fs::read(dir.path().join("out.mp4")).unwrap();
    let tkhd = find(&bytes, &[b"moov", b"trak", b"tkhd"]).unwrap();
    assert_eq!((u32_at(tkhd, 88) >> 16, u32_at(tkhd, 92) >> 16), (540, 960));
    std::fs::remove_file(dir.path().join("out.mp4")).unwrap();
    run(request(dir.path(), Some(json!({"corrupt_output": true})))).await.0.unwrap();
    let half = std::fs::read(dir.path().join("out.mp4")).unwrap();
    assert!(!half.windows(4).any(|w| w == b"moov"));
}

#[tokio::test(start_paused = true)]
async fn cancellation_interrupts_a_slow_render() {
    let dir = tempfile::tempdir().unwrap();
    let request = request(dir.path(), Some(json!({"delay_ms_per_frame": 3_600_000})));
    let output = request.output.clone();
    let (tx, mut rx) = mpsc::channel(64);
    let (stop, cancel) = watch::channel(false);
    let task = tokio::spawn(async move { SimulatedRenderer::new().render(request, tx, cancel).await });
    while !matches!(rx.recv().await.unwrap(), RenderEvent::Rendering) {}
    tokio::time::sleep(Duration::from_secs(10)).await;
    assert!(output.exists());
    let before = tokio::time::Instant::now();
    stop.send(true).unwrap();
    assert_eq!(task.await.unwrap().unwrap_err().code, ErrorCode::Cancelled);
    assert!(before.elapsed() < Duration::from_secs(1));
    assert!(!output.exists());
}

#[tokio::test]
async fn unsupported_requests_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let base = request(dir.path(), None);
    let mut encoder = base.clone();
    encoder.offer.manifest.settings.encoder = Some("libx264".into());
    let mut size = base.clone();
    size.offer.manifest.settings.width = 9000;
    let mut long = base.clone();
    long.offer.manifest.settings.end_tick = u32::MAX;
    let mut extension = base;
    extension.offer.manifest.extensions.insert(
        "com.example.actors".into(),
        Extension { version: 1, required: true, data: Value::Null, assets: BTreeMap::new() },
    );
    for (request, code) in [
        (encoder, ErrorCode::UnsupportedSetting),
        (size, ErrorCode::UnsupportedSetting),
        (long, ErrorCode::LimitExceeded),
        (extension, ErrorCode::UnsupportedExtension),
    ] {
        assert_eq!(run(request).await.0.unwrap_err().code, code);
    }
}
