//! Release tooling: app icons and the signed update feed.

use anyhow::Result;
use clap::{Parser, Subcommand};
use frameport_packaging::{feed, icon};
use semver::Version;
use std::path::PathBuf;

#[derive(Parser)]
enum Task {
    /// Write the icons and the pictures of the Windows installer
    Icon {
        /// The app icon
        svg: PathBuf,
        /// The side of the installer's last page
        side: PathBuf,
        out: PathBuf,
    },
    /// Work on the update feed that docs/updates.md describes
    #[command(subcommand)]
    Feed(Feed),
}

#[derive(Subcommand)]
enum Feed {
    /// Offer a release on its channel, unless the channel has a newer one
    ///
    /// Prints `advanced` or `unchanged`.
    Release {
        /// Folder that is served to users
        #[arg(long)]
        feed: PathBuf,
        /// The root that the release was built with
        #[arg(long)]
        root: PathBuf,
        #[arg(long)]
        version: Version,
        #[arg(long)]
        notes_url: Option<url::Url>,
        #[arg(long)]
        targets_key: PathBuf,
        #[arg(long)]
        online_key: PathBuf,
        /// OS:ARCH:FILE, for example `macos:aarch64:Frameport-1.2.3-macos-arm64.zip`
        #[arg(required = true)]
        payloads: Vec<feed::Payload>,
    },
    /// Sign the short-lived metadata again
    Refresh {
        #[arg(long)]
        feed: PathBuf,
        #[arg(long)]
        root: PathBuf,
        #[arg(long)]
        online_key: PathBuf,
        /// Also renew the list of releases
        #[arg(long)]
        targets_key: Option<PathBuf>,
    },
    /// Fail if the root or the list of releases expires within a month
    Expiry {
        #[arg(long)]
        feed: PathBuf,
        #[arg(long)]
        root: PathBuf,
    },
    /// Ask the published feed for updates like an installed app
    Check {
        #[arg(long)]
        url: String,
        #[arg(long)]
        root: PathBuf,
        /// Fail unless this version is offered on its channel, on every platform
        #[arg(long)]
        version: Option<Version>,
    },
    /// Write a throwaway root and keys for rehearsals
    TestKeys { out: PathBuf },
    /// Create the keys and the first root of a real feed in a new folder
    NewKeys { out: PathBuf },
    /// Make the root valid for another year, with two of the root keys
    RenewRoot {
        root: PathBuf,
        #[arg(long = "key", required = true)]
        keys: Vec<PathBuf>,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    match Task::parse() {
        Task::Icon { svg, side, out } => icon::write(&svg, &side, &out),
        Task::Feed(Feed::Release { feed, root, version, notes_url, targets_key, online_key, payloads }) => {
            let keys = feed::Keys { online: online_key, targets: Some(targets_key) };
            let release = feed::Release { version, notes_url, payloads };
            let advanced = feed::release(&feed, &root, &keys, &release).await?;
            println!("{}", if advanced { "advanced" } else { "unchanged" });
            Ok(())
        }
        Task::Feed(Feed::Refresh { feed, root, online_key, targets_key }) => {
            feed::refresh(&feed, &root, &feed::Keys { online: online_key, targets: targets_key }).await
        }
        Task::Feed(Feed::Expiry { feed, root }) => feed::expiry(&feed, &root).await,
        Task::Feed(Feed::Check { url, root, version }) => feed::check(&url, &root, version.as_ref()).await,
        Task::Feed(Feed::TestKeys { out }) => feed::test_keys(&out).await,
        Task::Feed(Feed::NewKeys { out }) => feed::new_keys(&out).await,
        Task::Feed(Feed::RenewRoot { root, keys }) => feed::renew_root(&root, &keys).await,
    }
}
