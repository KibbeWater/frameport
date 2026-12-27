use crate::*;
use frameport_core::{RENDERER_SIMULATED, profile::ContentSource};
use frameport_profiles::{
    Activation, ActiveInstance, InstalledContent, activate, active, prune, scan_installed,
    settings::BaseConfig,
};
use std::cell::Cell;

pub struct Bench {
    pub world: World,
    home: TempDir,
    base: BaseConfig,
    /// What every Flashback render takes from the worker's installation.
    own: Vec<InstalledContent>,
}

impl Bench {
    pub fn new() -> Self {
        let base = BaseConfig { data_version: Some(4800), ..Default::default() };
        let home = tempfile::tempdir().unwrap();
        let mods = home.path().join("source/mods");
        write_tree(
            &mods,
            &[
                ("Flashback-0.50.0.jar", &jar("flashback", "0.50.0", "")),
                ("fabric-api.jar", &jar("fabric-api", "0.170.0+26.3", "")),
            ],
        );
        let own = scan_installed(&mods, &Limits::default()).unwrap();
        Self { world: World::new(), home, base, own }
    }
    fn instances(&self) -> PathBuf {
        self.home.path().join("instances")
    }
    pub fn run(&self, revision: &ProfileRevision) -> Result<ActiveInstance> {
        self.run_with(revision, &[], &|_| Ok(()))
    }
    fn run_with(
        &self,
        revision: &ProfileRevision,
        installed: &[InstalledContent],
        authorize: &dyn Fn(&ProfileSpec) -> Result<()>,
    ) -> Result<ActiveInstance> {
        activate(&Activation {
            revision,
            instances: &self.instances(),
            store: &self.world.store,
            installed: &[installed, &self.own].concat(),
            base: &self.base,
            limits: &Limits::default(),
            authorize,
        })
    }
    /// Directories other than the listed ones.
    fn leftovers(&self, known: &[&Path]) -> usize {
        let dirs = fs::read_dir(self.instances()).unwrap().map(|e| e.unwrap().path()).filter(|p| p.is_dir());
        dirs.filter(|p| !known.contains(&p.as_path())).count()
    }
}

#[test]
fn only_a_game_needs_the_data_version() {
    let mut bench = Bench::new();
    bench.base.data_version = None;
    let mut spec = starter(Starter::Preview);
    assert_eq!(bench.run(&revision(spec.clone())).unwrap().warnings.len(), 1);
    spec.renderer = RENDERER_SIMULATED.into();
    assert_eq!(bench.run(&revision(spec)).unwrap().warnings, [] as [&str; 0]);
}

#[test]
fn builds_a_complete_instance() {
    let bench = Bench::new();
    let mut spec = bench.world.spec();
    spec.config_files = [
        ("config/demo.toml".to_owned(), "a = 1\n".to_owned()),
        ("config/iris.properties".to_owned(), "maxShadowRenderDistance=12\n".to_owned()),
        ("shaderpacks/Demo Shader.zip.txt".to_owned(), "QUALITY=3\nEXTRA=1\n".to_owned()),
    ]
    .into();
    let mut off = bench.world.add_mod("unused", "1", "");
    off.enabled = false;
    spec.mods.push(off);
    let revision = revision(spec);
    let instance = bench.run(&revision).unwrap();
    assert_eq!(instance.warnings, [] as [&str; 0]);
    assert_eq!(active(&bench.instances()).unwrap(), instance);

    let read = |path: &str| fs::read_to_string(instance.dir.join(path)).unwrap();
    let mut mods: Vec<_> =
        fs::read_dir(instance.dir.join("mods")).unwrap().map(|e| e.unwrap().file_name()).collect();
    mods.sort();
    assert_eq!(mods, ["iris.jar", "sodium.jar", "worker-fabric-api.jar", "worker-flashback.jar"]);
    assert_eq!(read("config/demo.toml"), "a = 1\n");
    assert_eq!(
        read("config/iris.properties"),
        "maxShadowRenderDistance=12\nenableShaders=true\nshaderPack=Demo Shader.zip\n"
    );
    // The preset sets QUALITY, the override wins for BLOOM, EXTRA stays.
    assert_eq!(read("shaderpacks/Demo Shader.zip.txt"), "QUALITY=1\nEXTRA=1\nBLOOM=true\n");
    let options = read("options.txt");
    assert!(options.contains(r#"resourcePacks:["vanilla","file/Base.zip","file/Overlay"]"#), "{options}");
    assert!(options.contains("renderDistance:16\n"));
    assert_eq!(read("resourcepacks/Overlay/pack.mcmeta").as_bytes(), PACK[0].1);
}

#[test]
fn the_game_cannot_change_shared_objects() {
    let bench = Bench::new();
    let revision = revision(bench.world.spec());
    let instance = bench.run(&revision).unwrap();
    let jar = instance.dir.join("mods/iris.jar");
    fs::write(&jar, "overwritten by the game").unwrap();
    let object = bench.world.store.path(&revision.spec.mods[0].asset.digest).unwrap();
    assert_eq!(Digest::of(&fs::read(object).unwrap()), revision.spec.mods[0].asset.digest);

    // A changed instance is rebuilt, an intact one is kept with its caches.
    let rebuilt = bench.run(&revision).unwrap();
    assert_ne!(rebuilt.dir, instance.dir);
    fs::write(rebuilt.dir.join("cache.bin"), "warm").unwrap();
    let kept = bench.run(&revision).unwrap();
    assert_eq!(kept, rebuilt);
    assert!(kept.dir.join("cache.bin").exists());
    fs::write(kept.dir.join("mods/planted.jar"), "x").unwrap();
    assert_ne!(bench.run(&revision).unwrap().dir, kept.dir);
}

#[test]
fn failures_keep_the_previous_revision() {
    let bench = Bench::new();
    let spec = bench.world.spec();
    let good = bench.run(&revision(spec.clone())).unwrap();
    let expect = |spec: ProfileSpec, code: ErrorCode| {
        let e = bench.run(&revision(spec)).unwrap_err();
        assert_eq!((e.code, e.stage), (code, Stage::Prepare), "{}", e.message);
        assert!(!e.message.contains(bench.home.path().to_str().unwrap()));
        assert_eq!(active(&bench.instances()).unwrap(), good);
        assert_eq!(bench.leftovers(&[&good.dir]), 0);
    };

    // The sender claims a harmless ID for another JAR.
    let mut lying = spec.clone();
    lying.mods[1].version = "9.9".into();
    expect(lying, ErrorCode::ProfileMismatch);

    let mut missing = spec.clone();
    missing.mods[1].asset.digest = Digest::of(b"never sent");
    expect(missing, ErrorCode::ActivationFailed);

    let mut escaping = spec.clone();
    escaping.mods[1].asset.filename = "../../escape.jar".into();
    expect(escaping, ErrorCode::UnsafePath);

    let mut option = spec.clone();
    option.shader.as_mut().unwrap().options.insert("NOPE".into(), "1".into());
    expect(option, ErrorCode::UnsupportedSetting);

    let mut program = spec.clone();
    let (digest, size) = bench.world.store.put(&mut &b"MZ program"[..]).unwrap();
    let PackContent::Folder { files, .. } = &mut program.resource_packs[0].content else { panic!() };
    (files[0].digest, files[0].size) = (digest, size);
    expect(program, ErrorCode::InvalidInput);

    let mut wrong = revision(spec.clone());
    wrong.spec.name = "changed".into();
    assert_eq!(bench.run(&wrong).unwrap_err().code, ErrorCode::DigestMismatch);

    // An object that went bad on disk.
    let fresh = bench.world.add_mod("fresh", "1", "");
    let object = bench.world.store.file(&fresh.asset.digest);
    fs::remove_file(&object).unwrap();
    fs::write(&object, "bad sectors").unwrap();
    let mut damaged = spec;
    damaged.mods.push(fresh);
    expect(damaged, ErrorCode::DigestMismatch);
}

#[test]
fn permission_is_checked_again_before_the_switch() {
    let bench = Bench::new();
    let calls = Cell::new(0);
    let revoked_later = |_: &ProfileSpec| {
        calls.set(calls.get() + 1);
        if calls.get() == 1 {
            Ok(())
        } else {
            Err(Error::new(ErrorCode::PeerRevoked, Stage::Prepare, "Revoked."))
        }
    };
    let target = revision(bench.world.spec());
    let e = bench.run_with(&target, &[], &revoked_later).unwrap_err();
    assert_eq!((e.code, calls.get()), (ErrorCode::PeerRevoked, 2));
    assert!(active(&bench.instances()).is_none());
    assert_eq!(bench.leftovers(&[]), 0);

    // An active revision is no exception.
    bench.run(&target).unwrap();
    let denied = |_: &ProfileSpec| Err(Error::new(ErrorCode::AuthorizationRequired, Stage::Prepare, "No."));
    assert_eq!(bench.run_with(&target, &[], &denied).unwrap_err().code, ErrorCode::AuthorizationRequired);
}

#[test]
fn worker_provided_mods_come_from_the_installation() {
    let bench = Bench::new();
    let source = tempfile::tempdir().unwrap();
    let data = jar("flashback", "0.50.0", "");
    fs::write(source.path().join("flashback.jar"), &data).unwrap();
    let mut spec = starter(Starter::Preview);
    spec.mods = vec![bench.world.add_mod("flashback", "0.50.0", "")];
    spec.mods[0].asset.source = ContentSource::WorkerProvided { label: "Flashback".into() };
    // The profile was written against a different build of the same version.
    spec.mods[0].asset.digest = Digest::of(b"another build");
    let installed = scan_installed(source.path(), &Limits::default()).unwrap();
    let instance = bench.run_with(&revision(spec), &installed, &|_| Ok(())).unwrap();
    let copy = instance.dir.join("mods/flashback.jar");
    assert_eq!(fs::read(&copy).unwrap(), data);
    fs::write(copy, "changed").unwrap();
    assert_eq!(fs::read(source.path().join("flashback.jar")).unwrap(), data);
    assert_eq!(fs::read_dir(source.path()).unwrap().count(), 1);
}

#[test]
fn a_starter_profile_gets_the_installed_flashback() {
    let mut bench = Bench::new();
    let revision = revision(starter(Starter::Cinematic));
    let instance = bench.run(&revision).unwrap();
    let copy = instance.dir.join("mods/worker-flashback.jar");
    assert_eq!(fs::read(&copy).unwrap(), jar("flashback", "0.50.0", ""));
    assert!(instance.dir.join("mods/worker-fabric-api.jar").is_file());
    assert_eq!(bench.run(&revision).unwrap(), instance);

    // An update on the worker, or a lost file, needs a new instance.
    fs::remove_file(&copy).unwrap();
    let rebuilt = bench.run(&revision).unwrap();
    assert_ne!(rebuilt.dir, instance.dir);
    let newer = bench.home.path().join("source/mods/fabric-api.jar");
    fs::write(newer, jar("fabric-api", "0.171.0+26.3", "")).unwrap();
    bench.own = scan_installed(&bench.home.path().join("source/mods"), &Limits::default()).unwrap();
    assert_ne!(bench.run(&revision).unwrap().dir, rebuilt.dir);

    bench.own.retain(|i| i.id != "flashback");
    assert_eq!(bench.run(&revision).unwrap_err().code, ErrorCode::DependencyMissing);
}

#[test]
fn prune_keeps_what_is_needed() {
    let bench = Bench::new();
    let mut spec = starter(Starter::Preview);
    let mut dirs = Vec::new();
    for distance in 4..8 {
        spec.game.render_distance = Some(distance);
        dirs.push(bench.run(&revision(spec.clone())).unwrap().dir);
    }
    fs::create_dir(bench.instances().join(".staging-crashed")).unwrap();
    prune(&bench.instances(), &[&dirs[0]]).unwrap();
    let left: Vec<bool> = dirs.iter().map(|d| d.is_dir()).collect();
    assert_eq!(left, [true, false, true, true]);
    assert_eq!(bench.leftovers(&[&dirs[0], &dirs[2], &dirs[3]]), 0);

    fs::write(bench.instances().join("active.json"), r#"{"revision":"b3:00","instance":"../.."}"#).unwrap();
    assert!(active(&bench.instances()).is_none());
    prune(&bench.instances(), &[]).unwrap();
    assert!(dirs[3].is_dir());
    prune(&bench.home.path().join("nothing"), &[]).unwrap();
}

#[test]
fn worker_provided_packs_come_only_from_the_installation() {
    let bench = Bench::new();
    let mut spec = bench.world.spec();
    let PackContent::Zip { asset } = &mut spec.resource_packs[1].content else { panic!() };
    asset.source = ContentSource::WorkerProvided { label: "Base".into() };
    let installed = InstalledContent {
        id: "Base.zip".into(),
        version: String::new(),
        digest: asset.digest.clone(),
        size: asset.size,
        path: bench.world.store.path(&asset.digest).unwrap(),
    };
    let revision = revision(spec);
    // The store has the file too, but its owner never installed it.
    let e = bench.run(&revision).unwrap_err();
    assert_eq!(e.code, ErrorCode::DependencyMissing);
    bench.run_with(&revision, &[installed], &|_| Ok(())).unwrap();
}
