use crate::*;
use frameport_core::{
    RENDERER_SIMULATED, manifest::ValidationReport, profile::ContentSource, scene::SceneData,
};
use frameport_profiles::{Facts, check_scene, presets::default_runtime, validate};

fn check(world: &World, spec: &ProfileSpec) -> ValidationReport {
    validate(spec, &Facts::load(spec, &world.store, &Limits::default()).unwrap())
}

fn messages(report: &ValidationReport) -> Vec<&str> {
    report.errors.iter().map(|e| e.message.as_str()).collect()
}

#[test]
fn starters_are_valid_and_match_the_plan() {
    for (kind, size, fps) in [(Starter::Preview, (540, 960), 15.0), (Starter::Cinematic, (1080, 1920), 60.0)]
    {
        let spec = starter(kind);
        let report = validate(&spec, &Facts::default());
        assert!(report.valid, "{report:?}");
        assert_eq!(((spec.export.width, spec.export.height), spec.export.fps), (size, fps));
    }
}

#[test]
fn a_complete_profile_is_valid() {
    let world = World::new();
    let report = check(&world, &world.spec());
    assert!(report.valid, "{report:?}");
}

#[test]
fn names_ranges_and_paths() {
    let mut spec = starter(Starter::Preview);
    for bad in ["", " x", "a/b", "x.", "prof_abc", &"x".repeat(65), "a\nb"] {
        spec.name = bad.into();
        assert!(!validate(&spec, &Facts::default()).valid, "{bad:?}");
    }
    spec.name = "Café 2.0 final".into();
    assert!(validate(&spec, &Facts::default()).valid);

    spec.schema_version = 2;
    spec.runtime.minecraft = "25w41a".into();
    spec.runtime.fabric_loader = "latest".into();
    spec.runtime.memory_mb = 10;
    spec.game.render_distance = Some(64);
    spec.game.entity_distance = Some(f64::NAN);
    spec.game.graphics = Some("ultra".into());
    spec.export.width = 541;
    spec.export.fps = 0.0;
    assert_eq!(validate(&spec, &Facts::default()).errors.len(), 9);

    let mut spec = starter(Starter::Preview);
    let text = String::new;
    spec.config_files = [
        ("config/ok/mod.toml".to_owned(), text()),
        ("shaderpacks/Demo.zip.txt".to_owned(), text()),
        ("options.txt".to_owned(), text()),
        ("config/../mods/a.json".to_owned(), text()),
        ("config/run.sh".to_owned(), text()),
        ("shaderpacks/a/b.txt".to_owned(), text()),
        ("mods/evil.jar".to_owned(), text()),
        ("config/fabric_loader_dependencies.json".to_owned(), text()),
        ("config/OK/mod.toml".to_owned(), text()),
        ("shaderpacks/Café.zip.txt".to_owned(), text()),
    ]
    .into();
    assert_eq!(validate(&spec, &Facts::default()).errors.len(), 7);

    // macOS opens these as the plain name.
    for alias in ["config/fabric_loader_dependencie\u{17f}.json", "config/\u{fb01}le.json"] {
        spec.config_files = [(alias.to_owned(), text())].into();
        let report = validate(&spec, &Facts::default());
        assert_eq!(report.errors.first().map(|e| e.code), Some(ErrorCode::UnsafePath), "{alias}");
    }
}

#[test]
fn dependencies() {
    let world = World::new();
    let mut spec = starter(Starter::Preview);
    spec.renderer = RENDERER_SIMULATED.into();
    spec.runtime = default_runtime();
    spec.mods = vec![
        world.add_mod(
            "top",
            "1.0",
            r#","depends":{"lib":["^1.0","^3.0"],"fabricloader":">=0.19","java":">=25","mixinextras":"*",
                "alias":"*","minecraft":">=26.3- <26.4"}"#,
        ),
        world.add_mod("lib", "3.2+build", r#","provides":["alias"],"breaks":{"old":"<2"}"#),
        world.add_mod("old", "2.0", ""),
    ];
    let report = check(&world, &spec);
    assert!(report.valid, "{report:?}");
    assert_eq!(report.unverified.len(), 1);

    let mut broken = spec.clone();
    broken.mods[1] = world.add_mod("lib", "2.0", r#","breaks":{"old":"2.x"}"#);
    broken.runtime.java_major = 21;
    let report = check(&world, &broken);
    assert_eq!(
        messages(&report),
        [
            "top needs alias. Add it to the profile's mods.",
            "top needs a different version of java.",
            "top needs a different version of lib.",
            "lib does not work with old 2.0.",
        ]
    );
    assert_eq!(report.errors[2].required.as_deref(), Some("^1.0 or ^3.0"));
    assert_eq!(report.errors[2].available.as_deref(), Some("2.0"));

    broken = spec.clone();
    broken.mods[1].enabled = false;
    broken.mods.push(broken.mods[2].clone());
    let report = check(&world, &broken);
    assert!(messages(&report).contains(&"old is listed more than once."));
    assert!(messages(&report).contains(&"top needs lib, which is disabled in this profile."));
    assert!(messages(&report).iter().any(|m| m.contains("Two files in mods")));

    let mut lying = spec.clone();
    lying.mods[2].id = "other".into();
    assert!(messages(&check(&world, &lying)).contains(&"The JAR listed as other is a different mod."));
}

#[test]
fn shader_selection() {
    let world = World::new();
    let mut spec = world.spec();
    let shader = spec.shader.as_mut().unwrap();
    shader.preset = Some("ULTRA".into());
    shader.options.insert("QUALITY".into(), "9".into());
    spec.mods[0].enabled = false;
    let report = check(&world, &spec);
    assert_eq!(
        messages(&report),
        [
            "The shader pack needs Iris, which is disabled in this profile.",
            "The shader pack has no preset called 'ULTRA'.",
            "Shader option 'QUALITY' does not accept '9'.",
        ]
    );
    spec.shader.as_mut().unwrap().enabled = false;
    assert!(check(&world, &spec).valid);
}

#[test]
fn worker_provided_mods_are_reported_as_unverified() {
    let world = World::new();
    let mut spec = world.spec();
    let mut flashback = world.add_mod("flashback", "0.50.0", "");
    flashback.asset.source = ContentSource::WorkerProvided { label: "Flashback".into() };
    spec.mods.push(flashback);
    let report = check(&world, &spec);
    assert!(report.valid, "{report:?}");
    // The profile does not name this one, so the worker takes its own copy.
    assert_eq!(
        report.warnings,
        ["Fabric API is not in this profile. The worker's installed version will be used."]
    );
    assert_eq!(report.unverified, ["What flashback requires can only be checked on the worker."]);

    spec.mods.push(world.add_mod("helper", "1", r#","depends":{"fabric-api":">=0.1"}"#));
    let report = check(&world, &spec);
    assert!(report.valid && report.unverified[1].contains("helper needs fabric-api"), "{report:?}");
    spec.renderer = RENDERER_SIMULATED.into();
    assert_eq!(messages(&check(&world, &spec)), ["helper needs fabric-api. Add it to the profile's mods."]);
}

#[test]
fn a_scene_needs_one_mod_that_understands_it() {
    let world = World::new();
    let provider = |name: &str, interface: u32, api: &str| {
        format!(
            r#","custom":{{"frameport:scene":{{"interface":{interface},"provider":"{name}","api":{api}}}}}"#
        )
    };
    let mut spec = world.spec();
    for (id, name, interface, api) in [
        ("staging", "com.example.staging", 1, "[1,2]"),
        ("old", "com.example.old", 9, "[1]"),
        ("one", "com.example.twice", 1, "1"),
        ("two", "com.example.twice", 1, "1"),
        ("off", "com.example.off", 1, "1"),
        ("odd", "com.example.odd", 1, "\"x\""),
    ] {
        let mut entry = world.add_mod(id, "1.0.0", &provider(name, interface, api));
        entry.enabled = id != "off";
        spec.mods.push(entry);
    }
    let on_worker = |id: &str| {
        let mut entry = world.add_mod(id, "1.0.0", "");
        entry.asset.source = ContentSource::WorkerProvided { label: id.into() };
        entry
    };
    // Always on the worker, but never the one.
    spec.mods.push(on_worker("flashback"));
    let find = |spec: &ProfileSpec, name: &str, api: u32, required: bool| {
        let facts = Facts::load(spec, &world.store, &Limits::default()).unwrap();
        let data = SceneData { provider: name.into(), provider_api: api, options: Default::default() };
        let mut report = ValidationReport::default();
        check_scene(spec, &facts, &data, required, &mut report);
        report
    };
    let fine = find(&spec, "com.example.staging", 2, true);
    assert!(fine.errors.is_empty() && fine.unverified[0].contains("needs the running game"), "{fine:?}");
    for (name, api, expected) in [
        ("com.example.staging", 3, "does not read this version"),
        ("com.example.old", 1, "another version of Frameport"),
        ("com.example.twice", 1, "both offer"),
        ("com.example.off", 1, "odd describes its provider"),
    ] {
        let report = find(&spec, name, api, true);
        assert!(report.errors[0].message.contains(expected), "{expected}: {report:?}");
        let report = find(&spec, name, api, false);
        assert!(report.errors.is_empty() && report.warnings[0].contains(expected), "{expected}: {report:?}");
    }
    spec.mods.retain(|m| m.id != "odd");
    let report = find(&spec, "com.example.off", 1, true);
    assert!(report.errors[0].message.contains("Add the mod or turn it on"), "{report:?}");
    spec.mods.push(on_worker("secret"));
    let report = find(&spec, "com.example.off", 1, true);
    assert!(report.errors.is_empty() && report.unverified[0].ends_with("for secret."), "{report:?}");
}
