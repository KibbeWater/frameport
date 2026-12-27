use super::*;
use crate::{
    profile_edit::Preset,
    quit::{QuitFlow, Step, Work},
};
use frameport_core::{
    Digest, ErrorCode, Stage,
    api::{ShaderSettings, StopMode, WatchSnapshot},
    event::BatchSummary,
    profile::{AssetRef, ContentSource, PackContent, ShaderSelection},
};
use frameport_ipc::testing::job;

fn event(cursor: u64, body: EventBody) -> Msg {
    Msg::Watch(Update::Event(Event {
        schema_version: 1,
        cursor: Cursor(cursor),
        at: Timestamp::from_unix_millis(cursor as i64 * 1000),
        body,
    }))
}
fn state(id: &str, attempt: u32, state: JobState) -> EventBody {
    EventBody::JobState { batch_id: None, job_id: id.into(), attempt, state }
}
fn failed(id: &str) -> EventBody {
    EventBody::JobFailed { batch_id: None, job_id: id.into(), attempt: 1, error: error() }
}
fn error() -> Error {
    Error::new(ErrorCode::RenderFailed, Stage::Render, "The renderer stopped.")
}
fn online(jobs: Vec<Job>) -> AppModel {
    let mut model = AppModel::default();
    let effects = model.apply(Msg::Watch(Update::Snapshot(WatchSnapshot { cursor: Cursor(10), jobs })));
    assert_eq!(effects.len(), Topic::ALL.len());
    model
}
fn reply(op: Op, request: Request, reply: Reply) -> Msg {
    Msg::Reply { op, request, result: Ok(reply) }
}
fn methods(effects: &[Effect]) -> Vec<String> {
    let method = |e: &Effect| match e {
        Effect::Edit(Change::Settings(_)) => "edit settings".into(),
        Effect::Edit(Change::Profile(name, _)) => format!("edit {name}"),
        Effect::Call(_, request) => serde_json::to_value(request).unwrap()["method"].as_str().unwrap().into(),
        Effect::Notify(notice) => format!("notify {}", notice.title),
        Effect::Remember => "remember".into(),
    };
    effects.iter().map(method).collect()
}

#[test]
fn a_snapshot_replaces_everything_and_events_move_a_job_along() {
    let mut model = online(vec![job("old", JobState::Rendering)]);
    model.apply(Msg::Watch(Update::Snapshot(WatchSnapshot {
        cursor: Cursor(10),
        jobs: vec![job("a", JobState::Queued)],
    })));
    assert_eq!(model.jobs.len(), 1);

    assert!(model.apply(event(11, state("a", 1, JobState::Transferring))).is_empty());
    let progress = Progress { bytes_sent: 5, bytes_to_send: 10, ..Progress::default() };
    model.apply(event(
        11,
        EventBody::JobProgress {
            batch_id: None,
            job_id: "a".into(),
            attempt: 1,
            state: JobState::Transferring,
            progress: progress.clone(),
        },
    ));
    let a = model.job(&"a".into()).unwrap();
    assert_eq!((a.state, &a.progress), (JobState::Transferring, &progress));
    assert_eq!(a.started_at, Some(Timestamp::from_unix_millis(11_000)));

    let artifacts =
        Artifacts { video: "a.mp4".into(), report: "a.json".into(), log: None, files: Vec::new() };
    let done = EventBody::JobCompleted {
        batch_id: None,
        job_id: "a".into(),
        attempt: 1,
        artifacts: artifacts.clone(),
    };
    assert_eq!(methods(&model.apply(event(12, done))), ["status"]);
    let a = model.job(&"a".into()).unwrap();
    assert_eq!((a.state, a.artifacts.as_ref()), (JobState::Completed, Some(&artifacts)));
    assert_eq!(a.finished_at, Some(Timestamp::from_unix_millis(12_000)));
}

#[test]
fn progress_of_another_attempt_or_stage_is_ignored() {
    let mut model = online(vec![job("a", JobState::Rendering)]);
    for (attempt, state) in [(2, JobState::Rendering), (1, JobState::Transferring)] {
        let progress = Progress { frames_done: Some(1), ..Progress::default() };
        model.apply(event(
            11,
            EventBody::JobProgress { batch_id: None, job_id: "a".into(), attempt, state, progress },
        ));
    }
    assert_eq!(model.job(&"a".into()).unwrap().progress, Progress::default());
}

#[test]
fn an_unknown_job_is_fetched_once_known_and_older_news_loses() {
    let mut model = online(vec![]);
    let effects = model.apply(event(11, state("new", 1, JobState::Queued)));
    assert_eq!(methods(&effects), ["jobs.get", "status"]);

    let request = || Request::JobsGet { job_id: "new".into() };
    let mut newer = job("new", JobState::Rendering);
    newer.cursor = Cursor(13);
    model.apply(reply(Op::LoadJob("new".into()), request(), Reply::Job(Box::new(newer))));
    // The event was sent before the reply and arrives after it.
    model.apply(event(12, state("new", 1, JobState::Transferring)));
    let mut stale = job("new", JobState::Queued);
    stale.cursor = Cursor(11);
    model.apply(reply(Op::LoadJob("new".into()), request(), Reply::Job(Box::new(stale))));
    assert_eq!(model.job(&"new".into()).unwrap().state, JobState::Rendering);
}

#[test]
fn a_retry_starts_clean_and_clears_the_attention_state() {
    let mut model = online(vec![job("a", JobState::Rendering)]);
    assert_eq!(model.overall(), OverallState::Active);
    let effects = model.apply(event(11, failed("a")));
    assert_eq!(methods(&effects), ["status", "notify Shot failed"]);
    assert_eq!(model.overall(), OverallState::Attention);
    model.logs.insert("a".into(), vec![]);

    model.apply(event(12, state("a", 2, JobState::Queued)));
    let a = model.job(&"a".into()).unwrap();
    assert_eq!((a.attempt, &a.error, &a.finished_at), (2, &None, &None));
    assert!(model.logs.is_empty());
    assert_eq!(model.overall(), OverallState::Ready);
}

#[test]
fn a_finished_batch_reports_every_outcome() {
    let mut model = online(vec![]);
    let summary = BatchSummary {
        total: 4,
        completed: vec!["a".into(), "b".into()],
        failed: vec!["c".into()],
        cancelled: vec!["d".into()],
    };
    let effects = model.apply(event(11, EventBody::BatchFinished { batch_id: "batch_1".into(), summary }));
    let [Effect::Notify(notice)] = &effects[..] else { panic!("{effects:?}") };
    assert_eq!(notice.body, "2 of 4 shots are ready, 1 failed, 1 cancelled.");
}

#[test]
fn losing_the_service_is_offline_until_the_watch_is_back() {
    let mut model = online(vec![job("a", JobState::Rendering)]);
    model.pairing = Some(PairingSession {
        code: "1".into(),
        expires_at: Timestamp::from_unix_millis(0),
        addresses: vec![],
    });
    model.apply(Msg::Watch(Update::Disconnected(error())));
    assert_eq!(model.overall(), OverallState::Offline);
    assert!(model.pairing.is_none());
    // The last confirmed state stays visible.
    assert_eq!(model.jobs.len(), 1);
    let effects = model.apply(Msg::Watch(Update::Reconnected));
    assert_eq!(effects.len(), Topic::ALL.len());
    assert_eq!(model.overall(), OverallState::Active);

    model.apply(Msg::WatchFailed(error()));
    assert!(matches!(model.connection, Connection::Offline { final_: true, .. }));
}

#[test]
fn failures_stay_with_the_action_that_caused_them() {
    let mut model = online(vec![job("a", JobState::Rendering)]);
    let op = Op::Cancel("a".into());
    model.begin(op.clone());
    assert!(model.is_busy(&op));
    let request = Request::JobsCancel { job_id: "a".into() };
    model.apply(Msg::Reply { op: op.clone(), request: request.clone(), result: Err(error()) });
    assert_eq!(model.failure(&op), Some(&error()));
    assert_eq!(model.failure(&Op::Pause), None);
    let cancelling = job("a", JobState::Cancelling);
    model.apply(reply(op.clone(), request, Reply::Job(Box::new(cancelling))));
    assert_eq!(model.op(&op), None);
}

#[test]
fn a_refused_settings_change_is_read_back() {
    let mut model = online(vec![]);
    model.settings = Some(Settings::default());
    let effect = model.edit_settings(Edit::new(|s: &mut Settings| s.device_name = "edited".into()));
    assert_eq!(methods(&effect.into_iter().collect::<Vec<_>>()), ["edit settings"]);
    assert_eq!(model.settings.as_ref().unwrap().device_name, "edited");
    let effects = model.apply(Msg::SettingsEdited(Err(error())));
    assert_eq!(methods(&effects), ["settings.get"]);
    model.apply(reply(Op::Load(Topic::Settings), Request::SettingsGet, Reply::Settings(Box::default())));
    assert_eq!(model.settings, Some(Settings::default()));
    assert!(model.failure(&Op::SaveSettings).is_some());
}

#[test]
fn a_new_device_ends_the_pairing_code() {
    let mut model = online(vec![]);
    let session = PairingSession {
        code: "12-34".into(),
        expires_at: Timestamp::from_unix_millis(0),
        addresses: vec![],
    };
    model.apply(reply(Op::PairShow, Request::DevicesPairListen, Reply::Pairing(session)));
    let effects =
        model.apply(event(11, EventBody::WorkerConnection { peer_id: "peer_1".into(), connected: true }));
    assert!(methods(&effects).contains(&"devices.list".to_owned()));
    let device = crate::demo::devices().remove(0);
    model.apply(reply(Op::Load(Topic::Devices), Request::DevicesList, Reply::Devices(vec![device.clone()])));
    assert_eq!((model.pairing, model.paired), (None, Some(device.id)));
}

#[test]
fn a_known_device_that_pairs_again_ends_the_pairing_code() {
    let device = crate::demo::devices().remove(0);
    let mut model = online(vec![]);
    model.devices = vec![device.clone()];
    model.pairing = Some(PairingSession {
        code: "12-34".into(),
        expires_at: Timestamp::from_unix_millis(0),
        addresses: vec![],
    });
    let paired = EventBody::DevicePaired { peer_id: device.id.clone(), name: device.name };
    let effects = model.apply(event(11, paired));
    assert_eq!((&model.pairing, &model.paired), (&None, &Some(device.id)));
    assert!(methods(&effects).contains(&"devices.list".to_owned()));
}

#[test]
fn an_import_from_the_library_saves_the_chosen_profile() {
    let mut model = online(vec![]);
    let spec = Preset::Preview.spec("draft".into());
    model.profiles.push(ProfileRevision {
        profile_id: "prof_1".into(),
        number: 1,
        digest: spec.digest(),
        created_at: Timestamp::from_unix_millis(0),
        spec,
    });
    let asset = AssetRef {
        digest: Digest::of(b"x"),
        size: 1,
        filename: "x.zip".into(),
        source: ContentSource::Local { label: "x.zip".into() },
    };
    let import = ImportResult::Pack {
        content: PackContent::Zip { asset },
        options: vec![],
        presets: vec![],
        warnings: vec![],
    };
    let request = Request::AssetsImport { path: "x.zip".into(), kind: ImportKind::Shader };
    let effects =
        model.apply(reply(Op::Import(Some("draft".into())), request, Reply::Import(Box::new(import))));
    assert_eq!(methods(&effects), ["cache.info", "edit draft", "remember"]);
    assert!(model.profile("draft").unwrap().spec.shader.is_some());
    assert_eq!(model.shader_controls.len(), 1);
}

#[test]
fn a_new_revision_drops_reports_about_the_old_one() {
    let mut model = online(vec![]);
    let request = Request::ProfilesDiff { profile: "draft".into(), worker: "pc".into() };
    model.apply(reply(Op::Diff, request, Reply::Diff(DiffReport::default())));
    assert_eq!(model.diffs.len(), 1);
    let spec = Preset::Preview.spec("draft".into());
    let revision = ProfileRevision {
        profile_id: "prof_1".into(),
        number: 2,
        digest: spec.digest(),
        created_at: Timestamp::from_unix_millis(0),
        spec: spec.clone(),
    };
    let request = Request::ProfilesSave { spec: Box::new(spec) };
    model.apply(reply(Op::SaveProfile, request, Reply::Profile(Box::new(revision))));
    assert!(model.diffs.is_empty());
}

#[test]
fn replies_are_decoded_by_their_request() {
    let logs = serde_json::json!([{ "attempt": 1, "text": "ok", "truncated": false }]);
    let request = Request::JobsLogs { job_id: "a".into(), attempt: None };
    assert!(matches!(Reply::decode(&request, logs.clone()), Ok(Reply::Logs(l)) if l.len() == 1));
    let error = Reply::decode(&Request::Status, logs).unwrap_err();
    assert_eq!(error.code, ErrorCode::ProtocolMismatch);
    let stop = Request::ServiceStop { mode: StopMode::Drain };
    assert!(matches!(Reply::decode(&stop, serde_json::json!({})), Ok(Reply::Done)));
}

#[test]
fn a_late_reply_does_not_undo_a_newer_edit() {
    let mut model = online(vec![]);
    let settings = |name: &str, retries| Settings {
        device_name: name.into(),
        max_retries: retries,
        ..Settings::default()
    };
    let rename = |name: &'static str| Edit::new(move |s: &mut Settings| s.device_name = name.into());
    model.settings = Some(settings("old", 1));
    assert!(model.edit_settings(rename("first")).is_some());
    assert!(model.edit_settings(rename("second")).is_some());
    assert!(model.edit_settings(rename("second")).is_none());
    // Someone else changed the retries, which shows up at once.
    model.apply(Msg::SettingsEdited(Ok(Box::new(settings("first", 5)))));
    assert_eq!(model.settings, Some(settings("second", 5)));
    assert!(model.is_busy(&Op::SaveSettings));
    let loaded = Reply::Settings(Box::new(settings("first", 5)));
    model.apply(reply(Op::Load(Topic::Settings), Request::SettingsGet, loaded));
    assert_eq!(model.settings, Some(settings("second", 5)));
    model.apply(Msg::SettingsEdited(Ok(Box::new(settings("second", 5)))));
    assert_eq!((model.settings.clone(), model.op(&Op::SaveSettings)), (Some(settings("second", 5)), None));

    let revision = |memory, java| {
        let mut spec = Preset::Preview.spec("draft".into());
        (spec.runtime.memory_mb, spec.runtime.java_major) = (memory, java);
        ProfileRevision {
            profile_id: "prof_1".into(),
            number: memory,
            digest: spec.digest(),
            created_at: Timestamp::from_unix_millis(0),
            spec,
        }
    };
    let grow = |memory| Edit::new(move |s: &mut ProfileSpec| s.runtime.memory_mb = memory);
    model.profiles.push(revision(1, 21));
    assert!(model.edit_profile("draft", grow(2)).is_some());
    assert!(model.edit_profile("draft", grow(3)).is_some());
    assert!(model.edit_profile("draft", grow(3)).is_none());
    model.apply(Msg::ProfileEdited(Ok(Box::new(revision(2, 25)))));
    assert_eq!(model.profile("draft").unwrap().spec, revision(3, 25).spec);
    model.apply(Msg::ProfileEdited(Ok(Box::new(revision(3, 25)))));
    assert_eq!(model.profile("draft").unwrap().number, 3);
}

#[test]
fn a_downloaded_update_is_announced_once() {
    let offer = Offer { version: "1.2.0".into(), size: 1, notes: None, hold: None };
    let mut model = AppModel::default();
    let mut update = |state| model.apply(Msg::Update { state, last_check: None });

    assert!(update(UpdateState::Available(offer.clone())).is_empty());
    let effects = update(UpdateState::Ready(offer.clone()));
    assert!(
        matches!(&effects[..], [Effect::Notify(n)] if n.tag == UPDATE_NOTICE && n.title.contains("1.2.0"))
    );
    assert!(update(UpdateState::Ready(offer)).is_empty());
}

#[test]
fn work_for_another_computer_is_shown_and_asked_about() {
    let mut model = online(vec![]);
    let status = serde_json::json!({
        "app_version": "1.0.0", "api_version": 1, "state": "ready",
        "roles": {"controller": false, "worker": true}, "queue_paused": false, "queued": 0,
        "active": [], "pending_approvals": 0, "cursor": "evt_10", "problems": []
    });
    let status = serde_json::from_value(status).unwrap();
    model.apply(reply(Op::Load(Topic::Status), Request::Status, Reply::Status(status)));
    assert_eq!(model.overall(), OverallState::Ready);
    let effects = model.apply(event(11, EventBody::HostedChanged { hosted: 1 }));
    assert_eq!(methods(&effects), ["status"]);
    assert_eq!((model.hosted(), model.overall()), (1, OverallState::Active));
    let asked = QuitFlow::default().request(true, Work::of(&model));
    assert!(matches!(asked, Step::Ask(_)));
}

#[test]
fn a_patcher_mod_makes_the_app_read_the_pack_again() {
    let mut model = online(vec![]);
    let source = ContentSource::Local { label: "x".into() };
    let asset = |name: &str| AssetRef {
        digest: Digest::of(name.as_bytes()),
        size: 1,
        filename: name.into(),
        source: source.clone(),
    };
    let mut spec = Preset::Preview.spec("draft".into());
    spec.shader = Some(ShaderSelection {
        enabled: true,
        content: PackContent::Zip { asset: asset("ComplementaryReimagined.zip") },
        preset: Some("EXTREME".into()),
        options: [("OLD".into(), "1".into())].into(),
    });
    let revision = |spec: &ProfileSpec| ProfileRevision {
        profile_id: "prof_1".into(),
        number: 1,
        digest: spec.digest(),
        created_at: Timestamp::from_unix_millis(0),
        spec: spec.clone(),
    };
    let load = |spec: &ProfileSpec| {
        reply(Op::Load(Topic::Profiles), Request::ProfilesList, Reply::Profiles(vec![revision(spec)]))
    };
    let answer = |op: Op, spec: &ProfileSpec, settings: Option<ShaderSettings>| {
        let request = Request::ProfilesShader { spec: Box::new(spec.clone()), settings: None };
        reply(op, request, Reply::Shader(Box::new(ShaderReport { settings, ..Default::default() })))
    };
    assert_eq!(methods(&model.apply(load(&spec))), ["profiles.shader"]);
    let key = |spec: &ProfileSpec| Op::Shader(profile_edit::shader_key(spec).unwrap());
    model.begin(key(&spec));
    // It is asked once, also if it fails.
    assert!(model.apply(load(&spec)).is_empty());
    assert_eq!(methods(&model.apply(answer(key(&spec), &spec, None))), ["remember"]);
    assert!(model.apply(load(&spec)).is_empty());

    let plain = key(&spec);
    spec.mods.push(ModEntry {
        id: profile_edit::EUPHORIA_ID.into(),
        version: "1".into(),
        enabled: true,
        asset: asset("patcher.jar"),
    });
    assert_ne!(key(&spec), plain);
    assert_eq!(methods(&model.apply(load(&spec))), ["profiles.shader"]);

    // The values of the file replace the preset and the old options.
    let found =
        ShaderSettings { values: [("AURORA".into(), "2".into())].into(), unknown: vec!["GONE".into()] };
    let effects = model.apply(answer(Op::ShaderSettings("draft".into()), &spec, Some(found)));
    assert_eq!(methods(&effects), ["remember", "edit draft"]);
    let shader = model.profile("draft").unwrap().spec.shader.clone().unwrap();
    assert_eq!((shader.preset, shader.options), (None, [("AURORA".into(), "2".into())].into()));
    assert_eq!(model.unused_settings, Some(("draft".into(), vec!["GONE".into()])));

    // An import of another pack knows nothing about the options of the mod.
    let import = ImportResult::Pack {
        content: PackContent::Zip { asset: asset("ComplementaryUnbound.zip") },
        options: vec![],
        presets: vec![],
        warnings: vec![],
    };
    let request = Request::AssetsImport { path: "x.zip".into(), kind: ImportKind::Shader };
    model.apply(reply(Op::Import(Some("draft".into())), request, Reply::Import(Box::new(import))));
    assert_eq!(model.profile("draft").unwrap().spec.shader.as_ref().unwrap().options.len(), 1);
}
