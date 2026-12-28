//! Stands in for Java and the in-game bridge in tests/flashback.rs.
//! `-Dfake.mode=<mode>` selects the behaviour.

use frameport_core::{BRIDGE_VERSION, job::Applied, scene::SceneReport};
use frameport_render::protocol::{
    BridgeMessage, BridgeTimings, ConnectionFile, EncoderInfo, FailureCode, Hello, HostMessage, JobKey,
    LogLevel, Phase, SceneProvider, StartJob, StartScene, Versions,
};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpStream,
    time::Duration,
};

/// One second at 60 fps, which the tests ask for.
const FRAMES: u64 = 60;

struct Bridge {
    reader: BufReader<TcpStream>,
    writer: TcpStream,
    mode: String,
}

impl Bridge {
    fn send(&mut self, message: &BridgeMessage) {
        let mut line = serde_json::to_vec(message).unwrap();
        line.push(b'\n');
        self.writer.write_all(&line).unwrap();
    }

    /// `None` once the host has gone away.
    fn receive(&mut self) -> Option<HostMessage> {
        let mut line = String::new();
        match self.reader.read_line(&mut line) {
            Ok(0) | Err(_) => None,
            Ok(_) => Some(serde_json::from_str(&line).unwrap()),
        }
    }

    fn progress(&mut self, key: &JobKey, phase: Phase, frames: Option<(u64, u64)>) {
        self.send(&BridgeMessage::Progress {
            key: key.clone(),
            phase,
            frames_done: frames.map(|f| f.0),
            frames_total: frames.map(|f| f.1),
        });
    }

    fn complete(&mut self, key: &JobKey, encoder: &str, bytes: u64, frames: u64) {
        self.send(&BridgeMessage::Completed {
            key: key.clone(),
            encoder: encoder.into(),
            output_bytes: bytes,
            frames,
            substitutions: Vec::new(),
            timings: Some(BridgeTimings {
                load_ms: Some(1),
                held_ms: None,
                warmup_ms: Some(2),
                export_ms: Some(3),
            }),
            applied: None,
            scene: None,
        });
    }

    fn job(&mut self, start: &StartJob) {
        let key = &start.key;
        note(&format!("start {} warmup={}", key.job_id, start.warmup_frames));
        match self.mode.as_str() {
            "no_accept" => return,
            "stale" => {
                for old in [
                    JobKey { attempt: key.attempt + 1, ..key.clone() },
                    JobKey { job_id: "job_other".into(), attempt: key.attempt },
                ] {
                    self.send(&BridgeMessage::Accepted(old.clone()));
                    self.progress(&old, Phase::Rendering, Some((99, 100)));
                    self.complete(&old, "stale-encoder", 1, 100);
                }
            }
            _ => {}
        }
        self.send(&BridgeMessage::Accepted(key.clone()));
        self.progress(key, Phase::Loading, None);
        self.send(&BridgeMessage::Log { level: LogLevel::Info, message: "Loading the replay.".into() });
        if start.hold && !self.hold(key) {
            return;
        }
        std::fs::write(&start.output_path, b"partial").unwrap();
        match self.mode.as_str() {
            "crash" => {
                eprintln!("fatal: simulated crash");
                std::process::exit(134);
            }
            "stall" => return,
            "wait_for_cancel" | "ignore_cancel" => {
                self.progress(key, Phase::Rendering, Some((1, 10)));
                return;
            }
            "silent" => {
                self.progress(key, Phase::Rendering, Some((1, 10)));
                std::thread::sleep(Duration::from_secs(60));
            }
            "fail" => {
                self.send(&BridgeMessage::Failed {
                    key: key.clone(),
                    code: FailureCode::ReplayLoadFailed,
                    message: "Cannot read /srv/secret/replay.zip".into(),
                });
                return;
            }
            "lie" => {
                std::fs::remove_file(&start.output_path).unwrap();
                self.complete(key, &start.encoder, 7, FRAMES);
                return;
            }
            _ => {}
        }
        if self.mode.contains("slow") || self.mode == "spare_crash" {
            // Until the test has done what it wants to do meanwhile.
            self.progress(key, Phase::Rendering, Some((0, FRAMES)));
            while !std::path::Path::new(&start.output_path).with_extension("go").exists() {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        let total = if self.mode == "half_speed" { 2 * FRAMES } else { FRAMES };
        for done in [0, total / 2, total] {
            self.progress(key, Phase::Rendering, Some((done, total)));
        }
        std::fs::write(&start.output_path, b"finished video").unwrap();
        self.progress(key, Phase::Finishing, Some((total, total)));
        match &start.scene {
            Some(scene) => self.staged(start, scene, total),
            None => self.complete(key, &start.encoder, 14, total),
        }
        if self.mode == "exit_after_completion" {
            std::process::exit(0);
        }
    }

    /// Waits for the turn. `false` if the job is over instead.
    fn hold(&mut self, key: &JobKey) -> bool {
        if self.mode == "spare_crash" {
            std::process::exit(134);
        }
        self.send(&BridgeMessage::Held(key.clone()));
        note("held");
        while let Some(message) = self.receive() {
            match message {
                HostMessage::Proceed(turn) => {
                    assert_eq!(turn, *key);
                    note("proceed");
                    return true;
                }
                HostMessage::Cancel(key) => {
                    self.send(&BridgeMessage::Cancelled(key));
                    return false;
                }
                HostMessage::Ping { seq } => self.send(&BridgeMessage::Pong { seq }),
                _ => std::process::exit(0),
            }
        }
        std::process::exit(0);
    }

    /// Behaves like a provider that writes down what it was given.
    fn staged(&mut self, start: &StartJob, scene: &StartScene, frames: u64) {
        std::fs::write(start.files_path.join("scene.json"), serde_json::to_vec(scene).unwrap()).unwrap();
        self.send(&BridgeMessage::Completed {
            key: start.key.clone(),
            encoder: start.encoder.clone(),
            output_bytes: 14,
            frames,
            substitutions: Vec::new(),
            timings: None,
            applied: Some(Applied {
                warmup_frames: start.warmup_frames,
                supersampling: start.supersampling,
                shader_pack: None,
            }),
            scene: Some(SceneReport {
                provider: scene.data.provider.clone(),
                provider_api: scene.data.provider_api,
                mod_id: "staging".into(),
                mod_version: "2.0".into(),
                assets: scene.assets.len() as u32,
                setup_ms: 5,
                blocks: 3,
                textures: 1,
                warnings: vec!["Cannot find /srv/secret/hat.png".into()],
            }),
        });
    }

    fn cancel(&mut self, key: JobKey, output: Option<&StartJob>) {
        if self.mode != "ignore_cancel" {
            if let Some(start) = output {
                std::fs::remove_file(&start.output_path).unwrap();
            }
            self.send(&BridgeMessage::Cancelled(key));
        }
    }
}

/// Appends to a file in the game directory, which the tests read back.
fn note(line: &str) {
    let mut file = std::fs::OpenOptions::new().create(true).append(true).open("fake.log").unwrap();
    writeln!(file, "{line}").unwrap();
}

fn hello(token: &str, mode: &str) -> Vec<u8> {
    let hello = Hello {
        bridge_version: if mode == "old_bridge" { BRIDGE_VERSION + 1 } else { BRIDGE_VERSION },
        token: token.into(),
        versions: Versions {
            minecraft: "26.3".into(),
            loader: "0.19.5".into(),
            flashback: if mode == "old_flashback" { "0.43.5" } else { "0.50.0" }.into(),
            bridge: "0.1.0".into(),
            iris: Some("1.11.7+mc26.3".into()),
            sodium: None,
        },
        encoders: vec![
            EncoderInfo {
                name: "h264_fast".into(),
                codec: frameport_core::profile::VideoCodec::H264,
                hardware: true,
            },
            EncoderInfo {
                name: "libx264".into(),
                codec: frameport_core::profile::VideoCodec::H264,
                hardware: false,
            },
            EncoderInfo {
                name: "prores_ks".into(),
                codec: frameport_core::profile::VideoCodec::Prores,
                hardware: false,
            },
        ],
        max_texture_size: 4096,
        scene_providers: (mode != "no_scenes").then(|| {
            let provider = |name: &str, mod_id: &str, interface| SceneProvider {
                provider: name.into(),
                interface,
                api: vec![1, 2],
                mod_id: mod_id.into(),
                version: "2.0".into(),
            };
            vec![
                provider("com.example.staging", "staging", 1),
                provider("com.example.old", "old", 0),
                provider("com.example.twice", "one", 1),
                provider("com.example.twice", "two", 1),
            ]
        }),
    };
    let mut line = serde_json::to_vec(&hello).unwrap();
    line.push(b'\n');
    line
}

fn main() {
    let property = |name: &str| {
        let prefix = format!("-D{name}=");
        std::env::args().find_map(|a| a.strip_prefix(&prefix).map(str::to_owned))
    };
    let mode = property("fake.mode").unwrap_or_default();
    println!("fake game starting in mode '{mode}'");
    note("launch");
    match mode.as_str() {
        "exit_early" => std::process::exit(1),
        "never_connects" => std::thread::sleep(Duration::from_secs(60)),
        _ => {}
    }
    let path = property("frameport.bridge").expect("connection property");
    let file: ConnectionFile = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    std::fs::remove_file(&path).unwrap();
    let connect = || TcpStream::connect((file.host.as_str(), file.port)).unwrap();

    let _idle = (mode == "wrong_token").then(|| {
        let mut intruder = connect();
        intruder.write_all(&hello(&"0".repeat(64), &mode)).unwrap();
        let answer = intruder.read(&mut [0; 16]);
        note(&format!("intruder read {}", answer.unwrap_or(0)));
        connect()
    });

    let mut writer = connect();
    writer.write_all(&hello(&file.token, &mode)).unwrap();
    let mut bridge = Bridge { reader: BufReader::new(writer.try_clone().unwrap()), writer, mode };
    let mut active: Option<Box<StartJob>> = None;
    while let Some(message) = bridge.receive() {
        match message {
            HostMessage::Start(start) => {
                bridge.job(&start);
                active = Some(start);
            }
            HostMessage::Cancel(key) => bridge.cancel(key, active.as_deref()),
            HostMessage::Ping { seq } => bridge.send(&BridgeMessage::Pong { seq }),
            HostMessage::Shutdown => {
                note("shutdown");
                break;
            }
            HostMessage::Reject { .. } => {
                note("rejected");
                break;
            }
            HostMessage::Welcome { .. } | HostMessage::Proceed(_) => {}
        }
    }
}
