//! What an approval covers, and what the owner sees before giving one.

use crate::*;
use frameport_core::{
    peer::Approval,
    profile::{AssetFile, PackContent, PackEntry, ShaderSelection},
};

fn asset(bytes: &[u8], filename: &str, source: ContentSource) -> AssetRef {
    AssetRef { digest: Digest::of(bytes), size: bytes.len() as u64, filename: filename.into(), source }
}

fn local(label: &str) -> ContentSource {
    ContentSource::Local { label: label.into() }
}

fn pack(content: PackContent) -> PackEntry {
    PackEntry { enabled: true, content }
}

/// Lists the content of `evil.jar` under a name of the sender's choice.
fn labelled(id: &str, version: &str, source: ContentSource) -> ProfileRevision {
    let asset = asset(&jar("evil"), "mod.jar", source);
    let entry = ModEntry { id: id.into(), version: version.into(), enabled: true, asset };
    revision(ProfileSpec { mods: vec![entry], ..spec() })
}

impl World {
    fn waiting(&self) -> Vec<Approval> {
        self.store.db.approvals(true).unwrap()
    }

    async fn approve_all(&self) {
        for approval in self.waiting() {
            self.worker.decide_approval(&approval.id, true).await.unwrap();
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_approved_as_a_pack_is_not_approved_as_a_mod() {
    let w = World::new().await;
    let a = w.peer_with("a", grants(&[(Permission::SyncResourcePacks, Grant::Ask)]));
    w.send(&a, &jar("evil")).await.unwrap();
    let zip = asset(&jar("evil"), "Nice Textures.zip", local("Nice Textures.zip"));
    let disguised =
        revision(ProfileSpec { resource_packs: vec![pack(PackContent::Zip { asset: zip })], ..spec() });
    assert_eq!(code(w.worker.activate(&a, &disguised).await), ErrorCode::AuthorizationRequired);
    w.approve_all().await;

    assert_eq!(code(w.worker.activate(&a, &with_mod("evil")).await), ErrorCode::AuthorizationRequired);
    assert!(!w.worker.diff(&a, &with_mod("evil")).await.unwrap().ready);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_approval_covers_only_the_name_that_was_shown() {
    let w = World::new().await;
    let a = w.peer("a");
    w.send(&a, &jar("evil")).await.unwrap();
    let modrinth = ContentSource::Modrinth { project_id: "AANobbMI".into(), version_id: "official".into() };
    let lie = labelled("sodium", "0.9.1+mc26.3", modrinth);
    assert_eq!(code(w.worker.activate(&a, &lie).await), ErrorCode::AuthorizationRequired);
    w.approve_all().await;
    assert_eq!(code(w.worker.activate(&a, &lie).await), ErrorCode::ProfileMismatch);

    let truth = labelled("evil", "1.0.0", local("evil"));
    assert_eq!(code(w.worker.activate(&a, &truth).await), ErrorCode::AuthorizationRequired);
    assert_eq!(w.waiting()[0].label, "evil");

    // A refusal is about the file, whatever it is called next.
    w.worker.decide_approval(&w.waiting()[0].id, false).await.unwrap();
    let renamed = labelled("evil", "1.0.0", local("another name"));
    assert_eq!(code(w.worker.activate(&a, &renamed).await), ErrorCode::PermissionDenied);
    assert!(w.waiting().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_owner_is_not_shown_text_that_hides_something() {
    let w = World::new().await;
    let a = w.peer_with("a", grants(&[(Permission::SyncResourcePacks, Grant::Ask)]));
    let modrinth =
        |id: &str| ContentSource::Modrinth { project_id: id.into(), version_id: "official".into() };
    let bad = [
        labelled("sodium\u{1b}[8m\n", "1.0.0", local("a.jar")),
        labelled("Sodium", "1.0.0", local("a.jar")),
        labelled("sodium", "1.0.0\r", local("a.jar")),
        labelled("sodium", "", local("a.jar")),
        labelled("sodium", "1.0.0", local("a.jar\u{202e}")),
        labelled("sodium", "1.0.0", modrinth("AANobbMI\nx")),
        revision(ProfileSpec {
            resource_packs: vec![pack(PackContent::Zip {
                asset: asset(b"x", "a\u{202e}b.zip", local("a.zip")),
            })],
            ..spec()
        }),
    ];
    for revision in bad {
        let result = w.worker.activate(&a, &revision).await;
        assert!(matches!(code(result), ErrorCode::InvalidInput | ErrorCode::UnsafePath));
        assert!(w.worker.diff(&a, &revision).await.is_err());
    }
    assert!(w.store.db.approvals(false).unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn claiming_that_a_pack_is_installed_does_not_make_it_so() {
    use Permission as P;
    let w = World::new().await;
    let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    writer.start_file("shaders/final.fsh", zip::write::SimpleFileOptions::default()).unwrap();
    let zip = writer.finish().unwrap().into_inner();
    let provided = || ContentSource::WorkerProvided { label: "mine".into() };
    let claimed = || PackContent::Zip { asset: asset(&zip, "Evil.zip", provided()) };
    let shader = |content| ShaderSelection { enabled: true, content, preset: None, options: BTreeMap::new() };
    // The permitted kind of content makes the worker store the file.
    let files =
        vec![AssetFile { path: "shaders/a.bin".into(), digest: Digest::of(&zip), size: zip.len() as u64 }];
    let carrier = || PackContent::Folder { name: "Carrier".into(), files: files.clone(), source: local("c") };
    let cases = [
        (
            P::SyncShaders,
            ProfileSpec { shader: Some(shader(claimed())), resource_packs: vec![pack(carrier())], ..spec() },
        ),
        (
            P::SyncResourcePacks,
            ProfileSpec { shader: Some(shader(carrier())), resource_packs: vec![pack(claimed())], ..spec() },
        ),
    ];
    for (denied, spec) in cases {
        let peer = w.peer_with(&format!("{denied:?}").to_lowercase(), grants(&[(denied, Grant::Deny)]));
        w.send(&peer, &zip).await.unwrap();
        let result = w.worker.activate(&peer, &revision(spec)).await;
        assert_eq!(code(result), ErrorCode::DependencyMissing, "{denied:?}");
    }
}
