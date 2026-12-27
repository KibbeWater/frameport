use frameport_core::{
    Digest, ErrorCode, Stage,
    manifest::{Pass, ShotSettings},
    profile::VideoCodec,
    traits::{MediaExpectation, MediaVerifier},
};
use frameport_media::{Inspection, Mp4Verifier};
use std::path::{Path, PathBuf};
use tempfile::TempDir;

/// Ten frames of a test pattern in two groups of five, with B-frames and AAC.
const FIXTURE: &[u8] = include_bytes!("fixtures/testsrc.mp4");

fn expected() -> MediaExpectation {
    MediaExpectation {
        settings: ShotSettings {
            width: 128,
            height: 96,
            fps: 10.0,
            start_tick: 40,
            end_tick: 60,
            audio: true,
            bitrate: None,
            encoder: None,
            initial_camera: None,
            codec: None,
            supersampling: None,
            warmup_frames: None,
            pass: Pass::Color,
            depth_range: None,
            transparent: false,
            camera_track: false,
        },
        codec: VideoCodec::H264,
        frames: None,
    }
}

fn write(bytes: &[u8]) -> (TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("shot 1.mp4");
    std::fs::write(&path, bytes).unwrap();
    (dir, path)
}

/// Replaces the `nth` occurrence of a box name.
fn rename(bytes: &mut [u8], nth: usize, from: &[u8; 4], to: &[u8; 4]) {
    let at = (0..bytes.len() - 4).filter(|i| &bytes[*i..i + 4] == from).nth(nth).unwrap();
    bytes[at..at + 4].copy_from_slice(to);
}

async fn inspect(verifier: Mp4Verifier, bytes: &[u8], expect: &MediaExpectation) -> Inspection {
    let (_dir, path) = write(bytes);
    verifier.inspect(&path, expect).await.unwrap()
}

#[tokio::test]
async fn a_matching_file_passes() {
    let (_dir, path) = write(FIXTURE);
    let check = Mp4Verifier::built_in_only().verify(&path, &expected()).await.unwrap();
    assert!(check.passed && check.info.decoded, "{check:?}");
    assert_eq!(check.info.digest, Digest::of(FIXTURE));
    assert_eq!(check.info.bytes, FIXTURE.len() as u64);
    assert_eq!((check.info.frames, check.info.audio), (Some(10), true));
}

#[tokio::test]
async fn each_mismatch_is_one_discrepancy() {
    type Change = fn(&mut MediaExpectation);
    let cases: [(Change, &[&str]); 7] = [
        (|e| e.settings.width = 130, &["Expected 130x96 pixels, found 128x96."]),
        (|e| e.settings.fps = 11.0, &["Expected 11 fps, found 10.000."]),
        (|e| e.codec = VideoCodec::Av1, &["Expected av1 video, found h264."]),
        // Twelve frames are within tolerance of ten, thirteen are not.
        (|e| e.settings.end_tick = 64, &[]),
        (
            |e| e.settings.end_tick = 66,
            &["Expected 13 frames, found 10.", "Expected 1.300 seconds, found 1.000."],
        ),
        (|e| e.settings.start_tick = 44, &[]),
        (|e| e.settings.audio = false, &[]),
    ];
    for (change, want) in cases {
        let mut expect = expected();
        change(&mut expect);
        let check = inspect(Mp4Verifier::built_in_only(), FIXTURE, &expect).await.check;
        assert_eq!(check.discrepancies, want);
        assert_eq!(check.passed, want.is_empty());
    }
}

#[tokio::test]
async fn a_changed_frame_total_replaces_the_one_from_the_settings() {
    let mut expect = expected();
    // Ten frames asked for a shot of twenty that ran at double speed.
    expect.settings.end_tick = 80;
    for (frames, want) in [
        (Some(10), vec![]),
        // The renderer made more than the file holds.
        (Some(20), vec!["Expected 20 frames, found 10.", "Expected 2.000 seconds, found 1.000."]),
        // Too few to tell a whole file from an empty one, so the settings count.
        (Some(0), vec!["Expected 20 frames, found 10.", "Expected 2.000 seconds, found 1.000."]),
        (Some(1), vec!["Expected 20 frames, found 10.", "Expected 2.000 seconds, found 1.000."]),
        (None, vec!["Expected 20 frames, found 10.", "Expected 2.000 seconds, found 1.000."]),
    ] {
        expect.frames = frames;
        let check = inspect(Mp4Verifier::built_in_only(), FIXTURE, &expect).await.check;
        assert_eq!(check.discrepancies, want, "{frames:?}");
    }
    expect.frames = Some(10);
    let cut = inspect(Mp4Verifier::built_in_only(), &FIXTURE[..FIXTURE.len() - 500], &expect).await;
    assert_eq!(cut.check.discrepancies, ["The file is incomplete. It ends before its last frame."]);
}

#[tokio::test]
async fn missing_audio_is_reported_only_when_requested() {
    let mut silent = FIXTURE.to_vec();
    rename(&mut silent, 1, b"trak", b"free");
    let mut expect = expected();
    let check = inspect(Mp4Verifier::built_in_only(), &silent, &expect).await.check;
    assert_eq!(check.discrepancies, ["Audio was requested, but the file has none."]);
    expect.settings.audio = false;
    assert!(inspect(Mp4Verifier::built_in_only(), &silent, &expect).await.check.passed);
}

#[tokio::test]
async fn truncated_and_damaged_media_fail() {
    let cut = inspect(Mp4Verifier::new(None), &FIXTURE[..FIXTURE.len() - 500], &expected()).await;
    assert_eq!(cut.check.discrepancies, ["The file is incomplete. It ends before its last frame."]);

    let mut damaged = FIXTURE.to_vec();
    let mdat = damaged.windows(4).position(|w| w == b"mdat").unwrap() + 4;
    damaged[mdat..].fill(0xff);
    let check = inspect(Mp4Verifier::built_in_only(), &damaged, &expected()).await.check;
    assert_eq!(check.discrepancies, ["The first frame could not be decoded."]);
    assert!(!check.info.decoded);
}

#[tokio::test]
async fn damaged_frames_never_crash_the_built_in_decoder() {
    let mdat = FIXTURE.windows(4).position(|w| w == b"mdat").unwrap() + 4;
    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    let (_dir, path) = write(FIXTURE);
    let mut caught = 0;
    for _ in 0..1_000 {
        let mut bytes = FIXTURE.to_vec();
        for _ in 0..8 {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            let at = mdat + (seed >> 8) as usize % (bytes.len() - mdat);
            bytes[at] = seed as u8;
        }
        std::fs::write(&path, &bytes).unwrap();
        let check = Mp4Verifier::built_in_only().verify(&path, &expected()).await.unwrap();
        caught += usize::from(!check.passed);
    }
    assert!(caught > 100, "only {caught} damaged files were caught");
}

#[tokio::test]
async fn unusable_files_are_errors_without_paths() {
    let (dir, text) = write(b"this is not a video");
    for path in [&*text, dir.path(), &dir.path().join("absent.mp4")] {
        let e = Mp4Verifier::built_in_only().verify(path, &expected()).await.unwrap_err();
        assert_eq!((e.code, e.stage), (ErrorCode::OutputInvalid, Stage::Validate));
        assert!(!e.message.contains(&*dir.path().to_string_lossy()), "{}", e.message);
    }
}

#[tokio::test]
async fn a_missing_decoder_is_a_note_and_not_a_defect() {
    let off = inspect(Mp4Verifier::container_only(), FIXTURE, &expected()).await;
    assert!(off.check.passed && !off.check.info.decoded);
    assert!(off.note.unwrap().contains("turned off"));

    let mut h265 = FIXTURE.to_vec();
    // The first match is a brand name in the file header.
    rename(&mut h265, 1, b"avc1", b"hvc1");
    let mut expect = expected();
    expect.codec = VideoCodec::H265;
    let built_in = inspect(Mp4Verifier::built_in_only(), &h265, &expect).await;
    assert!(built_in.check.passed && !built_in.check.info.decoded);
    assert!(built_in.note.unwrap().contains("no built-in decoder for h265"));

    let broken = Mp4Verifier::new(Some("no-such-directory/ffmpeg".into()));
    let missing = inspect(broken, &h265, &expect).await;
    assert!(missing.check.passed);
    assert!(missing.note.unwrap().contains("ffmpeg could not be started"));
}

#[cfg(unix)]
#[tokio::test]
async fn a_stuck_ffmpeg_is_killed() {
    use std::{
        os::unix::fs::PermissionsExt,
        time::{Duration, Instant},
    };

    let dir = tempfile::tempdir().unwrap();
    let program = dir.path().join("ffmpeg");
    let pid_file = dir.path().join("pid");
    let script = format!("#!/bin/sh\necho $$ > '{}'\nexec sleep 60\n", pid_file.display());
    std::fs::write(&program, script).unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();

    let mut h265 = FIXTURE.to_vec();
    rename(&mut h265, 1, b"avc1", b"hvc1");
    let mut expect = expected();
    expect.codec = VideoCodec::H265;
    let verifier = Mp4Verifier::new(Some(program)).decode_timeout(Duration::from_secs(2));
    let result = inspect(verifier, &h265, &expect).await;
    assert!(result.note.unwrap().contains("ffmpeg took too long"));

    let pid = std::fs::read_to_string(pid_file).unwrap();
    let alive = || {
        let probe = std::process::Command::new("kill").args(["-0", pid.trim()]).output().unwrap();
        probe.status.success()
    };
    let deadline = Instant::now() + Duration::from_secs(5);
    while alive() {
        assert!(Instant::now() < deadline, "ffmpeg is still running");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Encodes one second of a test pattern. `None` if ffmpeg or the encoder is missing.
fn encode(dir: &Path, args: &[&str]) -> Option<Vec<u8>> {
    encode_as(dir, "mp4", args)
}

fn encode_as(dir: &Path, format: &str, args: &[&str]) -> Option<Vec<u8>> {
    let out = dir.join("encoded").with_extension(format);
    let done = std::process::Command::new("ffmpeg")
        .args(["-nostdin", "-v", "error", "-y", "-f", "lavfi", "-i", "testsrc2=s=128x96:r=10:d=1"])
        .args(args)
        .arg(&out)
        .output()
        .is_ok_and(|o| o.status.success());
    if !done {
        eprintln!("skipped, ffmpeg cannot encode {args:?}");
        return None;
    }
    Some(std::fs::read(out).unwrap())
}

#[tokio::test]
async fn ffmpeg_judges_what_the_built_in_decoder_cannot() {
    let dir = tempfile::tempdir().unwrap();
    let mut expect = expected();
    expect.settings.audio = false;
    let cases: [(VideoCodec, &[&str]); 4] = [
        (VideoCodec::H265, &["-c:v", "libx265", "-x265-params", "log-level=none", "-pix_fmt", "yuv420p"]),
        (VideoCodec::Av1, &["-c:v", "libsvtav1", "-pix_fmt", "yuv420p"]),
        (VideoCodec::H264, &["-c:v", "libx264", "-pix_fmt", "yuv420p10le"]),
        (VideoCodec::H264, &["-c:v", "libx264", "-pix_fmt", "yuv420p", "-flags", "+ildct+ilme"]),
    ];
    for (codec, args) in cases {
        let Some(mut bytes) = encode(dir.path(), args) else { continue };
        expect.codec = codec;
        let built_in = inspect(Mp4Verifier::built_in_only(), &bytes, &expect).await;
        assert!(built_in.check.passed && !built_in.check.info.decoded, "{args:?} {built_in:?}");
        assert!(built_in.note.is_some());

        let both = inspect(Mp4Verifier::new(None), &bytes, &expect).await;
        assert!(both.check.passed && both.check.info.decoded, "{args:?} {both:?}");

        let mdat = bytes.windows(4).position(|w| w == b"mdat").unwrap() + 4;
        let end = bytes.windows(4).position(|w| w == b"moov").unwrap() - 4;
        bytes[mdat..end].fill(0xff);
        let damaged = inspect(Mp4Verifier::new(None), &bytes, &expect).await.check;
        assert_eq!(damaged.discrepancies, ["The first frame could not be decoded."], "{args:?}");
    }
}

#[tokio::test]
async fn quicktime_files_are_checked_too() {
    let dir = tempfile::tempdir().unwrap();
    let mut expect = expected();
    expect.settings.audio = false;
    let cases: [(VideoCodec, &[&str]); 3] = [
        (VideoCodec::Prores, &["-c:v", "prores_ks", "-profile:v", "4444", "-pix_fmt", "yuva444p10le"]),
        (VideoCodec::Prores, &["-c:v", "prores_ks", "-profile:v", "hq"]),
        (VideoCodec::H264, &["-c:v", "libx264", "-pix_fmt", "yuv420p"]),
    ];
    for (codec, args) in cases {
        let Some(bytes) = encode_as(dir.path(), "mov", args) else { continue };
        expect.codec = codec;
        let check = inspect(Mp4Verifier::new(None), &bytes, &expect).await.check;
        assert!(check.passed && check.info.decoded, "{args:?} {check:?}");
        assert_eq!(check.info.video_codec, codec.name());
    }
}

#[tokio::test]
async fn the_built_in_decoder_accepts_common_encoder_output() {
    let dir = tempfile::tempdir().unwrap();
    let mut expect = expected();
    expect.settings.audio = false;
    let cases: [&[&str]; 5] = [
        &["-c:v", "libx264", "-preset", "medium"],
        &["-c:v", "libx264", "-preset", "veryslow", "-crf", "10"],
        &["-c:v", "libx264", "-preset", "ultrafast", "-profile:v", "baseline"],
        &["-c:v", "h264_videotoolbox", "-b:v", "1M"],
        &["-c:v", "h264_nvenc"],
    ];
    for args in cases {
        let args = [args, &["-pix_fmt", "yuv420p"]].concat();
        let Some(bytes) = encode(dir.path(), &args) else { continue };
        let result = inspect(Mp4Verifier::built_in_only(), &bytes, &expect).await;
        assert!(result.check.passed && result.check.info.decoded, "{args:?} {result:?}");
    }
}
