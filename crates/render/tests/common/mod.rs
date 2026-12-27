use frameport_core::{
    Digest, Timestamp,
    job::{InputRef, JobOffer},
    manifest::ShotManifest,
    profile::{ExportDefaults, ProfileRevision, ProfileSpec, RuntimeSpec},
};
use std::collections::BTreeMap;

pub fn revision(minecraft: &str) -> ProfileRevision {
    let spec = ProfileSpec {
        schema_version: 1,
        name: "cinematic".into(),
        renderer: "any".into(),
        runtime: RuntimeSpec {
            minecraft: minecraft.into(),
            fabric_loader: "0.19.5".into(),
            java_major: 25,
            memory_mb: 4096,
        },
        mods: vec![mod_entry("flashback", "0.43.6"), mod_entry("iris", "1.11.7")],
        shader: None,
        resource_packs: Vec::new(),
        game: Default::default(),
        export: ExportDefaults::cinematic(),
        config_files: BTreeMap::new(),
    };
    ProfileRevision {
        profile_id: "prof_test".into(),
        number: 1,
        digest: spec.digest(),
        created_at: Timestamp::from_unix_millis(0),
        spec,
    }
}

fn mod_entry(id: &str, version: &str) -> frameport_core::profile::ModEntry {
    serde_json::from_value(serde_json::json!({
        "id": id, "version": version, "enabled": true,
        "asset": {
            "digest": Digest::of(id.as_bytes()), "size": 1, "filename": format!("{id}.jar"),
            "source": {"kind": "worker_provided", "label": id}
        }
    }))
    .unwrap()
}

pub fn offer(job: &str, replay: &[u8]) -> JobOffer {
    let manifest = ShotManifest::parse(
        r#"{
          "schema_version": 1, "external_id": "shot", "renderer": "any", "profile": "cinematic",
          "inputs": {"replay": "replay.zip", "editor_state": "camera.json"},
          "settings": {"width": 1080, "height": 1920, "fps": 60, "start_tick": 40, "end_tick": 60, "audio": true},
          "output": {"filename": "shot.mp4", "format": "mp4"}
        }"#,
    )
    .unwrap();
    let input = |bytes: &[u8], name: &str| InputRef {
        digest: Digest::of(bytes),
        size: bytes.len() as u64,
        filename: name.into(),
    };
    JobOffer {
        job_id: job.into(),
        attempt: 1,
        manifest,
        profile_revision: Digest::of(b"revision"),
        inputs: BTreeMap::from([
            ("replay".into(), input(replay, "replay.zip")),
            ("editor_state".into(), input(b"{}", "camera.json")),
        ]),
        input_digest: Digest::of(b"input"),
    }
}
