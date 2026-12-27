//! Signs feeds and reads them with the updater that users have.

use aws_lc_rs::{rand::SystemRandom, signature::Ed25519KeyPair};
use frameport_packaging::feed::{self, Keys, Payload, Release};
use std::{
    fs,
    path::{Path, PathBuf},
};
use tempfile::TempDir;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
};
use tough::{
    editor::signed::SignedRole,
    key_source::{KeySource, LocalKeySource},
    schema::{KeyHolder, RoleType, Root, Signed},
    sign::{Sign, parse_keypair},
};

struct Setup {
    dir: TempDir,
    url: String,
}

impl Setup {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        feed::test_keys(&dir.path().join("keys")).await.unwrap();
        let url = serve(dir.path().join("feed")).await;
        Self { dir, url }
    }

    fn feed(&self) -> PathBuf {
        self.dir.path().join("feed")
    }

    fn key(&self, name: &str) -> PathBuf {
        self.dir.path().join("keys").join(name)
    }

    fn keys(&self) -> Keys {
        Keys { online: self.key("online.key"), targets: Some(self.key("targets.key")) }
    }

    fn payloads(&self, version: &str, content: &str) -> Vec<Payload> {
        [("macos", "aarch64", "macos-arm64.zip"), ("windows", "x86_64", "windows-x64-setup.exe")]
            .map(|(os, arch, suffix)| {
                let file = self.dir.path().join(format!("Frameport-{version}-{suffix}"));
                fs::write(&file, format!("{content} {os}")).unwrap();
                Payload { os: os.into(), arch: arch.into(), file }
            })
            .to_vec()
    }

    async fn release(&self, version: &str, content: &str) -> anyhow::Result<bool> {
        let release = Release {
            version: version.parse().unwrap(),
            notes_url: Some("https://example.org/notes".parse().unwrap()),
            payloads: self.payloads(version, content),
        };
        feed::release(&self.feed(), &self.key("root.json"), &self.keys(), &release).await
    }

    async fn offers(&self, version: &str) -> bool {
        feed::check(&self.url, &self.key("root.json"), Some(&version.parse().unwrap())).await.is_ok()
    }

    fn timestamp(&self) -> Vec<u8> {
        fs::read(self.feed().join("metadata/timestamp.json")).unwrap()
    }
}

async fn serve(www: PathBuf) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let mut stream = BufReader::new(stream);
            let mut head = String::new();
            while stream.read_line(&mut head).await.unwrap() > 2 {}
            let path = head.split(' ').nth(1).unwrap().trim_start_matches('/');
            let (status, body) =
                fs::read(www.join(path)).map_or(("404 Not Found", vec![]), |body| ("200 OK", body));
            let head =
                format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
            stream.write_all(&[head.as_bytes(), &body].concat()).await.unwrap();
        }
    });
    url
}

#[tokio::test]
async fn channels_advance_separately_and_never_go_back() {
    let setup = Setup::new().await;
    assert!(setup.release("1.0.0", "a").await.unwrap());
    assert!(setup.offers("1.0.0").await);

    assert!(setup.release("1.1.0-beta.2", "a").await.unwrap());
    assert!(setup.offers("1.1.0-beta.2").await);
    assert!(setup.offers("1.0.0").await, "stable users stay on stable");

    let before = setup.timestamp();
    for older in ["1.1.0-beta.1", "0.9.9", "1.0.0"] {
        assert!(!setup.release(older, "a").await.unwrap(), "{older}");
    }
    let other = setup.release("1.0.0", "b").await.unwrap_err();
    assert!(other.to_string().contains("already published"), "{other}");
    assert_eq!(setup.timestamp(), before);

    assert!(setup.release("1.0.1", "a").await.unwrap());
    assert!(setup.offers("1.0.1").await);
    assert!(setup.offers("1.1.0-beta.2").await);
    assert!(!setup.offers("1.0.0").await);
}

#[tokio::test]
async fn a_refresh_needs_only_the_online_key_and_keeps_the_offers() {
    let setup = Setup::new().await;
    let online = Keys { online: setup.key("online.key"), targets: None };
    let root = setup.key("root.json");
    assert!(feed::refresh(&setup.feed(), &root, &online).await.is_err(), "nothing is published");

    setup.release("1.0.0", "a").await.unwrap();
    let before = setup.timestamp();
    feed::refresh(&setup.feed(), &root, &online).await.unwrap();
    assert_ne!(setup.timestamp(), before);
    assert!(!setup.feed().join("metadata/2.targets.json").exists());
    feed::refresh(&setup.feed(), &root, &setup.keys()).await.unwrap();
    assert!(setup.feed().join("metadata/2.targets.json").exists());
    assert!(setup.offers("1.0.0").await);
    feed::expiry(&setup.feed(), &root).await.unwrap();

    // The online key alone cannot publish a release.
    let keys = Keys { online: setup.key("online.key"), targets: Some(setup.key("online.key")) };
    let release = Release {
        version: "2.0.0".parse().unwrap(),
        notes_url: None,
        payloads: setup.payloads("2.0.0", "a"),
    };
    let before = setup.timestamp();
    assert!(feed::release(&setup.feed(), &root, &keys, &release).await.is_err());
    assert_eq!(setup.timestamp(), before);
}

/// As in docs/updates.md: the next root replaces the online key.
#[tokio::test]
async fn a_new_root_takes_over_for_old_and_new_installations() {
    let setup = Setup::new().await;
    setup.release("1.0.0", "a").await.unwrap();
    let old = fs::read(setup.key("root.json")).unwrap();
    let online = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
    fs::write(setup.key("online.key"), &online).unwrap();

    let mut next = serde_json::from_slice::<Signed<Root>>(&old).unwrap().signed;
    next.version = next.version.saturating_add(1);
    let key = parse_keypair(online.as_ref()).unwrap().tuf_key();
    for role in [RoleType::Snapshot, RoleType::Timestamp] {
        next.roles.get_mut(&role).unwrap().keyids = vec![key.key_id().unwrap()];
    }
    next.keys.insert(key.key_id().unwrap(), key);
    let signer: Box<dyn KeySource> = Box::new(LocalKeySource { path: setup.key("root.key") });
    let signed =
        SignedRole::new(next.clone(), &KeyHolder::Root(next), &[signer], &SystemRandom::new()).await.unwrap();
    fs::write(setup.key("root.json"), signed.buffer()).unwrap();

    assert!(setup.release("1.0.1", "a").await.unwrap());
    assert!(setup.offers("1.0.1").await);
    fs::write(setup.key("root.json"), old).unwrap();
    assert!(setup.offers("1.0.1").await, "an installation with the first root follows");
}

#[tokio::test]
async fn real_keys_need_two_signatures_and_survive_a_renewal() {
    let dir = tempfile::tempdir().unwrap();
    feed::new_keys(&dir.path().join("keys")).await.unwrap();
    assert!(feed::new_keys(&dir.path().join("keys")).await.is_err(), "keys are never replaced");
    let setup = Setup { url: serve(dir.path().join("feed")).await, dir };
    #[cfg(unix)]
    for name in ["root-1.key", "root-3.key", "targets.key", "online.key"] {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::metadata(setup.key(name)).unwrap().permissions().mode() & 0o777, 0o600, "{name}");
    }
    assert!(setup.release("1.0.0", "a").await.unwrap());
    assert!(setup.offers("1.0.0").await);

    let (root, installed) = (setup.key("root.json"), setup.key("installed.json"));
    fs::copy(&root, &installed).unwrap();
    for wrong in [vec!["root-1.key"], vec!["root-1.key", "root-1.key"], vec!["root-1.key", "online.key"]] {
        let keys: Vec<_> = wrong.iter().map(|k| setup.key(k)).collect();
        assert!(feed::renew_root(&root, &keys).await.is_err(), "{wrong:?}");
    }
    assert_eq!(fs::read(&root).unwrap(), fs::read(&installed).unwrap());
    // The first key is lost.
    feed::renew_root(&root, &[setup.key("root-2.key"), setup.key("root-3.key")]).await.unwrap();
    assert!(setup.release("1.1.0", "a").await.unwrap());
    for root in [&root, &installed] {
        feed::check(&setup.url, root, Some(&"1.1.0".parse().unwrap())).await.unwrap();
    }
}

#[tokio::test]
async fn a_foreign_root_or_changed_metadata_is_refused() {
    let setup = Setup::new().await;
    setup.release("1.0.0", "a").await.unwrap();
    let foreign = setup.dir.path().join("foreign");
    feed::test_keys(&foreign).await.unwrap();
    let keys = Keys { online: foreign.join("online.key"), targets: Some(foreign.join("targets.key")) };
    assert!(feed::refresh(&setup.feed(), &foreign.join("root.json"), &keys).await.is_err());

    let targets = setup.feed().join("metadata/1.targets.json");
    let changed = fs::read_to_string(&targets).unwrap().replace("\"1.0.0\"", "\"9.0.0\"");
    fs::write(&targets, changed).unwrap();
    assert!(setup.release("1.0.1", "a").await.is_err());
}

#[tokio::test]
async fn a_release_needs_every_platform() {
    let setup = Setup::new().await;
    let mut payloads = setup.payloads("1.0.0", "a");
    payloads.pop();
    let release = Release { version: "1.0.0".parse().unwrap(), notes_url: None, payloads };
    let error =
        feed::release(&setup.feed(), &setup.key("root.json"), &setup.keys(), &release).await.unwrap_err();
    assert!(error.to_string().contains("each platform"));
    assert!("linux:x86_64:file".parse::<Payload>().is_err());
}

#[test]
fn the_icons_hold_every_size() {
    let out = tempfile::tempdir().unwrap();
    let svg = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../apps/desktop/assets/app-icon.svg");
    frameport_packaging::icon::write(&svg, out.path()).unwrap();

    let icns = fs::read(out.path().join("Frameport.icns")).unwrap();
    assert_eq!(u32::from_be_bytes(icns[4..8].try_into().unwrap()) as usize, icns.len());

    let ico = fs::read(out.path().join("Frameport.ico")).unwrap();
    let count = u16::from_le_bytes([ico[4], ico[5]]) as usize;
    let mut end = 6 + 16 * count;
    for entry in ico[6..end].chunks(16) {
        let number = |at: usize| u32::from_le_bytes(entry[at..at + 4].try_into().unwrap()) as usize;
        assert_eq!(number(12), end);
        assert!(ico[end..].starts_with(b"\x89PNG"));
        end += number(8);
    }
    assert_eq!(end, ico.len());
}
