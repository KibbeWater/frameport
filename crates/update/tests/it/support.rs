//! A signed TUF repository in a temporary folder and a small HTTP server.

use async_trait::async_trait;
use aws_lc_rs::{rand::SystemRandom, signature::Ed25519KeyPair};
use frameport_core::Result;
use frameport_update::{Config, Feed, PlatformVerifier, Updater};
use jiff::{SignedDuration, Timestamp};
use serde_json::json;
use std::{
    collections::HashMap,
    fs,
    net::SocketAddr,
    num::NonZeroU64,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};
use tempfile::TempDir;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
};
use tough::{
    editor::{
        RepositoryEditor,
        signed::{PathExists, SignedRole},
    },
    key_source::{KeySource, LocalKeySource},
    schema::{KeyHolder, RoleKeys, RoleType, Root, Target},
    sign::{Sign, parse_keypair},
};

pub const DAY: SignedDuration = SignedDuration::from_hours(24);

/// A key pair on disk, usable by `tough`'s editor.
#[derive(Clone)]
pub struct Key(PathBuf);

impl Key {
    pub fn source(&self) -> Box<dyn KeySource> {
        Box::new(LocalKeySource { path: self.0.clone() })
    }
}

pub struct Entry {
    pub name: String,
    pub content: Vec<u8>,
    pub version: &'static str,
    pub channel: &'static str,
    pub os: &'static str,
    pub arch: &'static str,
}

/// A stable release for the platform the tests pretend to run on.
pub fn entry(version: &'static str) -> Entry {
    let content = format!("payload {version} ").repeat(20_000).into_bytes();
    let name = format!("Frameport-{version}-setup.exe");
    Entry { name, content, version, channel: "stable", os: "windows", arch: "x86_64" }
}

pub struct TestRepo {
    pub dir: TempDir,
    pub root_key: Key,
    pub online_key: Key,
}

impl TestRepo {
    pub async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("keys")).unwrap();
        fs::create_dir_all(dir.path().join("www/targets")).unwrap();
        let key = |name: &str| {
            let path = dir.path().join("keys").join(name);
            fs::write(&path, Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap()).unwrap();
            Key(path)
        };
        let (root_key, online_key) = (key("root"), key("online"));
        let repo = Self { dir, root_key, online_key };
        repo.write_root(1, &[&repo.root_key], &repo.root_key, &repo.online_key).await;
        repo
    }

    pub fn new_key(&self, name: &str) -> Key {
        let path = self.dir.path().join("keys").join(name);
        fs::write(&path, Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap()).unwrap();
        Key(path)
    }

    pub fn metadata(&self) -> PathBuf {
        self.dir.path().join("www/metadata")
    }

    pub fn targets(&self) -> PathBuf {
        self.dir.path().join("www/targets")
    }

    pub fn root(&self, version: u64) -> Vec<u8> {
        fs::read(self.metadata().join(format!("{version}.root.json"))).unwrap()
    }

    /// Writes root `version` naming `root` and `online`, signed by `signers`.
    pub async fn write_root(&self, version: u64, signers: &[&Key], root: &Key, online: &Key) {
        let mut keys = HashMap::new();
        let mut ids = HashMap::new();
        for (role, key) in [("root", root), ("online", online)] {
            let public = parse_keypair(&fs::read(&key.0).unwrap()).unwrap().tuf_key();
            let id = public.key_id().unwrap();
            keys.insert(id.clone(), public);
            ids.insert(role, id);
        }
        let role = |name: &str| RoleKeys {
            keyids: vec![ids[name].clone()],
            threshold: NonZeroU64::MIN,
            _extra: HashMap::new(),
        };
        let metadata = Root {
            spec_version: "1.0.0".into(),
            consistent_snapshot: true,
            version: NonZeroU64::new(version).unwrap(),
            expires: Timestamp::now() + DAY * 365,
            keys,
            roles: HashMap::from([
                (RoleType::Root, role("root")),
                (RoleType::Targets, role("online")),
                (RoleType::Snapshot, role("online")),
                (RoleType::Timestamp, role("online")),
            ]),
            _extra: HashMap::new(),
        };

        // Each signer signs as the root role of a holder that lists it, which
        // is how a new root carries the old root's signature too.
        let mut signed: Option<SignedRole<Root>> = None;
        for signer in signers {
            let public = parse_keypair(&fs::read(&signer.0).unwrap()).unwrap().tuf_key();
            let id = public.key_id().unwrap();
            let mut holder = metadata.clone();
            holder.keys.insert(id.clone(), public);
            holder.roles.get_mut(&RoleType::Root).unwrap().keyids = vec![id];
            let next = SignedRole::new(
                metadata.clone(),
                &KeyHolder::Root(holder),
                &[signer.source()],
                &SystemRandom::new(),
            )
            .await
            .unwrap();
            signed = Some(match signed {
                None => next,
                Some(earlier) => next.add_old_signatures(earlier.signed().signatures.clone()).unwrap(),
            });
        }
        fs::create_dir_all(self.metadata()).unwrap();
        fs::write(self.metadata().join(format!("{version}.root.json")), signed.unwrap().buffer()).unwrap();
    }

    /// Signs and publishes `entries` as metadata `version`.
    pub async fn publish(&self, version: u64, entries: &[Entry]) {
        self.publish_until(version, entries, Timestamp::now() + DAY).await;
    }

    pub async fn publish_until(&self, version: u64, entries: &[Entry], timestamp_expires: Timestamp) {
        let latest = (1..).take_while(|v| self.metadata().join(format!("{v}.root.json")).exists()).last();
        let root = self.metadata().join(format!("{}.root.json", latest.unwrap()));
        let number = NonZeroU64::new(version).unwrap();
        let mut editor = RepositoryEditor::new(root).await.unwrap();
        editor
            .targets_version(number)
            .unwrap()
            .targets_expires(Timestamp::now() + DAY * 30)
            .unwrap()
            .snapshot_version(number)
            .snapshot_expires(Timestamp::now() + DAY * 30)
            .timestamp_version(number)
            .timestamp_expires(timestamp_expires);
        let source = self.dir.path().join("source");
        fs::create_dir_all(&source).unwrap();
        for e in entries {
            let path = source.join(&e.name);
            fs::write(&path, &e.content).unwrap();
            let mut target = Target::from_path(&path).await.unwrap();
            for (key, value) in
                [("version", e.version), ("channel", e.channel), ("os", e.os), ("arch", e.arch)]
            {
                target.custom.insert(key.into(), json!(value));
            }
            editor.add_target(e.name.as_str(), target).unwrap();
        }
        let signed = editor.sign(&[self.online_key.source()]).await.unwrap();
        signed.write(self.metadata()).await.unwrap();
        signed.copy_targets(&source, self.targets(), PathExists::Skip).await.unwrap();
    }

    /// Path of the only published payload for `name`.
    pub fn payload(&self, name: &str) -> PathBuf {
        let suffix = format!(".{name}");
        fs::read_dir(self.targets())
            .unwrap()
            .map(|e| e.unwrap().path())
            .find(|p| p.to_string_lossy().ends_with(&suffix))
            .unwrap()
    }
}

#[derive(Clone)]
pub struct Server {
    pub address: SocketAddr,
    /// Raw request heads, in order.
    pub requests: Arc<Mutex<Vec<String>>>,
    /// Closes payload connections halfway through the body.
    pub cut_payloads: Arc<AtomicBool>,
}

impl Server {
    pub async fn start(www: PathBuf) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let server = Self {
            address: listener.local_addr().unwrap(),
            requests: Arc::default(),
            cut_payloads: Arc::default(),
        };
        let shared = server.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let (server, www) = (shared.clone(), www.clone());
                tokio::spawn(async move { server.answer(stream, &www).await });
            }
        });
        server
    }

    async fn answer(&self, stream: TcpStream, www: &Path) -> std::io::Result<()> {
        let mut stream = BufReader::new(stream);
        let mut head = String::new();
        while stream.read_line(&mut head).await? > 2 {}
        self.requests.lock().unwrap().push(head.clone());
        let path = head.split(' ').nth(1).unwrap_or("/").trim_start_matches('/').to_owned();
        let Ok(body) = fs::read(www.join(&path)) else {
            return stream
                .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .await;
        };
        let start = head
            .lines()
            .find_map(|l| {
                l.to_ascii_lowercase().strip_prefix("range: bytes=")?.trim_end_matches('-').parse().ok()
            })
            .unwrap_or(0usize);
        let status = if start > 0 {
            format!("206 Partial Content\r\nContent-Range: bytes {start}-{}/{}", body.len() - 1, body.len())
        } else {
            "200 OK".into()
        };
        let mut body = &body[start..];
        let head =
            format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
        if path.starts_with("targets/") && self.cut_payloads.load(Ordering::SeqCst) {
            body = &body[..body.len() / 2];
        }
        stream.write_all(head.as_bytes()).await?;
        stream.write_all(body).await?;
        stream.shutdown().await
    }

    pub fn payload_requests(&self) -> Vec<String> {
        self.requests.lock().unwrap().iter().filter(|r| r.starts_with("GET /targets/")).cloned().collect()
    }
}

/// Accepts everything, or refuses everything once `refuse` is set.
#[derive(Default)]
pub struct FakeVerifier {
    pub refuse: AtomicBool,
}

#[async_trait]
impl PlatformVerifier for FakeVerifier {
    async fn verify(&self, payload: &Path) -> Result<()> {
        assert!(payload.exists());
        if self.refuse.load(Ordering::SeqCst) {
            return Err(frameport_core::Error::new(
                frameport_core::ErrorCode::UpdateRejected,
                frameport_core::Stage::Validate,
                "refused",
            ));
        }
        Ok(())
    }
}

/// A client installation that talks to `server`.
pub struct Client {
    _dir: TempDir,
    pub config: Config,
    pub verifier: Arc<FakeVerifier>,
}

impl Client {
    pub fn new(repo: &TestRepo, server: &Server) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let (home, program) = (dir.path().join("home"), dir.path().join("program"));
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&program).unwrap();
        fs::write(home.join("state.sqlite"), "old state").unwrap();
        fs::write(program.join("frameport.exe"), "old program").unwrap();
        let feed = Feed::new(repo.root(1), &format!("http://{}", server.address), None).unwrap();
        let config = Config {
            feed: Some(feed),
            current_version: "1.0.0".parse().unwrap(),
            os: "windows".into(),
            arch: "x86_64".into(),
            data_dir: home,
            install_path: Some(program),
            installer_args: vec![],
        };
        Self { _dir: dir, config, verifier: Arc::default() }
    }

    pub fn updater(&self) -> Updater {
        Updater::new(self.config.clone(), self.verifier.clone()).unwrap()
    }
}
