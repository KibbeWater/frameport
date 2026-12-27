//! Loads signed metadata and picks the release that fits this installation.

use crate::{
    config::Config,
    state::{MetadataFloor, State},
    transport::{Http, Unreachable},
};
use frameport_core::{
    Error, ErrorCode, Result, Stage, Timestamp, api::UpdateChannel, paths::check_file_name,
};
use semver::Version;
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, fs};
use tough::{
    Repository, RepositoryLoader, TransportErrorKind,
    schema::{RoleType, Target},
};
use url::Url;

/// A release that passed every metadata check.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Release {
    pub version: Version,
    pub channel: UpdateChannel,
    pub size: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub release_notes_url: Option<Url>,
    #[serde(skip)]
    pub(crate) file_name: String,
    #[serde(skip)]
    pub(crate) sha256: String,
    #[serde(skip)]
    pub(crate) url: Url,
    /// When the first of the four metadata files expires, in Unix milliseconds.
    #[serde(skip)]
    pub(crate) expires: i64,
}

impl Release {
    pub(crate) fn check_fresh(&self) -> Result<()> {
        if Timestamp::now().unix_millis().is_some_and(|now| now < self.expires) {
            return Ok(());
        }
        Err(rejected("The update information has expired. Check for updates again."))
    }
}

/// The `custom` object of a TUF target.
#[derive(Deserialize)]
struct Custom {
    version: Version,
    channel: UpdateChannel,
    os: String,
    arch: String,
    release_notes_url: Option<Url>,
}

pub(crate) fn rejected(message: impl Into<String>) -> Error {
    Error::new(ErrorCode::UpdateRejected, Stage::Validate, message)
}

/// `None` means the server could not be reached.
pub(crate) async fn load(config: &Config, http: &Http, state: &mut State) -> Result<Option<Repository>> {
    let Some(feed) = &config.feed else { return Ok(None) };
    let datastore = config.updates_dir().join("metadata");
    fs::create_dir_all(&datastore)?;

    // `targets_url` is not used by `tough`: payloads go through `download`,
    // which can resume.
    let loaded = RepositoryLoader::new(&feed.root, feed.metadata_url.clone(), feed.metadata_url.clone())
        .transport(http.clone())
        .datastore(datastore)
        .load()
        .await;
    let repository = match loaded {
        Ok(repository) => repository,
        Err(e) if is_unreachable(&e) => {
            tracing::debug!(error = %e, "update check is offline");
            return Ok(None);
        }
        Err(e) => return Err(refusal(&e)),
    };

    let floor = metadata_floor(&repository);
    if !state.metadata.accepts(&floor) {
        return Err(rejected(
            "The update server offered older update information than before. Nothing was changed.",
        ));
    }
    state.accept(floor);
    Ok(Some(repository))
}

fn metadata_floor(repository: &Repository) -> MetadataFloor {
    let root = &repository.root().signed;
    let keys = |roles: &[RoleType]| {
        let mut ids: Vec<_> = roles
            .iter()
            .filter_map(|role| Some((role, root.roles.get(role)?)))
            .flat_map(|(role, keys)| keys.keyids.iter().map(move |id| format!("{role}:{}", hex::encode(id))))
            .collect();
        ids.sort();
        ids
    };
    MetadataFloor {
        root: root.version.get(),
        timestamp: repository.timestamp().signed.version.get(),
        snapshot: repository.snapshot().signed.version.get(),
        targets: repository.targets().signed.version.get(),
        online_keys: keys(&[RoleType::Timestamp, RoleType::Snapshot]),
        targets_keys: keys(&[RoleType::Targets]),
    }
}

fn is_unreachable(error: &tough::error::Error) -> bool {
    let mut cause: Option<&(dyn std::error::Error + 'static)> = Some(error);
    while let Some(e) = cause {
        if e.is::<Unreachable>() {
            return true;
        }
        cause = e.source();
    }
    false
}

fn refusal(error: &tough::error::Error) -> Error {
    use tough::error::Error as E;
    tracing::warn!(%error, "update metadata rejected");
    match error {
        E::ExpiredMetadata { role, .. } => rejected(format!(
            "The signed update information has expired ({role}). Check this computer's date, then try again later."
        )),
        E::ParseTrustedMetadata { .. } | E::VerifyTrustedMetadata { .. } => {
            Error::internal("The trust root built into this version is damaged. Reinstall Frameport.")
        }
        E::SystemTimeSteppedBackward { .. } => rejected(
            "This computer's clock is behind the time of the last update check. Correct the date and try again.",
        ),
        E::OlderMetadata { .. }
        | E::OlderSnapshotInTimestamp { .. }
        | E::SnapshotRoleRollback { .. }
        | E::SnapshotRoleMissing { .. } => {
            rejected("The update server offered older update information than before. Nothing was changed.")
        }
        E::Transport { source, .. } if source.kind() == TransportErrorKind::FileNotFound => Error::new(
            ErrorCode::ServiceUnavailable,
            Stage::Transfer,
            "The update server is missing part of its update information. Try again later.",
        ),
        E::DatastoreOpen { source, .. }
        | E::DatastoreCreate { source, .. }
        | E::DatastoreRemove { source, .. } => std::io::Error::from(source.kind()).into(),
        _ => rejected("The update information is not correctly signed. Nothing was changed."),
    }
}

/// Picks the newest release for `channel` and this platform, and refuses one
/// that is older than an earlier offer. Beta users also get stable releases.
pub(crate) fn select(
    config: &Config,
    repository: &Repository,
    channel: UpdateChannel,
    state: &mut State,
) -> Result<Option<Release>> {
    let targets = &repository.targets().signed;
    let newest = targets
        .targets
        .iter()
        .filter_map(|(name, target)| Some((name.raw(), target, custom(name.raw(), &target.custom)?)))
        .filter(|(_, _, custom)| custom.os == config.os && custom.arch == config.arch)
        .filter(|(_, _, custom)| match channel {
            // A prerelease version never counts as stable, whatever its label says.
            UpdateChannel::Stable => custom.channel == UpdateChannel::Stable && custom.version.pre.is_empty(),
            UpdateChannel::Beta => true,
        })
        .max_by(|(_, _, a), (_, _, b)| a.version.cmp_precedence(&b.version));
    let Some((name, target, custom)) = newest else { return Ok(None) };

    let highest = state.highest_mut(channel);
    if highest.as_ref().is_some_and(|h| custom.version.cmp_precedence(h).is_lt()) {
        return Err(rejected(format!(
            "The update server offered version {}, which is older than one it offered before.",
            custom.version
        )));
    }
    *highest = Some(custom.version.clone());

    if custom.version.cmp_precedence(&config.current_version).is_le() {
        return Ok(None);
    }
    release(config, repository, name, target, custom).map(Some)
}

fn custom(name: &str, custom: &HashMap<String, serde_json::Value>) -> Option<Custom> {
    let value = custom.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    serde_json::from_value(serde_json::Value::Object(value))
        .inspect_err(|error| tracing::warn!(name, %error, "ignored an update target without valid details"))
        .ok()
}

fn release(
    config: &Config,
    repository: &Repository,
    name: &str,
    target: &Target,
    custom: Custom,
) -> Result<Release> {
    let feed = config.feed.as_ref().ok_or_else(|| Error::internal("Updates are not configured."))?;
    check_file_name(name).map_err(|_| rejected("The update has a file name that is not allowed."))?;
    let sha256 = hex::encode(&target.hashes.sha256);
    let root = &repository.root().signed;
    let remote_name = if root.consistent_snapshot { format!("{sha256}.{name}") } else { name.to_owned() };
    let expires = [
        root.expires,
        repository.timestamp().signed.expires,
        repository.snapshot().signed.expires,
        repository.targets().signed.expires,
    ]
    .iter()
    .map(|t| t.as_millisecond())
    .min()
    .unwrap_or(0);

    Ok(Release {
        url: feed.target_url(&custom.version, &remote_name)?,
        version: custom.version,
        channel: custom.channel,
        size: target.length,
        release_notes_url: custom.release_notes_url.filter(|u| u.scheme() == "https"),
        file_name: name.to_owned(),
        sha256,
        expires,
    })
}
