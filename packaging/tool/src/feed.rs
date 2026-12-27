//! Signs the update feed in the format that `crates/update` reads.

use anyhow::{Context, Result, bail, ensure};
use aws_lc_rs::{digest, rand::SystemRandom, signature::Ed25519KeyPair};
use frameport_core::api::UpdateChannel;
use frameport_update::{CheckOutcome, Config, SystemVerifier, Updater};
use jiff::{SignedDuration, Timestamp};
use semver::Version;
use serde::Deserialize;
use serde_json::json;
use std::{
    collections::HashMap,
    fs,
    io::Write,
    num::NonZeroU64,
    path::{Path, PathBuf},
    str::FromStr,
    sync::Arc,
};
use tough::{
    ExpirationEnforcement, Repository, RepositoryLoader,
    editor::signed::SignedRole,
    key_source::{KeySource, LocalKeySource},
    schema::{
        Hashes, KeyHolder, Metafile, RoleKeys, RoleType, Root, Signed, Snapshot, Target, Targets,
        Timestamp as TimestampRole,
    },
    sign::{Sign, parse_keypair},
};
use url::Url;

const SPEC: &str = "1.0.0";
const DAY: SignedDuration = SignedDuration::from_hours(24);
/// Signed again twice a week, so one missed run does no harm.
const ONLINE_DAYS: i32 = 14;
const TARGETS_DAYS: i32 = 90;
const ROOT_DAYS: i32 = 365;
/// Leaves time to renew by hand.
const WARNING_DAYS: i32 = 30;
/// OS and architecture of each published payload.
const PLATFORMS: [(&str, &str); 2] = [("macos", "aarch64"), ("windows", "x86_64")];

/// Private key files that `tough` can read, for example Ed25519 in PKCS#8 DER.
pub struct Keys {
    pub online: PathBuf,
    pub targets: Option<PathBuf>,
}

pub struct Release {
    pub version: Version,
    pub notes_url: Option<Url>,
    pub payloads: Vec<Payload>,
}

#[derive(Clone, Debug)]
pub struct Payload {
    pub os: String,
    pub arch: String,
    pub file: PathBuf,
}

impl FromStr for Payload {
    type Err = anyhow::Error;

    fn from_str(text: &str) -> Result<Self> {
        let mut parts = text.splitn(3, ':').map(str::to_owned);
        let (Some(os), Some(arch), Some(file)) = (parts.next(), parts.next(), parts.next()) else {
            bail!("expected OS:ARCH:FILE");
        };
        ensure!(PLATFORMS.contains(&(&os, &arch)), "{os} {arch} is not a supported platform");
        Ok(Self { os, arch, file: file.into() })
    }
}

fn channel(version: &Version) -> &'static str {
    if version.pre.is_empty() { "stable" } else { "beta" }
}

#[derive(Deserialize)]
struct Offer {
    version: Version,
    channel: String,
}

fn offer(target: &Target) -> Result<Offer> {
    let custom = target.custom.clone().into_iter().collect();
    serde_json::from_value(serde_json::Value::Object(custom)).context("a published target has no details")
}

/// Offers the release. False if its channel already has it or a newer one.
pub async fn release(feed: &Path, root: &Path, keys: &Keys, release: &Release) -> Result<bool> {
    let version = &release.version;
    ensure!(version.build.is_empty(), "a release version has no build metadata");
    let platforms: Vec<_> = release.payloads.iter().map(|p| (&*p.os, &*p.arch)).collect();
    ensure!(
        platforms.len() == PLATFORMS.len() && PLATFORMS.iter().all(|p| platforms.contains(p)),
        "a release needs exactly one payload for each platform"
    );
    let channel = channel(version);

    let mut added = HashMap::new();
    for payload in &release.payloads {
        let name = payload.file.file_name().and_then(|n| n.to_str()).context("the payload has no name")?;
        let mut target = Target::from_path(&payload.file).await?;
        let mut details = json!({
            "version": version, "channel": channel, "os": payload.os, "arch": payload.arch,
        });
        if let Some(url) = &release.notes_url {
            details["release_notes_url"] = json!(url);
        }
        target.custom = serde_json::from_value(details)?;
        added.insert(tough::TargetName::new(name)?, target);
    }

    let feed = Feed::open(feed, root).await?;
    let mut targets = match &feed.published {
        Some(repository) => repository.targets().signed.clone(),
        None => Targets::new(SPEC.into(), NonZeroU64::MIN, Timestamp::now()),
    };
    for (name, target) in &targets.targets {
        let offer = offer(target)?;
        if offer.channel != channel {
            continue;
        }
        if offer.version == *version {
            let same = added.get(name).is_some_and(|new| new.hashes == target.hashes);
            ensure!(same, "version {version} was already published with other files. Release a new version");
        }
        if offer.version >= *version {
            return Ok(false);
        }
    }
    let mut kept = HashMap::new();
    for (name, target) in targets.targets {
        if offer(&target)?.channel != channel {
            kept.insert(name, target);
        }
    }
    kept.extend(added);
    targets.targets = kept;
    feed.sign(Some(targets), keys).await?;
    Ok(true)
}

/// Signs the short-lived metadata again, and the list of releases if its key
/// is given.
pub async fn refresh(feed: &Path, root: &Path, keys: &Keys) -> Result<()> {
    let feed = Feed::open(feed, root).await?;
    let published = feed.published.as_ref().context("nothing has been published yet")?;
    let targets = keys.targets.is_some().then(|| published.targets().signed.clone());
    feed.sign(targets, keys).await
}

/// Fails while there is still time to renew what only a person can sign.
pub async fn expiry(feed: &Path, root: &Path) -> Result<()> {
    let feed = Feed::open(feed, root).await?;
    let limit = Timestamp::now() + DAY * WARNING_DAYS;
    let published = feed.published.context("nothing has been published yet")?;
    let targets = published.targets().signed.expires;
    ensure!(targets > limit, "the list of releases expires on {targets}. Renew it with its key");
    ensure!(feed.root.expires > limit, "the root expires on {}. Publish a new one", feed.root.expires);
    Ok(())
}

struct Feed {
    metadata: PathBuf,
    root: Root,
    root_bytes: Vec<u8>,
    /// The root that the published metadata was signed under.
    trusted: Vec<u8>,
    published: Option<Repository>,
}

impl Feed {
    async fn open(feed: &Path, root: &Path) -> Result<Self> {
        let metadata = std::path::absolute(feed)?.join("metadata");
        fs::create_dir_all(&metadata)?;
        let root_bytes = fs::read(root).context("the root cannot be read")?;
        let root = serde_json::from_slice::<Signed<Root>>(&root_bytes)?.signed;
        ensure!(root.consistent_snapshot, "the root must use consistent snapshots");
        let version = root.version.get();

        let numbered = |n: u64| metadata.join(format!("{n}.root.json"));
        ensure!(!numbered(version + 1).exists(), "the feed has a newer root than this one");
        if !metadata.join("timestamp.json").exists() {
            let trusted = root_bytes.clone();
            return Ok(Self { metadata, root, root_bytes, trusted, published: None });
        }
        // Metadata from before a rotation is only valid under the earlier
        // root. `sign` proves that this one follows from it.
        let trusted = if numbered(version).exists() { version } else { version - 1 };
        let trusted = fs::read(numbered(trusted)).context("the feed lacks the root before this one")?;
        ensure!(!numbered(version).exists() || trusted == root_bytes, "the feed has another root");
        let published = load(&metadata, &trusted, ExpirationEnforcement::Unsafe)
            .await
            .context("the published metadata is not valid")?;
        Ok(Self { metadata, root, root_bytes, trusted, published: Some(published) })
    }

    /// Writes the next version of the metadata. Without `targets` the list of
    /// releases stays as it is.
    async fn sign(&self, targets: Option<Targets>, keys: &Keys) -> Result<()> {
        let holder = KeyHolder::Root(self.root.clone());
        let rng = SystemRandom::new();
        let source = |path: &PathBuf| Box::new(LocalKeySource { path: path.clone() }) as Box<dyn KeySource>;
        let online = [source(&keys.online)];
        let now = Timestamp::now();
        let next = |current: Option<NonZeroU64>| current.map_or(NonZeroU64::MIN, |v| v.saturating_add(1));
        let before = self.published.as_ref();

        let (targets_bytes, targets_version) = match targets {
            Some(mut targets) => {
                targets.version = next(before.map(|r| r.targets().signed.version));
                targets.expires = now + DAY * TARGETS_DAYS;
                let version = targets.version;
                let key = keys.targets.as_ref().context("the targets key is missing")?;
                let signed = SignedRole::new(targets, &holder, &[source(key)], &rng).await?;
                (signed.buffer().clone(), version)
            }
            None => {
                let version = before.context("nothing has been published yet")?.targets().signed.version;
                (fs::read(self.metadata.join(format!("{version}.targets.json")))?, version)
            }
        };

        let version = next(before.map(|r| r.snapshot().signed.version));
        let mut snapshot = Snapshot::new(SPEC.into(), version, now + DAY * ONLINE_DAYS);
        snapshot.meta.insert("targets.json".into(), describe(&targets_bytes, targets_version));
        let snapshot = SignedRole::new(snapshot, &holder, &online, &rng).await?;

        let timestamp_version = next(before.map(|r| r.timestamp().signed.version));
        let mut timestamp = TimestampRole::new(SPEC.into(), timestamp_version, now + DAY * ONLINE_DAYS);
        timestamp.meta.insert("snapshot.json".into(), describe(snapshot.buffer(), version));
        let timestamp = SignedRole::new(timestamp, &holder, &online, &rng).await?;

        // Readers start at the timestamp, so it comes last.
        for (name, bytes) in [
            (format!("{}.root.json", self.root.version), &self.root_bytes),
            (format!("{targets_version}.targets.json"), &targets_bytes),
            (format!("{version}.snapshot.json"), snapshot.buffer()),
            ("timestamp.json".into(), timestamp.buffer()),
        ] {
            fs::write(self.metadata.join(name), bytes)?;
        }
        // New and existing installations must both accept it.
        for root in [&self.root_bytes, &self.trusted] {
            load(&self.metadata, root, ExpirationEnforcement::Safe)
                .await
                .context("the new metadata is not valid. Do not publish it")?;
        }
        Ok(())
    }
}

fn describe(bytes: &[u8], version: NonZeroU64) -> Metafile {
    let sha256 = digest::digest(&digest::SHA256, bytes).as_ref().to_vec().into();
    Metafile {
        hashes: Some(Hashes { sha256, _extra: HashMap::new() }),
        length: Some(bytes.len() as u64),
        version,
        _extra: HashMap::new(),
    }
}

async fn load(metadata: &Path, root: &[u8], expiry: ExpirationEnforcement) -> Result<Repository> {
    let url = Url::from_directory_path(metadata).ok().context("the feed path is not valid")?;
    Ok(RepositoryLoader::new(&root, url.clone(), url).expiration_enforcement(expiry).load().await?)
}

pub async fn check(url: &str, root: &Path, expected: Option<&Version>) -> Result<()> {
    let root = fs::read(root).context("the root cannot be read")?;
    let expected_on =
        expected.map(|v| if v.pre.is_empty() { UpdateChannel::Stable } else { UpdateChannel::Beta });
    for (os, arch) in PLATFORMS {
        for channel in [UpdateChannel::Stable, UpdateChannel::Beta] {
            let data = tempfile::tempdir()?;
            let config = Config {
                feed: Some(frameport_update::Feed::new(root.clone(), url, None)?),
                current_version: Version::new(0, 0, 0),
                os: os.into(),
                arch: arch.into(),
                data_dir: data.path().to_owned(),
                install_path: None,
                installer_args: vec![],
            };
            let updater = Updater::new(config, Arc::new(SystemVerifier::new(None)))?;
            let offered = match updater.check(channel).await? {
                CheckOutcome::Available { release, .. } => Some(release.version),
                CheckOutcome::UpToDate => None,
                CheckOutcome::Offline | CheckOutcome::NotConfigured => bail!("the feed cannot be reached"),
            };
            let shown = offered.as_ref().map_or("nothing".into(), Version::to_string);
            println!("{os} {arch} {channel:?}: {shown}");
            if expected_on == Some(channel) {
                ensure!(offered.as_ref() == expected, "{os} is not offered the new version");
            }
        }
    }
    Ok(())
}

/// Never use these for a real feed: one key signs the root.
pub async fn test_keys(out: &Path) -> Result<()> {
    fs::create_dir_all(out)?;
    create_keys(out, &["root"], NonZeroU64::MIN).await
}

/// Creates the keys of a real feed. Two of the three root keys sign a root, so
/// one that is lost or stolen is not the end.
pub async fn new_keys(out: &Path) -> Result<()> {
    let mut folder = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut folder, 0o700);
    folder.create(out).context("the folder for the keys must be new")?;
    create_keys(out, &["root-1", "root-2", "root-3"], NonZeroU64::new(2).expect("two is not zero")).await
}

async fn create_keys(out: &Path, root_keys: &[&str], threshold: NonZeroU64) -> Result<()> {
    let mut keys = HashMap::new();
    let mut ids = HashMap::new();
    for name in root_keys.iter().chain(&["targets", "online"]) {
        let private = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new())?;
        write_private(&out.join(format!("{name}.key")), private.as_ref())?;
        let public = parse_keypair(private.as_ref())?.tuf_key();
        let id = public.key_id()?;
        keys.insert(id.clone(), public);
        ids.insert(*name, id);
    }
    let role = |names: &[&str], threshold| RoleKeys {
        keyids: names.iter().map(|name| ids[name].clone()).collect(),
        threshold,
        _extra: HashMap::new(),
    };
    let one = NonZeroU64::MIN;
    let root = Root {
        spec_version: SPEC.into(),
        consistent_snapshot: true,
        version: one,
        expires: Timestamp::now() + DAY * ROOT_DAYS,
        keys,
        roles: HashMap::from([
            (RoleType::Root, role(root_keys, threshold)),
            (RoleType::Targets, role(&["targets"], one)),
            (RoleType::Snapshot, role(&["online"], one)),
            (RoleType::Timestamp, role(&["online"], one)),
        ]),
        _extra: HashMap::new(),
    };
    let signers: Vec<_> = root_keys.iter().map(|name| out.join(format!("{name}.key"))).collect();
    fs::write(out.join("root.json"), sign_root(root, &signers).await?)?;
    Ok(())
}

fn write_private(path: &Path, key: &[u8]) -> Result<()> {
    let mut options = fs::File::options();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path).context("a key file cannot be created")?.write_all(key)?;
    Ok(())
}

/// Replaces the root with its next version, which is valid for another year.
pub async fn renew_root(path: &Path, signers: &[PathBuf]) -> Result<()> {
    let current: Signed<Root> = serde_json::from_slice(&fs::read(path).context("the root cannot be read")?)?;
    current.signed.verify_role(&current).context("the current root is not valid")?;
    let mut root = current.signed;
    root.version = root.version.saturating_add(1);
    root.expires = Timestamp::now() + DAY * ROOT_DAYS;
    fs::write(path, sign_root(root, signers).await?)?;
    Ok(())
}

async fn sign_root(root: Root, signers: &[PathBuf]) -> Result<Vec<u8>> {
    let sources: Vec<_> = signers
        .iter()
        .map(|path| Box::new(LocalKeySource { path: path.clone() }) as Box<dyn KeySource>)
        .collect();
    let signed = SignedRole::new(root.clone(), &KeyHolder::Root(root), &sources, &SystemRandom::new())
        .await
        .context("the root cannot be signed with these keys")?;
    let bytes = signed.buffer().clone();
    let check: Signed<Root> = serde_json::from_slice(&bytes)?;
    check.signed.verify_role(&check).context("these keys are not enough to sign the root")?;
    Ok(bytes)
}
