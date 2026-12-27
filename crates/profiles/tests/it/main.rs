//! All content here is synthetic.

mod activate;
mod diff;
mod euphoria;
mod import;
mod modrinth;
mod validate;

use frameport_core::{
    Digest, Error, ErrorCode, ProfileId, Result, Stage, Timestamp,
    api::{ImportKind, ImportResult},
    profile::{ModEntry, PackContent, PackEntry, ProfileRevision, ProfileSpec, ShaderSelection},
};
use frameport_profiles::{Limits, ObjectStore, Starter, import as import_file, starter};
use std::{
    fs,
    io::{Cursor, Read, Write},
    path::{Path, PathBuf},
};
use tempfile::TempDir;
use zip::{ZipWriter, write::SimpleFileOptions};

/// A minimal object store: one read-only file per digest.
struct DirStore(TempDir);

impl DirStore {
    fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }
    fn file(&self, digest: &Digest) -> PathBuf {
        self.0.path().join(digest.hex())
    }
    fn count(&self) -> usize {
        fs::read_dir(self.0.path()).unwrap().count()
    }
}

impl ObjectStore for DirStore {
    fn put(&self, data: &mut dyn Read) -> Result<(Digest, u64)> {
        let mut bytes = Vec::new();
        data.read_to_end(&mut bytes)?;
        let digest = Digest::of(&bytes);
        let path = self.file(&digest);
        if !path.exists() {
            fs::write(&path, &bytes)?;
            let mut permissions = path.metadata()?.permissions();
            permissions.set_readonly(true);
            fs::set_permissions(&path, permissions)?;
        }
        Ok((digest, bytes.len() as u64))
    }
    fn path(&self, digest: &Digest) -> Result<PathBuf> {
        let path = self.file(digest);
        let missing = || Error::new(ErrorCode::NotFound, Stage::Prepare, "The object was not found.");
        path.exists().then_some(path).ok_or_else(missing)
    }
}

fn zip(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = ZipWriter::new(Cursor::new(Vec::new()));
    for (name, data) in files {
        out.start_file(*name, SimpleFileOptions::default()).unwrap();
        out.write_all(data).unwrap();
    }
    out.finish().unwrap().into_inner()
}

/// A mod JAR with the given extra `fabric.mod.json` fields.
fn jar(id: &str, version: &str, extra: &str) -> Vec<u8> {
    let json = format!(r#"{{"schemaVersion":1,"id":"{id}","version":"{version}"{extra}}}"#);
    zip(&[
        ("fabric.mod.json", json.as_bytes()),
        ("demo/A.class", b"\xca\xfe\xba\xbe"),
        ("demo/a.class", b"x"),
    ])
}

fn write_tree(root: &Path, files: &[(&str, &[u8])]) {
    for (name, data) in files {
        let path = root.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, data).unwrap();
    }
}

const SHADER: &[(&str, &[u8])] = &[
    ("shaders/shaders.properties", b"screen = <profile> BLOOM QUALITY\nprofile.LOW = !BLOOM QUALITY=1\n"),
    ("shaders/final.fsh", b"#define BLOOM // Glow\n#define QUALITY 2 // [1 2 3]\n#ifdef BLOOM\n#endif\n"),
];
const PACK: &[(&str, &[u8])] = &[
    ("pack.mcmeta", br#"{"pack":{"pack_format":1,"description":"demo"}}"#),
    ("assets/demo/textures/a.png", b"\x89PNG a"),
    ("assets/demo/textures/b.png", b"\x89PNG b"),
];

struct World {
    store: DirStore,
    files: TempDir,
}

impl World {
    fn new() -> Self {
        Self { store: DirStore::new(), files: tempfile::tempdir().unwrap() }
    }
    fn write(&self, name: &str, data: &[u8]) -> PathBuf {
        let path = self.files.path().join(name);
        fs::write(&path, data).unwrap();
        path
    }
    fn import(&self, path: &Path, kind: ImportKind) -> Result<ImportResult> {
        import_file(path, kind, None, &self.store, &Limits::default())
    }
    fn add_mod(&self, id: &str, version: &str, extra: &str) -> ModEntry {
        let path = self.write(&format!("{id}.jar"), &jar(id, version, extra));
        match self.import(&path, ImportKind::Mod).unwrap() {
            ImportResult::Mod { entry, .. } => entry,
            other => panic!("{other:?}"),
        }
    }
    fn pack(&self, path: &Path, kind: ImportKind) -> PackContent {
        match self.import(path, kind).unwrap() {
            ImportResult::Pack { content, .. } => content,
            other => panic!("{other:?}"),
        }
    }

    /// Iris with a shader ZIP, and a folder pack above a ZIP pack.
    fn spec(&self) -> ProfileSpec {
        let folder = self.files.path().join("Overlay");
        write_tree(&folder, PACK);
        let mut spec = starter(Starter::Cinematic);
        spec.mods = vec![
            self.add_mod("iris", "1.11.7", r#","depends":{"sodium":">=0.9","minecraft":"26.3.x"}"#),
            self.add_mod("sodium", "0.9.1", ""),
        ];
        spec.shader = Some(ShaderSelection {
            enabled: true,
            content: self.pack(&self.write("Demo Shader.zip", &zip(SHADER)), ImportKind::Shader),
            preset: Some("LOW".into()),
            options: [("BLOOM".into(), "true".into())].into(),
        });
        spec.resource_packs = vec![
            PackEntry { enabled: true, content: self.pack(&folder, ImportKind::ResourcePack) },
            PackEntry {
                enabled: true,
                content: self.pack(&self.write("Base.zip", &zip(PACK)), ImportKind::ResourcePack),
            },
        ];
        spec
    }
}

fn revision(spec: ProfileSpec) -> ProfileRevision {
    ProfileRevision {
        profile_id: ProfileId("prof_test".into()),
        number: 1,
        digest: spec.digest(),
        created_at: Timestamp::from_unix_millis(0),
        spec,
    }
}
