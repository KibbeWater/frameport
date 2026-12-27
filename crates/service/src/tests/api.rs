use super::*;
use crate::NotStarted;
use frameport_core::{
    api::{
        Capabilities, ImportKind, ImportResult, OverallState, ShaderReport, Status, SupportBundle,
        WorkerEntry,
    },
    manifest::ValidationReport,
    profile::{DiffReport, ShaderSelection},
};

#[tokio::test]
async fn validation_reports_without_changing_anything() {
    let desk = Device::new().await;
    let validate = |shot: SubmitShot| Request::Validate(Box::new(shot));
    let good: ValidationReport = desk.call(validate(desk.request(shot("a")))).await;
    assert!(good.valid, "{:?}", good.errors);
    assert_eq!(good.transfer_bytes, Some("synthetic replay{}".len() as u64));

    let mut bad = shot("a");
    bad.profile = "Unknown".into();
    bad.inputs.replay = "nowhere.zip".into();
    bad.settings.width = 20_000;
    let report: ValidationReport = desk.call(validate(desk.request(bad))).await;
    let codes: Vec<_> = report.errors.iter().map(|e| e.code).collect();
    assert!(!report.valid);
    assert!(codes.contains(&ErrorCode::InputMissing) && codes.contains(&ErrorCode::NotFound), "{codes:?}");
    assert!(!desk.renders().exists());
    assert_eq!(desk.store().objects.info().unwrap().objects, 0);
}

#[tokio::test]
async fn validation_looks_for_what_a_scene_needs() {
    let desk = Device::new().await;
    let spec = ProfileSpec { name: "Staged".into(), ..starter(Starter::Preview) };
    let _: ProfileRevision = desk.call(Request::ProfilesSave { spec: Box::new(spec) }).await;
    std::fs::write(desk.files().join("cast.tsv"), b"a line").unwrap();
    let mut staged = shot("a");
    (staged.renderer, staged.profile) = (RENDERER_FLASHBACK.into(), "Staged".into());
    let scene = json!({
        "version": 1, "required": true, "assets": {"cast": "cast.tsv"},
        "data": {"provider": "com.example.staging", "provider_api": 1}
    });
    staged.extensions.insert("dev.frameport.scene".into(), serde_json::from_value(scene).unwrap());
    let messages = async |shot: ShotManifest| {
        let request = SubmitShot { worker: None, ..desk.request(shot) };
        let report: ValidationReport = desk.call(Request::Validate(Box::new(request))).await;
        report.errors.into_iter().map(|e| e.message).collect::<Vec<_>>().join(" ")
    };
    let missing = messages(staged.clone()).await;
    assert!(missing.contains("offers the scene provider 'com.example.staging'"), "{missing}");

    let scene = staged.extensions.get_mut("dev.frameport.scene").unwrap();
    scene.assets.insert("Bad Name".into(), "cast.tsv".into());
    let bad = messages(staged.clone()).await;
    assert!(bad.contains("cannot name a scene asset"), "{bad}");
    let large = std::fs::File::create(desk.files().join("large.bin")).unwrap();
    large.set_len((64 << 20) + 1).unwrap();
    let assets = [("large".to_owned(), "large.bin".to_owned())].into();
    staged.extensions.get_mut("dev.frameport.scene").unwrap().assets = assets;
    let too_large = messages(staged).await;
    assert!(too_large.contains("'large' is larger than 64 MiB"), "{too_large}");
}

#[tokio::test]
async fn status_and_capabilities_describe_the_service() {
    let desk = Device::new().await;
    let status: Status = desk.call(Request::Status).await;
    assert_eq!((status.state, status.queued, status.problems.len()), (OverallState::Ready, 0, 0));
    let job = desk.submit(endless("a")).await;
    desk.reaches(&job.id, JobState::Rendering).await;
    let status: Status = desk.call(Request::Status).await;
    assert_eq!((status.state, status.active), (OverallState::Active, vec![job.id.clone()]));
    let capabilities: Capabilities = desk.call(Request::Capabilities).await;
    assert_eq!(capabilities.profiles, [PROFILE]);
    let workers: Vec<WorkerEntry> = desk.call(Request::WorkersList).await;
    assert!(workers.len() == 1 && workers[0].connected && workers[0].name == "local");
    let diff = Request::ProfilesSync { profile: PROFILE.into(), worker: "local".into() };
    let diff: DiffReport = desk.call(diff).await;
    assert!(diff.problems.is_empty() && diff.approvals.is_empty());
}

#[tokio::test]
async fn shader_reports_need_a_pack_and_a_readable_file() {
    let desk = Device::new().await;
    let ProfileRevision { mut spec, .. } = desk.call(Request::ProfilesGet { profile: PROFILE.into() }).await;
    let ask = |spec: &ProfileSpec, settings: Option<PathBuf>| {
        let settings = settings.map(|p| p.to_str().unwrap().to_owned());
        desk.try_call::<ShaderReport>(Request::ProfilesShader { spec: Box::new(spec.clone()), settings })
    };
    assert_eq!(ask(&spec, None).await.unwrap_err().code, ErrorCode::InvalidInput);

    let pack = desk.files().join("pack");
    std::fs::create_dir_all(pack.join("shaders")).unwrap();
    std::fs::write(pack.join("shaders/shaders.properties"), "screen = BLOOM\n").unwrap();
    std::fs::write(pack.join("shaders/final.fsh"), "#define BLOOM 1 // [0 1 2]\n").unwrap();
    let path = pack.to_str().unwrap().to_owned();
    let import: ImportResult = desk.call(Request::AssetsImport { path, kind: ImportKind::Shader }).await;
    let ImportResult::Pack { content, options, .. } = import else { panic!("not a pack") };
    spec.shader = Some(ShaderSelection { enabled: true, content, preset: None, options: Default::default() });
    let settings = desk.files().join("pack.txt");
    std::fs::write(&settings, "BLOOM=2\nOTHER=1\n").unwrap();
    let report = ask(&spec, Some(settings)).await.unwrap();
    assert_eq!((report.pack.as_str(), report.options, report.patched_by), ("pack", options, None));
    let found = report.settings.unwrap();
    assert_eq!(found.values, [("BLOOM".to_owned(), "2".to_owned())].into());
    assert_eq!(found.unknown.len(), 1);
    for bad in [PathBuf::from("pack.txt"), desk.files().join("nowhere.txt")] {
        assert!(ask(&spec, Some(bad)).await.is_err());
    }
}

#[tokio::test]
async fn a_directory_has_one_service() {
    let desk = Device::new().await;
    let layout = Layout::at(desk.dir.path().join("home")).unwrap();
    let Err(NotStarted::Failed(error)) = Service::start(layout, options()).await else { panic!() };
    assert_eq!(error.code, ErrorCode::InvalidState);
}

#[tokio::test]
async fn a_new_version_only_takes_over_if_nobody_stops_the_service() {
    for stop in [None, Some(StopMode::Drain), Some(StopMode::Now)] {
        let desk = Device::new().await;
        desk.service.stopper().hand_over();
        if let Some(mode) = stop {
            desk.service.stopper().request(mode);
        }
        assert_eq!(soon(desk.service.wait()).await, stop.is_none());
    }
}

#[tokio::test]
async fn a_drain_finishes_the_current_shot_only() {
    let desk = Device::new().await;
    let batch =
        desk.submit_batch("pack", vec![simulated("a", json!({"delay_ms_per_frame": 20})), shot("b")]).await;
    desk.reaches(&batch.jobs[0].id, JobState::Rendering).await;
    let _: Empty = desk.call(Request::ServiceStop { mode: StopMode::Drain }).await;
    let Device { dir, options, service, client } = desk;
    soon(service.wait()).await;
    drop(client);
    let store = Store::open(&dir.path().join("home")).unwrap();
    assert_eq!(store.db.job(&batch.jobs[0].id).unwrap().state, JobState::Completed);
    assert!(!store.db.job(&batch.jobs[1].id).unwrap().state.is_terminal());
    drop(store);
    let desk = Device::open(dir, options).await;
    desk.completes(&batch.jobs[1].id).await;
}

#[tokio::test]
async fn settings_are_checked_and_kept() {
    let desk = Device::new().await;
    let mut wrong = settings(" ");
    assert!(desk.try_call::<Settings>(Request::SettingsSet(Box::new(wrong.clone()))).await.is_err());
    wrong.device_name = "Desk".into();
    wrong.max_retries = 0;
    let _: Settings = desk.call(Request::SettingsSet(Box::new(wrong.clone()))).await;
    let job = desk.submit(simulated("a", json!({"crash": true}))).await;
    desk.fails(&job.id).await;
    assert_eq!(desk.job(&job.id).await.attempt, 1);
    let desk = desk.restart(StopMode::Now).await;
    assert_eq!(desk.call::<Settings>(Request::SettingsGet).await, wrong);
}

#[tokio::test]
async fn the_cache_shrinks_to_its_limit_but_keeps_open_inputs() {
    let desk = Device::new().await;
    let done = desk.submit(shot("a")).await;
    desk.completes(&done.id).await;
    std::fs::write(desk.files().join("replay.zip"), b"another synthetic replay").unwrap();
    let open = desk.submit(endless("b")).await;
    desk.reaches(&open.id, JobState::Rendering).await;
    let mut small = settings("Desk");
    small.cache_limit_bytes = 0;
    let _: Settings = desk.call(Request::SettingsSet(Box::new(small))).await;
    let objects = &desk.store().objects;
    let has =
        |bytes: &[u8]| objects.contains(&frameport_core::Digest::of(bytes), bytes.len() as u64).unwrap();
    assert!(!has(b"synthetic replay"));
    assert!(has(b"another synthetic replay"));
}

#[tokio::test]
async fn the_default_device_name_does_not_hide_technical_names() {
    let desk = Device::with(settings(&Settings::default().device_name)).await;
    let bundle: SupportBundle = desk.call(Request::SupportPreview).await;
    assert!(bundle.text.contains("Renderer frameport.simulated"), "{}", bundle.text);
}

#[tokio::test]
async fn the_support_bundle_has_no_private_data() {
    let desk = Device::with(settings("Secret Desk")).await;
    let job = desk.submit(simulated("classified", json!({"crash": true}))).await;
    desk.fails(&job.id).await;
    let bundle: SupportBundle = desk.call(Request::SupportPreview).await;
    assert!(bundle.text.contains("RendererCrashed") && bundle.text.contains(job.id.as_str()));
    let home = desk.dir.path().to_str().unwrap();
    for private in ["Secret Desk", "classified", home] {
        assert!(!bundle.text.contains(private), "{}", bundle.text);
    }
}
