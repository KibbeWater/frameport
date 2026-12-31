//! Command-line definitions. `describe` and the command reference are
//! generated from these, so every argument needs a help text.

use clap::{
    ArgGroup, Args, Parser, Subcommand, ValueEnum,
    builder::{PossibleValuesParser, TypedValueParser},
};
use frameport_core::{ApprovalId, BatchId, Cursor, JobId, api::ImportKind, job::JobState, peer::Permission};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::path::PathBuf;

/// Queue Minecraft Flashback renders and receive verified footage.
///
/// Every command is non-interactive. Results go to stdout, diagnostics to
/// stderr. Commands start the background service when they need it.
#[derive(Debug, Parser)]
#[command(name = "frameport", version, max_term_width = 100)]
pub struct Cli {
    /// Print one JSON value on stdout. Errors are printed as `{"error": ...}`
    #[arg(long, global = true)]
    pub json: bool,
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Show the queue, roles and current problems
    Status,
    /// Inspect the machines that can render
    #[command(subcommand)]
    Workers(Workers),
    /// Show live renderers, encoders, extensions, permissions and profiles
    Capabilities,
    /// Manage reproducible Minecraft environments
    #[command(subcommand)]
    Profiles(Profiles),
    /// Bring local mods and packs into Frameport
    #[command(subcommand)]
    Assets(Assets),
    /// Search and pin Modrinth releases. Uses the network
    #[command(subcommand)]
    Catalog(Catalog),
    /// Check a shot or batch manifest without rendering
    ///
    /// Without `--worker` this works offline and does not need the service.
    /// Checks that could not run are listed under `unverified`.
    Validate(Validate),
    /// Queue a shot or batch. Repeating an identical submission is safe
    ///
    /// The manifest is a batch when it has a `shots` field. The request and its
    /// inputs are recorded durably before this returns.
    Submit(Submit),
    /// Inspect and control single shots
    #[command(subcommand)]
    Jobs(Jobs),
    /// Control shots that were submitted together
    #[command(subcommand)]
    Batches(Batches),
    /// Pause or resume dispatch
    #[command(subcommand)]
    Queue(Queue),
    /// Pair machines and manage what they may do
    #[command(subcommand)]
    Devices(Devices),
    /// Review content that needs permission on this machine
    #[command(subcommand)]
    Approvals(Approvals),
    /// Inspect and trim stored inputs
    #[command(subcommand)]
    Cache(Cache),
    /// Read and change settings of this machine
    #[command(subcommand)]
    Settings(Settings),
    /// Prepare diagnostics for sharing
    #[command(subcommand)]
    Support(Support),
    /// Control the background service
    #[command(subcommand)]
    Service(Service),
    /// Follow a job or batch until it ends, one event per line
    ///
    /// Finished targets report their outcome at once. A lost connection is
    /// resumed from the last event. Ctrl-C, a closed pipe or `--timeout` only
    /// stop the observer. The render continues.
    Watch(Watch),
    /// Install the agent skill for Codex and Claude Code
    #[command(subcommand)]
    Skills(Skills),
    /// Describe commands, arguments, exit codes and schemas
    Describe(Describe),
    /// Print a JSON Schema, or list the available ones
    Schema(Schema),
    /// Serve the local MCP tools on stdin and stdout
    Mcp,
}

#[derive(Debug, Subcommand)]
pub enum Workers {
    /// List workers and whether they are connected
    List,
    /// Block until a worker is connected, then print it like `list` does
    Wait {
        /// Device name, device ID or `local`
        worker: String,
        /// Stop waiting after this many seconds
        #[arg(long, value_name = "SECONDS", value_parser = clap::value_parser!(u64).range(1..))]
        timeout: Option<u64>,
    },
}

#[derive(Debug, Subcommand)]
pub enum Profiles {
    /// List the newest revision of each profile
    List,
    /// Show one profile
    Show {
        /// Profile name or ID
        profile: String,
    },
    /// Create a profile from an editable preset
    Create {
        /// Name of the new profile. Defaults to the preset's name
        name: Option<String>,
        /// Starting point
        #[arg(long)]
        preset: Preset,
    },
    /// Save a profile document. Changed content becomes a new revision
    Save {
        /// JSON file that matches the `profile` schema
        file: PathBuf,
    },
    /// Report what a worker needs before it can use a profile
    Diff(ProfileOnWorker),
    /// Send a profile to a worker and activate it
    Sync(ProfileOnWorker),
    /// Show the presets and options of a profile's shader pack
    ///
    /// Includes what Euphoria Patches adds, if the profile has that mod.
    Shader {
        /// Profile name or ID
        profile: String,
        /// Read values from an Iris settings file, the .txt next to a pack
        #[arg(long, value_name = "FILE")]
        settings: Option<PathBuf>,
        /// Save these values in the profile instead of its preset and options
        #[arg(long, requires = "settings")]
        save: bool,
    },
    /// Delete a profile that no job uses
    Delete {
        /// Profile name or ID
        profile: String,
    },
}

#[derive(Debug, Args)]
pub struct ProfileOnWorker {
    /// Profile name or ID
    pub profile: String,
    /// Worker name or ID, or `local`
    #[arg(long)]
    pub worker: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum Preset {
    /// 540 x 960 at 15 fps, for checking framing
    Preview,
    /// 1080 x 1920 at 60 fps, for final footage
    Cinematic,
}

#[derive(Debug, Subcommand)]
pub enum Assets {
    /// Copy a mod, shader pack or resource pack into the object store
    Import {
        /// JAR, ZIP or unpacked folder
        path: PathBuf,
        /// What the file is
        #[arg(long, value_parser = import_kind())]
        kind: ImportKind,
    },
}

#[derive(Debug, Subcommand)]
pub enum Catalog {
    /// Search for projects
    Search {
        /// Words to search for
        query: String,
        /// Kind of project
        #[arg(long, value_parser = import_kind(), default_value = "mod")]
        kind: ImportKind,
        /// Minecraft version that must be supported
        #[arg(long)]
        minecraft: String,
    },
    /// Download a pinned release, for mods with their dependencies
    ///
    /// What a shader or resource pack requires is listed as a warning.
    Resolve {
        /// Project ID from `catalog search`
        project: String,
        /// Kind of project
        #[arg(long, value_parser = import_kind(), default_value = "mod")]
        kind: ImportKind,
        /// Exact version ID. Defaults to the newest compatible release
        #[arg(long)]
        version: Option<String>,
        /// Minecraft version that must be supported
        #[arg(long)]
        minecraft: String,
    },
}

#[derive(Debug, Args)]
pub struct Validate {
    /// Shot or batch manifest. Relative inputs resolve against its directory
    pub file: PathBuf,
    /// Also check against this worker, or every worker with `any`. Uses the service
    #[arg(long)]
    pub worker: Option<String>,
    /// Also check this directory for files that are in the way
    #[arg(long)]
    pub output: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct Submit {
    /// Shot or batch manifest. Relative inputs resolve against its directory
    pub file: PathBuf,
    /// Worker name or ID, `local`, or `any` for the next free worker. Defaults to the only worker, or
    /// `any` when there are several
    #[arg(long)]
    pub worker: Option<String>,
    /// Directory on this machine for the finished files
    #[arg(long)]
    pub output: PathBuf,
    /// Scope for `external_id`. Defaults to the manifest's directory
    #[arg(long)]
    pub project: Option<String>,
}

#[derive(Debug, Subcommand)]
pub enum Jobs {
    /// Show one job
    Get {
        /// Job ID
        job: JobId,
    },
    /// List jobs, oldest first
    List {
        /// Only members of this batch
        #[arg(long)]
        batch: Option<BatchId>,
        /// Only these states. Repeat or separate with commas
        #[arg(long, value_delimiter = ',', value_parser = job_state())]
        state: Vec<JobState>,
        /// Only this caller-chosen ID
        #[arg(long)]
        external_id: Option<String>,
        /// Only this project scope
        #[arg(long)]
        project: Option<String>,
        /// Only the newest jobs, up to this many
        #[arg(long)]
        limit: Option<u32>,
    },
    /// Ask for a job to stop. Returns before the worker confirms
    Cancel {
        /// Job ID
        job: JobId,
    },
    /// Queue a new attempt of a failed or cancelled job
    Retry {
        /// Job ID
        job: JobId,
    },
    /// Copy a finished result to another directory
    Fetch {
        /// Job ID
        job: JobId,
        /// Destination directory on this machine
        #[arg(long)]
        output: PathBuf,
    },
    /// Print the log of each attempt
    Logs {
        /// Job ID
        job: JobId,
        /// Only this attempt
        #[arg(long)]
        attempt: Option<u32>,
    },
    /// Block until a job or batch ends, then print its final event
    Wait {
        #[command(flatten)]
        target: Target,
        /// Stop waiting after this many seconds. The render continues
        #[arg(long, value_name = "SECONDS", value_parser = clap::value_parser!(u64).range(1..))]
        timeout: Option<u64>,
    },
}

#[derive(Debug, Args)]
#[group(id = "target", required = true, multiple = false)]
pub struct Target {
    /// Job ID
    pub job: Option<JobId>,
    /// Batch ID, instead of a job
    #[arg(long, value_name = "ID")]
    pub batch: Option<BatchId>,
}

#[derive(Debug, Subcommand)]
pub enum Batches {
    /// Queue new attempts for failed and cancelled members only
    RetryFailed {
        /// Batch ID
        batch: BatchId,
    },
}

#[derive(Debug, Subcommand)]
pub enum Queue {
    /// Stop dispatching. The active shot finishes
    Pause,
    /// Start dispatching again
    Resume,
}

#[derive(Debug, Subcommand)]
pub enum Devices {
    /// Print this device's public ID
    Identity,
    /// Show an internet invitation or read one from standard input
    Internet {
        /// Publish an invitation on this worker
        #[arg(long)]
        listen: bool,
    },
    /// List the devices of your network and whether they are connected
    List,
    /// Look for devices on the local network. Finding one grants nothing
    Discover,
    /// Add a device to your network using a short code
    ///
    /// Run with `--listen` on one device. Enter its address and code on the
    /// other one. Each side joins every device the other one already trusts.
    #[command(group = ArgGroup::new("mode").required(true))]
    Pair {
        /// Address of the listening device, as host:port
        #[arg(group = "mode", requires = "code")]
        address: Option<String>,
        /// Code shown on the listening device
        #[arg(long, requires = "address", conflicts_with_all = ["listen", "cancel"])]
        code: Option<String>,
        /// Show a code here and wait for the other device in the background
        #[arg(long, group = "mode")]
        listen: bool,
        /// Stop listening
        #[arg(long, group = "mode")]
        cancel: bool,
    },
    /// Remove a device from your network. Every member disconnects it
    Revoke {
        /// Device ID or unique name
        device: String,
    },
    /// Show or change what a paired device may do here
    Permissions {
        /// Device ID or unique name
        device: String,
        /// Allow without asking. Repeatable
        #[arg(long, value_name = "PERMISSION", value_parser = permission())]
        allow: Vec<Permission>,
        /// Ask for local approval each time. Repeatable
        #[arg(long, value_name = "PERMISSION", value_parser = permission())]
        ask: Vec<Permission>,
        /// Refuse. Repeatable
        #[arg(long, value_name = "PERMISSION", value_parser = permission())]
        deny: Vec<Permission>,
    },
}

#[derive(Debug, Subcommand)]
pub enum Approvals {
    /// List requests that wait for a decision
    List {
        /// Include decided requests
        #[arg(long)]
        all: bool,
    },
    /// Allow the content. Check its source, version and digest first
    Approve {
        /// Approval ID
        approval: ApprovalId,
    },
    /// Refuse the content
    Deny {
        /// Approval ID
        approval: ApprovalId,
    },
}

#[derive(Debug, Subcommand)]
pub enum Cache {
    /// Show stored bytes, pinned bytes and the limit
    Info,
    /// Remove the least recently used objects that nothing needs
    Evict {
        /// Stop once the cache is this small
        #[arg(long, value_name = "BYTES")]
        target_bytes: u64,
    },
}

#[derive(Debug, Subcommand)]
pub enum Settings {
    /// Print all settings, or one of them
    Get {
        /// Setting name, for example `roles.worker`
        key: Option<String>,
    },
    /// Change one setting
    Set {
        /// Setting name, for example `idle_timeout_seconds`
        key: String,
        /// JSON value. Text needs no quotes
        value: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum Support {
    /// Print the redacted support bundle. Nothing is sent
    Preview,
}

#[derive(Debug, Subcommand)]
pub enum Service {
    /// Run the service in the foreground. Other commands do this for you
    Run,
    /// Show whether the service is running. Never starts it
    Status,
    /// Finish the active shot, then stop the service
    Stop {
        /// Stop now. Active work is recovered on the next start
        #[arg(long)]
        now: bool,
    },
}

#[derive(Debug, Args)]
pub struct Watch {
    #[command(flatten)]
    pub target: Target,
    /// Print each event as one JSON line. A final error goes to stderr
    #[arg(long)]
    pub jsonl: bool,
    /// Resume after this event, the `cursor` of the last one handled
    #[arg(long, value_name = "CURSOR")]
    pub after: Option<Cursor>,
    /// Print only finished shots and the batch summary
    #[arg(long, conflicts_with = "progress")]
    pub terminal_only: bool,
    /// Include rate-limited progress. Do not resume from its cursor
    #[arg(long)]
    pub progress: bool,
    /// Stop watching after this many seconds. The render continues
    #[arg(long, value_name = "SECONDS", value_parser = clap::value_parser!(u64).range(1..))]
    pub timeout: Option<u64>,
}

#[derive(Debug, Subcommand)]
pub enum Skills {
    /// Install the skill. Keeps files that you wrote or edited
    Install(SkillChange),
    /// Compare installed files with this version of Frameport
    Status(SkillPlace),
    /// Update installed skills. Keeps files that you edited
    Update(SkillChange),
    /// Remove installed files that were not edited
    Uninstall {
        #[command(flatten)]
        place: SkillPlace,
        /// Show what would change without writing
        #[arg(long)]
        dry_run: bool,
    },
}

#[derive(Debug, Args)]
pub struct SkillChange {
    #[command(flatten)]
    pub place: SkillPlace,
    /// Show what would change without writing
    #[arg(long)]
    pub dry_run: bool,
    /// Also replace files that you wrote or edited
    #[arg(long)]
    pub force: bool,
}

#[derive(Clone, Copy, Debug, Args)]
pub struct SkillPlace {
    /// Agent to install for
    #[arg(long, default_value = "both")]
    pub target: SkillTarget,
    /// Current directory, or every project of this user
    #[arg(long, default_value = "project")]
    pub scope: SkillScope,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum SkillTarget {
    /// `.agents/skills/frameport`
    Codex,
    /// `.claude/skills/frameport`
    Claude,
    /// Both directories
    Both,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SkillScope {
    /// The current directory
    Project,
    /// The home directory
    User,
}

#[derive(Debug, Args)]
pub struct Describe {
    /// Only this command or group, for example `jobs list`
    pub command: Vec<String>,
    /// Print the command reference as Markdown
    #[arg(long, hide = true)]
    pub markdown: bool,
}

#[derive(Debug, Args)]
pub struct Schema {
    /// Schema name, for example `shot` or `jobs.get`
    pub name: Option<String>,
}

/// Accepts exactly the spellings used in JSON.
fn json_enum<T>(values: &'static [&'static str]) -> impl TypedValueParser<Value = T>
where
    T: DeserializeOwned + Clone + Send + Sync + 'static,
{
    PossibleValuesParser::new(values).try_map(|v| serde_json::from_value::<T>(v.into()))
}

fn import_kind() -> impl TypedValueParser<Value = ImportKind> {
    json_enum(&["mod", "shader", "resource_pack"])
}

fn permission() -> impl TypedValueParser<Value = Permission> {
    json_enum(&["submit_renders", "sync_resource_packs", "sync_shaders", "change_settings", "install_mods"])
}

fn job_state() -> impl TypedValueParser<Value = JobState> {
    json_enum(&[
        "queued",
        "waiting_for_worker",
        "paused",
        "transferring",
        "preparing",
        "rendering",
        "validating",
        "returning",
        "cancelling",
        "completed",
        "failed",
        "cancelled",
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn documented_command_lines_are_accepted() {
        for line in [
            "status --json",
            "workers list --json",
            "workers wait desktop --timeout 60 --json",
            "capabilities --json",
            "profiles list",
            "profiles show cinematic",
            "profiles create --preset preview",
            "profiles create mine --preset cinematic",
            "profiles save profile.json",
            "profiles diff cinematic --worker desktop --json",
            "profiles sync cinematic --worker desktop --json",
            "profiles shader cinematic --json",
            "profiles shader cinematic --settings pack.txt --save",
            "profiles delete cinematic",
            "assets import pack.zip --kind resource_pack",
            "catalog search sodium --minecraft 26.3",
            "catalog resolve AANobbMI --minecraft 26.3",
            "catalog resolve HVnmMxH1 --kind shader --minecraft 26.3",
            "validate shot.json --worker desktop --json",
            "submit shot.json --worker desktop --output ./renders --json",
            "submit shot.json --worker desktop --output ./renders --project film",
            "jobs get job_8421 --json",
            "jobs list --batch batch_42 --state failed,cancelled --external-id a",
            "jobs cancel job_8421",
            "jobs retry job_8421",
            "jobs fetch job_8421 --output ./copy",
            "jobs logs job_8421 --json",
            "jobs wait job_8421 --timeout 600 --json",
            "watch job_8421 --jsonl",
            "watch --batch batch_42 --terminal-only --jsonl",
            "watch --batch batch_42 --after evt_391 --terminal-only --jsonl",
            "watch job_8421 --progress --timeout 5",
            "batches retry-failed batch_42",
            "queue pause",
            "queue resume",
            "devices list",
            "devices identity",
            "devices internet",
            "devices internet --listen",
            "devices discover",
            "devices pair --listen",
            "devices pair 192.0.2.7:4000 --code 123456",
            "devices revoke desktop",
            "devices permissions desktop",
            "approvals list",
            "approvals approve appr_1",
            "approvals deny appr_1",
            "cache info",
            "cache evict --target-bytes 0",
            "settings get",
            "settings set max_retries 3",
            "support preview",
            "service run",
            "service status",
            "service stop",
            "skills install --target both --scope project",
            "skills install --target codex --scope user --dry-run",
            "skills status",
            "skills update",
            "skills uninstall",
            "describe --json",
            "describe --markdown",
            "schema",
            "schema event",
            "mcp",
        ] {
            let args = ["frameport"].into_iter().chain(line.split(' '));
            assert!(Cli::try_parse_from(args).is_ok(), "{line}");
        }
    }

    #[test]
    fn ambiguous_command_lines_are_refused() {
        for line in [
            "watch",
            "watch job_1 --batch batch_1",
            "watch job_1 --terminal-only --progress",
            "jobs list --state done",
            "devices pair",
            "devices pair 192.0.2.7:4000",
            "devices pair --listen --code 123456",
            "submit shot.json",
        ] {
            let args = ["frameport"].into_iter().chain(line.split(' '));
            assert!(Cli::try_parse_from(args).is_err(), "{line}");
        }
    }
}
