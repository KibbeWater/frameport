use super::*;
use crate::NotStarted;
use frameport_core::{
    api::{Capabilities, OverallState, Status, SupportBundle, WorkerEntry},
    manifest::ValidationReport,
    profile::DiffReport,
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
async fn a_directory_has_one_service() {
    let desk = Device::new().await;
    let layout = Layout::at(desk.dir.path().join("home")).unwrap();
    let Err(NotStarted::Failed(error)) = Service::start(layout, options()).await else { panic!() };
    assert_eq!(error.code, ErrorCode::InvalidState);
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
