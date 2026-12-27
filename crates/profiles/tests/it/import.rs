use crate::*;
use frameport_core::profile::ContentSource;
use frameport_profiles::{folder_changes, mods::read_mod, scan_installed};

fn refused(world: &World, path: &Path, kind: ImportKind) -> Error {
    let before = world.store.count();
    let e = world.import(path, kind).unwrap_err();
    assert_eq!(world.store.count(), before, "a refused import stored something: {e}");
    assert!(!e.message.contains(world.files.path().to_str().unwrap()));
    e
}

#[test]
fn mod_jar_with_bundled_mods() {
    let world = World::new();
    let inner = jar("inner", "2.0", "");
    let library = zip(&[("lib/B.class", b"x")]);
    let json = br#"{"schemaVersion":1,"id":"outer","version":"1.0+26.3","name":"Outer",
        "jars":[{"file":"META-INF/jars/inner.jar"},{"file":"META-INF/jars/lib.jar"}]}"#;
    let data = zip(&[
        ("fabric.mod.json", json),
        ("META-INF/jars/inner.jar", &inner),
        ("META-INF/jars/lib.jar", &library),
        ("natives/demo.dll", b"MZ"),
    ]);
    let path = world.write("outer.jar", &data);
    let ImportResult::Mod { entry, warnings } = world.import(&path, ImportKind::Mod).unwrap() else {
        panic!()
    };
    assert_eq!((entry.id.as_str(), entry.version.as_str()), ("outer", "1.0+26.3"));
    assert_eq!(entry.asset.digest, Digest::of(&data));
    assert_eq!(warnings, ["outer contains native libraries."]);
    let metadata = read_mod(&path, &Limits::default()).unwrap();
    assert_eq!(metadata.nested.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["inner"]);

    let found = scan_installed(world.files.path(), &Limits::default()).unwrap();
    assert_eq!(found[0].digest, entry.asset.digest);
}

#[test]
fn flashback_is_named_but_not_copied() {
    let world = World::new();
    let path = world.write("Flashback-0.43.6.jar", &jar("flashback", "0.43.6", ""));
    let ImportResult::Mod { entry, warnings } = world.import(&path, ImportKind::Mod).unwrap() else {
        panic!()
    };
    assert_eq!((entry.id.as_str(), entry.version.as_str()), ("flashback", "0.43.6"));
    assert_eq!(entry.asset.source, ContentSource::WorkerProvided { label: "Flashback".into() });
    assert!(warnings.iter().any(|w| w.contains("own installed copy")), "{warnings:?}");
    assert_eq!(world.store.count(), 0);
}

#[test]
fn wrong_files_are_explained() {
    let world = World::new();
    let forge = zip(&[("META-INF/neoforge.mods.toml", b"")]);
    for (name, data, kind, expected) in [
        ("a.jar", zip(&[("x", b"")]), ImportKind::Mod, "not a Fabric mod"),
        ("b.jar", forge, ImportKind::Mod, "another loader"),
        ("c.jar", b"not a zip".to_vec(), ImportKind::Mod, "not a ZIP"),
        ("d.txt", vec![], ImportKind::Shader, ".zip file or a folder"),
        ("e.zip", zip(PACK), ImportKind::Shader, "no 'shaders' folder"),
        ("f.zip", zip(SHADER), ImportKind::ResourcePack, "no pack.mcmeta"),
        ("g.zip", zip(&[("X/pack.mcmeta", b"{}")]), ImportKind::ResourcePack, "inside another folder"),
        ("h.zip", zip(&[("pack.mcmeta", b"{}")]), ImportKind::ResourcePack, "is not valid"),
    ] {
        let e = refused(&world, &world.write(name, &data), kind);
        assert!(e.message.contains(expected), "{name}: {}", e.message);
    }
    let e = refused(&world, &world.files.path().join("gone.jar"), ImportKind::Mod);
    assert_eq!(e.code, ErrorCode::InputMissing);
}

#[test]
fn unsafe_archives_are_refused() {
    let world = World::new();
    let with = |extra: &[(&str, &[u8])]| zip(&[PACK, extra].concat());
    for (what, data, code) in [
        ("traversal", with(&[("../evil.png", b"")]), ErrorCode::UnsafePath),
        ("absolute", with(&[("/evil.png", b"")]), ErrorCode::UnsafePath),
        ("backslash", with(&[("a\\..\\evil.png", b"")]), ErrorCode::UnsafePath),
        ("reserved", with(&[("assets/NUL.png", b"")]), ErrorCode::UnsafePath),
        ("case", with(&[("ASSETS/demo/textures/A.png", b"")]), ErrorCode::UnsafePath),
        ("file as folder", with(&[("pack.mcmeta/x", b"")]), ErrorCode::UnsafePath),
        ("program", with(&[("tools/run.exe", b"")]), ErrorCode::InvalidInput),
        ("disguised program", with(&[("a.png", b"\x7fELF....")]), ErrorCode::InvalidInput),
        ("script", with(&[("notes", b"#!/bin/sh")]), ErrorCode::InvalidInput),
        ("bomb", with(&[("zero.png", &vec![0; 40 << 20])]), ErrorCode::LimitExceeded),
    ] {
        let e = refused(&world, &world.write("pack.zip", &data), ImportKind::ResourcePack);
        assert_eq!(e.code, code, "{what}: {}", e.message);
    }

    let mut link = ZipWriter::new(Cursor::new(Vec::new()));
    link.add_symlink("shaders/final.fsh", "/etc/hosts", SimpleFileOptions::default()).unwrap();
    let path = world.write("link.zip", &link.finish().unwrap().into_inner());
    assert_eq!(refused(&world, &path, ImportKind::Shader).code, ErrorCode::UnsafePath);

    let mut damaged = zip(&[("fabric.mod.json", br#"{"schemaVersion":1,"id":"demo","version":"1"}"#)]);
    let at = damaged.windows(4).position(|w| w == b"PK\x01\x02").unwrap() - 3;
    damaged[at] ^= 0xff;
    let e = refused(&world, &world.write("damaged.jar", &damaged), ImportKind::Mod);
    assert!(e.message.contains("damaged"), "{}", e.message);
}

#[test]
fn a_size_claim_is_not_trusted() {
    let world = World::new();
    let mut data = zip(&[("pack.mcmeta", br#"{"pack":{}}"#), ("a.png", &[7; 5000])]);
    // Shrink the uncompressed size in the last central directory record.
    let at = data.windows(4).rposition(|w| w == b"PK\x01\x02").unwrap();
    data[at + 24..at + 28].copy_from_slice(&10u32.to_le_bytes());
    let e = refused(&world, &world.write("liar.zip", &data), ImportKind::ResourcePack);
    assert_eq!(e.code, ErrorCode::InvalidInput);
}

#[test]
fn limits_apply() {
    let world = World::new();
    let small = |limits: Limits, name: &str| {
        let path = world.files.path().join(name);
        import_file(&path, ImportKind::ResourcePack, None, &world.store, &limits).unwrap_err().code
    };
    world.write("p.zip", &zip(PACK));
    write_tree(&world.files.path().join("folder"), PACK);
    for name in ["p.zip", "folder"] {
        assert_eq!(small(Limits { max_entries: 2, ..Default::default() }, name), ErrorCode::LimitExceeded);
        assert_eq!(
            small(Limits { max_file_bytes: 20, ..Default::default() }, name),
            ErrorCode::LimitExceeded
        );
        assert_eq!(
            small(Limits { max_total_bytes: 50, ..Default::default() }, name),
            ErrorCode::LimitExceeded
        );
    }
}

#[test]
fn folder_import_reports_only_changes() {
    let world = World::new();
    let folder = world.files.path().join("Overlay");
    write_tree(&folder, PACK);
    fs::write(folder.join(".DS_Store"), "junk").unwrap();
    let files = |content: PackContent| match content {
        PackContent::Folder { name, files, .. } => {
            assert_eq!(name, "Overlay");
            files
        }
        other => panic!("{other:?}"),
    };
    let before = files(world.pack(&folder, ImportKind::ResourcePack));
    assert_eq!(before.len(), 3);
    let stored = world.store.count();

    write_tree(&folder, &[("assets/demo/textures/a.png", b"\x89PNG new"), ("assets/new.json", b"{}")]);
    fs::remove_file(folder.join("assets/demo/textures/b.png")).unwrap();
    let after = files(world.pack(&folder, ImportKind::ResourcePack));
    assert_eq!(world.store.count(), stored + 2);
    let changes = folder_changes(&before, &after);
    let changed: Vec<_> = changes.changed.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(changed, ["assets/demo/textures/a.png", "assets/new.json"]);
    assert_eq!(changes.removed, ["assets/demo/textures/b.png"]);
    assert_eq!(folder_changes(&after, &after), Default::default());
}

#[cfg(unix)]
#[test]
fn links_in_folders_are_refused() {
    let world = World::new();
    let folder = world.files.path().join("Overlay");
    write_tree(&folder, PACK);
    let secret = world.write("secret.txt", b"private");
    std::os::unix::fs::symlink(&secret, folder.join("assets/link.txt")).unwrap();
    assert_eq!(refused(&world, &folder, ImportKind::ResourcePack).code, ErrorCode::UnsafePath);
}

#[test]
fn shader_import_lists_controls() {
    let world = World::new();
    let nested: Vec<_> = SHADER.iter().map(|(n, d)| (format!("Demo-main/{n}"), *d)).collect();
    let nested: Vec<_> = nested.iter().map(|(n, d)| (n.as_str(), *d)).collect();
    let folder = world.files.path().join("Demo");
    write_tree(&folder, SHADER);
    for path in [world.write("Demo.zip", &zip(&nested)), folder] {
        let ImportResult::Pack { options, presets, warnings, .. } =
            world.import(&path, ImportKind::Shader).unwrap()
        else {
            panic!()
        };
        assert_eq!(options.iter().map(|o| o.name.as_str()).collect::<Vec<_>>(), ["BLOOM", "QUALITY"]);
        assert_eq!((presets, warnings), (vec!["LOW".to_owned()], vec![]));
    }
}
