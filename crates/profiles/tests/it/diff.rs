use crate::*;
use frameport_core::{
    peer::{Grant, Permission, RendererInfo},
    profile::{ContentSource, EncoderPolicy, RestartNeed},
};
use frameport_profiles::{
    InstalledContent, WorkerState, check_authorized, diff,
    diff::{InstalledRuntime, restart_need},
    transferable_assets,
};

fn own(id: &str, version: &str) -> InstalledContent {
    let (digest, path) = (Digest::of(id.as_bytes()), PathBuf::new());
    InstalledContent { id: id.into(), version: version.into(), digest, size: 10, path }
}

fn worker(spec: &ProfileSpec) -> WorkerState {
    let runtime = &spec.runtime;
    WorkerState {
        installed: vec![own("flashback", "0.50.0"), own("fabric-api", "0.170.0+26.3")],
        free_bytes: 1 << 30,
        runtime: Some(InstalledRuntime {
            minecraft: [runtime.minecraft.clone()].into(),
            fabric_loader: [runtime.fabric_loader.clone()].into(),
            java_major: [runtime.java_major].into(),
            max_memory_mb: Some(8192),
        }),
        renderers: vec![RendererInfo {
            id: spec.renderer.clone(),
            version: "1".into(),
            available: true,
            problems: vec![],
            encoders: vec!["libx264".into(), "h264_nvenc".into()],
            extensions: Default::default(),
            max_width: 4096,
            max_height: 4096,
            reports_frames: true,
        }],
        ..Default::default()
    }
}

fn codes(report: &frameport_core::profile::DiffReport) -> Vec<ErrorCode> {
    report.problems.iter().map(|p| p.code).collect()
}

#[test]
fn from_empty_to_ready() {
    let world = World::new();
    let revision = revision(world.spec());
    let mut state = worker(&revision.spec);
    let report = diff(&revision, &state);
    assert!(!report.ready);
    // Two mods, the shader, one ZIP pack and three files of the folder pack.
    assert_eq!(report.missing.len(), 7);
    let wanted = transferable_assets(&revision.spec);
    assert_eq!(report.transfer_bytes, wanted.values().sum::<u64>());
    assert_eq!(report.required_bytes, 2 * report.transfer_bytes + 20);
    assert_eq!(report.approvals.iter().map(|a| a.label.as_str()).collect::<Vec<_>>(), ["iris", "sodium"]);
    assert_eq!(report.problems, []);

    // Cached JARs still need approval.
    state.present = wanted.into_keys().collect();
    let report = diff(&revision, &state);
    assert!(report.missing.is_empty() && !report.ready && report.approvals.len() == 2);
    let e = check_authorized(&revision.spec, &state.permissions, &state.authorized).unwrap_err();
    assert_eq!((e.code, e.stage), (ErrorCode::AuthorizationRequired, Stage::Prepare));

    state.authorized = report.approvals;
    assert!(diff(&revision, &state).ready);
    check_authorized(&revision.spec, &state.permissions, &state.authorized).unwrap();

    // So does content that is already active.
    state.active = Some(revision.clone());
    state.authorized.clear();
    let report = diff(&revision, &state);
    assert_eq!((report.ready, report.required_bytes, report.approvals.len()), (false, 0, 2));
}

#[test]
fn permissions_are_separate() {
    let world = World::new();
    let revision = revision(world.spec());
    let state = |permission, grant| {
        let mut state = worker(&revision.spec);
        state.present = revision.spec.assets().into_keys().collect();
        state.permissions.0.insert(Permission::InstallMods, Grant::Allow);
        state.permissions.0.insert(permission, grant);
        state
    };
    assert!(diff(&revision, &state(Permission::InstallMods, Grant::Allow)).ready);
    for (permission, approvals) in [
        (Permission::InstallMods, 2),
        (Permission::SyncShaders, 1),
        (Permission::SyncResourcePacks, 2),
        (Permission::ChangeSettings, 1),
    ] {
        let denied = state(permission, Grant::Deny);
        let report = diff(&revision, &denied);
        assert_eq!(codes(&report), [ErrorCode::PermissionDenied], "{permission:?}");
        let e = check_authorized(&revision.spec, &denied.permissions, &denied.authorized).unwrap_err();
        assert_eq!(e.code, ErrorCode::PermissionDenied);

        let mut asking = state(permission, Grant::Ask);
        let report = diff(&revision, &asking);
        assert_eq!((report.ready, report.approvals.len()), (false, approvals), "{permission:?}");
        asking.authorized = report.approvals;
        assert!(diff(&revision, &asking).ready, "{permission:?}");
    }
}

#[test]
fn worker_provided_content_is_never_transferred() {
    let world = World::new();
    let mut spec = starter(Starter::Preview);
    let mut entry = world.add_mod("flashback", "0.50.0", "");
    entry.asset.source = ContentSource::WorkerProvided { label: "Flashback".into() };
    spec.mods = vec![entry.clone()];
    let revision = revision(spec);
    let mut state = worker(&revision.spec);
    let mut check = |installed: Option<(&str, Digest)>| {
        state.installed = installed
            .into_iter()
            .map(|(version, digest)| InstalledContent {
                id: "flashback".into(),
                version: version.into(),
                digest,
                size: 1,
                path: PathBuf::new(),
            })
            .chain([own("fabric-api", "1")])
            .collect();
        diff(&revision, &state)
    };
    assert!(transferable_assets(&revision.spec).is_empty());
    let report = check(None);
    assert_eq!((codes(&report), report.missing.len()), (vec![ErrorCode::DependencyMissing], 0));

    let report = check(Some(("0.43.5", Digest::of(b"old"))));
    assert_eq!(codes(&report), [ErrorCode::ProfileMismatch]);
    assert_eq!(report.problems[0].required.as_deref(), Some("0.50.0"));
    assert_eq!(report.problems[0].available.as_deref(), Some("0.43.5"));

    let report = check(Some(("0.50.0", Digest::of(b"rebuilt"))));
    assert_eq!((report.ready, report.substitutions.len()), (true, 1));
    let report = check(Some(("0.50.0", entry.asset.digest.clone())));
    assert_eq!((report.ready, report.substitutions.len()), (true, 0));
}

#[test]
fn flashback_is_never_sent_whatever_its_source_says() {
    let world = World::new();
    let mut spec = starter(Starter::Preview);
    let mut entry = world.add_mod("other", "0.50.0", "");
    entry.id = "flashback".into();
    assert!(matches!(entry.asset.source, ContentSource::Local { .. }));
    // Not even through a second entry with the same file.
    let second = ModEntry { id: "renamed".into(), ..entry.clone() };
    spec.mods = vec![entry, second];
    let revision = revision(spec);
    assert!(transferable_assets(&revision.spec).is_empty());
    let mut state = worker(&revision.spec);
    let report = diff(&revision, &state);
    assert_eq!(report.approvals.iter().map(|a| a.label.as_str()).collect::<Vec<_>>(), ["renamed"]);

    state.installed.clear();
    let report = diff(&revision, &state);
    assert_eq!(report.problems[0].code, ErrorCode::DependencyMissing);
    assert!(report.missing.iter().all(|m| !m.label.starts_with("flashback")), "{report:?}");
}

#[test]
fn a_starter_profile_needs_an_installed_flashback() {
    let revision = revision(starter(Starter::Cinematic));
    let mut state = worker(&revision.spec);
    assert!(diff(&revision, &state).ready);

    state.installed[0] = own("flashback", "0.43.6");
    assert!(diff(&revision, &state).ready);

    state.installed = vec![own("flashback", "0.43.5")];
    let report = diff(&revision, &state);
    assert_eq!(codes(&report), [ErrorCode::ProfileMismatch, ErrorCode::DependencyMissing]);
    assert_eq!(report.problems[0].required.as_deref(), Some("0.43.6 to 0.50.0"));
    assert_eq!(report.problems[0].available.as_deref(), Some("0.43.5"));

    // A renderer that is not ready has said so already.
    state.installed.clear();
    state.renderers[0].available = false;
    state.renderers[0].problems =
        vec![Error::new(ErrorCode::DependencyMissing, Stage::Preflight, "No Flashback.")];
    assert_eq!(codes(&diff(&revision, &state)).len(), 1);
}

#[test]
fn incompatible_workers() {
    let mut spec = starter(Starter::Cinematic);
    let good = worker(&spec);
    spec.export.encoder = EncoderPolicy::Exact("h264_qsv".into());
    spec.export.width = 8192;
    spec.runtime.memory_mb = 16_384;
    spec.runtime.minecraft = "26.4".into();
    spec.runtime.java_major = 26;
    let mut state = WorkerState { free_bytes: 20, ..good.clone() };
    let report = diff(&revision(spec.clone()), &state);
    use ErrorCode::*;
    assert_eq!(
        codes(&report),
        [ProfileMismatch, ProfileMismatch, UnsupportedSetting, UnsupportedSetting, UnsupportedSetting]
    );

    state.renderers[0].available = false;
    assert!(codes(&diff(&revision(spec.clone()), &state)).contains(&RendererUnavailable));
    state.renderers.clear();
    assert!(codes(&diff(&revision(spec), &state)).contains(&RendererUnavailable));

    let spec = starter(Starter::Cinematic);
    let mut state = good;
    state.renderers[0].encoders = vec!["h264_nvenc".into()];
    let report = diff(&revision(spec), &state);
    assert_eq!((report.ready, report.substitutions.len()), (true, 1));
    assert!(report.substitutions[0].starts_with("h264_nvenc is used"));
}

#[test]
fn low_disk() {
    let world = World::new();
    let revision = revision(world.spec());
    let state = WorkerState { free_bytes: 10, ..worker(&revision.spec) };
    assert_eq!(codes(&diff(&revision, &state)), [ErrorCode::InsufficientDisk]);
}

#[test]
fn restart_depends_on_what_changed() {
    let world = World::new();
    let base = world.spec();
    let need = |change: &dyn Fn(&mut ProfileSpec)| {
        let mut next = base.clone();
        change(&mut next);
        restart_need(&base, &next)
    };
    assert_eq!(need(&|s| s.export.fps = 30.0), RestartNeed::None);
    assert_eq!(need(&|s| s.name = "other".into()), RestartNeed::None);
    assert_eq!(need(&|s| s.resource_packs.reverse()), RestartNeed::ReloadResources);
    assert_eq!(need(&|s| s.shader.as_mut().unwrap().preset = None), RestartNeed::ReloadResources);
    let set = |s: &mut ProfileSpec, path: &str| s.config_files.insert(path.into(), "a=1".into());
    assert_eq!(need(&|s| drop(set(s, "shaderpacks/x.txt"))), RestartNeed::ReloadResources);
    assert_eq!(need(&|s| drop(set(s, "config/x.toml"))), RestartNeed::RestartClient);
    assert_eq!(need(&|s| s.game.render_distance = Some(9)), RestartNeed::RestartClient);
    assert_eq!(need(&|s| s.mods[1].enabled = false), RestartNeed::RestartClient);
}
