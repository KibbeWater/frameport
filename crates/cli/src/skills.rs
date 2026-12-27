//! Installs the agent skill that is built into this executable.
//!
//! A record next to the skill lists the files that were installed and their
//! digests. Files that differ from it belong to the user and are kept.

use crate::{
    args::{self, SkillPlace, SkillScope, SkillTarget},
    output::Reply,
    text,
};
use frameport_core::{Digest, Error, ErrorCode, ExitCode, Result, Stage, paths::check_relative};
use include_dir::{Dir, DirEntry, include_dir};
use schemars::JsonSchema;
use semver::Version;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
};

static EMBEDDED: Dir = include_dir!("$CARGO_MANIFEST_DIR/../../skills/frameport");
const RECORD: &str = ".frameport-install.json";
const RECORD_VERSION: u32 = 1;

/// File contents by `/`-separated path inside the skill directory.
type Bundle = BTreeMap<String, &'static [u8]>;

fn embedded() -> Bundle {
    fn collect(dir: &'static Dir, found: &mut Bundle) {
        for entry in dir.entries() {
            let name = entry.path().file_name().and_then(|n| n.to_str()).unwrap_or_default();
            match entry {
                _ if name.starts_with('.') => {}
                DirEntry::Dir(dir) => collect(dir, found),
                DirEntry::File(file) => {
                    let parts: Vec<_> = file.path().iter().map(|p| p.to_string_lossy()).collect();
                    found.insert(parts.join("/"), file.contents());
                }
            }
        }
    }
    let mut found = Bundle::new();
    collect(&EMBEDDED, &mut found);
    found
}

/// What was installed, saved as JSON inside the skill directory.
#[derive(Debug, Serialize, Deserialize)]
struct Record {
    schema_version: u32,
    /// The Frameport version that installed the skill.
    version: Version,
    files: BTreeMap<String, Digest>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct SkillsReport {
    pub cli_version: String,
    pub scope: SkillScope,
    /// Nothing was written.
    pub dry_run: bool,
    pub installations: Vec<Installation>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct Installation {
    /// `codex` or `claude`.
    pub agent: String,
    /// Relative to the current directory, or to the home directory after `~`.
    pub path: String,
    pub state: InstallState,
    pub installed_version: Option<String>,
    /// How to bring the skill in line with this version of Frameport.
    pub next_step: Option<String>,
    pub files: Vec<FileReport>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum InstallState {
    NotInstalled,
    Current,
    /// Files are missing or from an older version.
    Outdated,
    /// Installed by a newer version than this one.
    Newer,
    /// Current, except for files that the user edited.
    Edited,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct FileReport {
    pub path: String,
    pub state: FileState,
    /// What this command did, or would do in a dry run.
    pub change: Option<Change>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FileState {
    /// Same as in this version.
    Current,
    /// Unchanged since an older version installed it.
    Outdated,
    /// Installed by an older version and no longer part of the skill.
    Obsolete,
    /// Changed after it was installed.
    Edited,
    /// Not installed by Frameport, and different.
    Foreign,
    Missing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Change {
    None,
    Create,
    Update,
    Replace,
    Remove,
    /// Left alone because it is the user's.
    Keep,
}

#[derive(Clone, Copy)]
enum Action {
    Status,
    Install,
    Update,
    Uninstall,
}

struct Agent {
    name: &'static str,
    skills_dir: &'static str,
}

const CODEX: Agent = Agent { name: "codex", skills_dir: ".agents/skills" };
const CLAUDE: Agent = Agent { name: "claude", skills_dir: ".claude/skills" };

pub fn run(command: args::Skills) -> Result<Reply> {
    let (action, place, dry_run, force) = match command {
        args::Skills::Status(place) => (Action::Status, place, false, false),
        args::Skills::Install(c) => (Action::Install, c.place, c.dry_run, c.force),
        args::Skills::Update(c) => (Action::Update, c.place, c.dry_run, c.force),
        args::Skills::Uninstall { place, dry_run } => (Action::Uninstall, place, dry_run, false),
    };
    let base = match place.scope {
        SkillScope::Project => std::env::current_dir()?,
        SkillScope::User => std::env::home_dir()
            .filter(|home| home.is_absolute())
            .ok_or_else(|| Error::invalid("No home directory was found for this user."))?,
    };
    let version = Version::parse(env!("CARGO_PKG_VERSION"))
        .map_err(|e| Error::internal(format!("This build has a bad version: {e}")))?;
    let installer = Installer { bundle: embedded(), version, base, place, dry_run, force };
    let report = installer.run(action)?;
    // Without its own files the skill does not work as described.
    let blocked = report.installations.iter().flat_map(|i| &i.files).any(|f| {
        f.state == FileState::Foreign
            && f.change == Some(Change::Keep)
            && !matches!(action, Action::Uninstall)
    });
    let reply = Reply::new(&report, describe(&report))?;
    Ok(if blocked { reply.exit(ExitCode::Conflict) } else { reply })
}

struct Installer {
    bundle: Bundle,
    version: Version,
    base: PathBuf,
    place: SkillPlace,
    dry_run: bool,
    force: bool,
}

/// One skill directory as it is on disk.
struct Found {
    record: Option<Record>,
    files: BTreeMap<String, FileState>,
}

impl Installer {
    fn run(&self, action: Action) -> Result<SkillsReport> {
        let agents = match self.place.target {
            SkillTarget::Codex => vec![CODEX],
            SkillTarget::Claude => vec![CLAUDE],
            SkillTarget::Both => vec![CODEX, CLAUDE],
        };
        let mut found = Vec::new();
        for agent in &agents {
            let dir = self.base.join(agent.skills_dir).join("frameport");
            found.push((agent, self.inspect(&dir)?, dir));
        }
        let installs = matches!(action, Action::Install | Action::Update);
        let installed = |f: &Found| f.record.is_some();
        if matches!(action, Action::Update) && !found.iter().any(|(_, f, _)| installed(f)) {
            return Err(Error::new(
                ErrorCode::NotFound,
                Stage::Request,
                "The Frameport skill is not installed here. Run `frameport skills install`.",
            ));
        }
        // Checked for all directories before the first one changes.
        let newer = found.iter().filter_map(|(_, f, _)| f.record.as_ref()).find(|r| r.version > self.version);
        if let Some(record) = newer.filter(|_| installs && !self.force) {
            return Err(Error::new(
                ErrorCode::InvalidState,
                Stage::Request,
                "The installed skill is from a newer Frameport. Update Frameport, or use --force to go back.",
            )
            .versions(record.version.to_string(), self.version.to_string()));
        }
        let mut installations = Vec::new();
        for (agent, before, dir) in found {
            let changes = match action {
                Action::Install => Some(self.install(&dir, &before)?),
                Action::Update if installed(&before) => Some(self.install(&dir, &before)?),
                Action::Uninstall if installed(&before) => Some(self.uninstall(&dir, &before)?),
                _ => None,
            };
            let after = if self.dry_run { &before } else { &self.inspect(&dir)? };
            installations.push(self.report(agent, &before, after, changes));
        }
        Ok(SkillsReport {
            cli_version: self.version.to_string(),
            scope: self.place.scope,
            dry_run: self.dry_run,
            installations,
        })
    }

    fn inspect(&self, dir: &Path) -> Result<Found> {
        let record = read_record(dir).or_else(|e| if self.force { Ok(None) } else { Err(e) })?;
        let recorded = record.as_ref().map(|r| &r.files);
        let names: BTreeSet<&String> =
            self.bundle.keys().chain(recorded.into_iter().flat_map(BTreeMap::keys)).collect();
        let mut files = BTreeMap::new();
        for name in names {
            let ours = self.bundle.get(name).map(|content| Digest::of(content));
            let recorded = recorded.and_then(|files| files.get(name));
            let on_disk = read_inside(dir, name)?.map(|content| Digest::of(&content));
            let state = match (on_disk, ours, recorded) {
                (None, None, _) => continue,
                (None, Some(_), _) => FileState::Missing,
                (Some(disk), Some(ours), _) if disk == ours => FileState::Current,
                (Some(_), _, None) => FileState::Foreign,
                (Some(disk), ours, Some(recorded)) if disk == *recorded => {
                    if ours.is_some() {
                        FileState::Outdated
                    } else {
                        FileState::Obsolete
                    }
                }
                _ => FileState::Edited,
            };
            files.insert(name.clone(), state);
        }
        Ok(Found { record, files })
    }

    /// A crash at any point leaves files that a repeated call recognizes.
    fn install(&self, dir: &Path, found: &Found) -> Result<BTreeMap<String, Change>> {
        let changes: BTreeMap<String, Change> = found
            .files
            .iter()
            .map(|(name, state)| {
                let change = match state {
                    FileState::Current => Change::None,
                    FileState::Missing => Change::Create,
                    FileState::Outdated => Change::Update,
                    FileState::Obsolete => Change::Remove,
                    FileState::Edited | FileState::Foreign if !self.force => Change::Keep,
                    // Edited, and no longer part of the skill.
                    _ if !self.bundle.contains_key(name) => Change::Remove,
                    _ => Change::Replace,
                };
                (name.clone(), change)
            })
            .collect();
        if self.dry_run {
            return Ok(changes);
        }
        let mut files = found.record.as_ref().map(|r| r.files.clone()).unwrap_or_default();
        let content = |name: &String| self.bundle.get(name).copied().unwrap_or_default();
        // New files are recorded first, so they are known if this is interrupted.
        for (name, _) in changes.iter().filter(|(_, c)| **c == Change::Create) {
            files.insert(name.clone(), Digest::of(content(name)));
        }
        self.write_record(dir, &files)?;
        for (name, change) in &changes {
            match change {
                Change::Create => write_inside(dir, name, content(name), false)?,
                Change::Update | Change::Replace => {
                    write_inside(dir, name, content(name), true)?;
                    files.insert(name.clone(), Digest::of(content(name)));
                }
                Change::Remove => {
                    remove_inside(dir, name)?;
                    files.remove(name);
                }
                // Left by an interrupted update.
                Change::None if files.contains_key(name) => {
                    files.insert(name.clone(), Digest::of(content(name)));
                }
                Change::None | Change::Keep => {}
            }
        }
        files.retain(|name, _| changes.contains_key(name));
        self.write_record(dir, &files)?;
        Ok(changes)
    }

    fn uninstall(&self, dir: &Path, found: &Found) -> Result<BTreeMap<String, Change>> {
        let recorded = |name| found.record.as_ref().is_some_and(|r| r.files.contains_key(name));
        let mut changes = BTreeMap::new();
        for (name, state) in &found.files {
            let change = match state {
                FileState::Missing => continue,
                FileState::Edited | FileState::Foreign => Change::Keep,
                _ if !recorded(name) => Change::Keep,
                _ => Change::Remove,
            };
            if change == Change::Remove && !self.dry_run {
                remove_inside(dir, name)?;
            }
            changes.insert(name.clone(), change);
        }
        if !self.dry_run {
            remove_inside(dir, RECORD)?;
        }
        Ok(changes)
    }

    fn write_record(&self, dir: &Path, files: &BTreeMap<String, Digest>) -> Result<()> {
        let record =
            Record { schema_version: RECORD_VERSION, version: self.version.clone(), files: files.clone() };
        write_inside(dir, RECORD, format!("{}\n", text::json(&record)).as_bytes(), true)
    }

    fn report(
        &self,
        agent: &Agent,
        before: &Found,
        after: &Found,
        changes: Option<BTreeMap<String, Change>>,
    ) -> Installation {
        use FileState as F;
        let has = |states: &[FileState]| after.files.values().any(|s| states.contains(s));
        let state = match &after.record {
            None => InstallState::NotInstalled,
            Some(r) if r.version > self.version => InstallState::Newer,
            Some(r)
                if r.version < self.version || has(&[F::Outdated, F::Obsolete, F::Missing, F::Foreign]) =>
            {
                InstallState::Outdated
            }
            Some(_) if has(&[F::Edited]) => InstallState::Edited,
            Some(_) => InstallState::Current,
        };
        let scope = match self.place.scope {
            SkillScope::Project => "project",
            SkillScope::User => "user",
        };
        let command = |verb| format!("frameport skills {verb} --target {} --scope {scope}", agent.name);
        let next_step = match state {
            InstallState::NotInstalled => Some(command("install")),
            InstallState::Outdated if has(&[F::Foreign]) => Some(command("update") + " --force"),
            InstallState::Outdated => Some(command("update")),
            InstallState::Newer => Some("Update Frameport to the version that installed the skill.".into()),
            InstallState::Current | InstallState::Edited => None,
        };
        // Removed files are only in the earlier listing.
        let names: BTreeSet<&String> = before.files.keys().chain(after.files.keys()).collect();
        let files = names
            .into_iter()
            .map(|name| FileReport {
                path: name.clone(),
                state: *before.files.get(name).or(after.files.get(name)).unwrap_or(&F::Missing),
                change: changes.as_ref().and_then(|c| c.get(name).copied()),
            })
            .collect();
        let home = if self.place.scope == SkillScope::User { "~/" } else { "" };
        Installation {
            agent: agent.name.into(),
            path: format!("{home}{}/frameport", agent.skills_dir),
            state,
            installed_version: after.record.as_ref().map(|r| r.version.to_string()),
            next_step,
            files,
        }
    }
}

fn describe(report: &SkillsReport) -> String {
    let mut out = Vec::new();
    if report.dry_run {
        out.push("Dry run. Nothing was written.".to_owned());
    }
    let word =
        |v: Option<serde_json::Value>| v.and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_default();
    for i in &report.installations {
        let version = i.installed_version.as_ref().map_or(String::new(), |v| format!(" ({v})"));
        let state = word(serde_json::to_value(i.state).ok()).replace('_', " ");
        out.push(format!("{}: {state}{version}", i.path));
        for f in &i.files {
            let did = match f.change {
                Some(Change::None) => continue,
                Some(change) => word(serde_json::to_value(change).ok()),
                None if i.state == InstallState::NotInstalled => continue,
                None => word(serde_json::to_value(f.state).ok()),
            };
            out.push(format!("  {did:<8} {}", f.path));
        }
        if let Some(next) = i.next_step.as_ref().filter(|_| !report.dry_run) {
            out.push(format!("  Next: {next}"));
        }
    }
    out.join("\n")
}

fn read_record(dir: &Path) -> Result<Option<Record>> {
    let damaged = || {
        Error::new(
            ErrorCode::InvalidState,
            Stage::Request,
            "The skill's install record is damaged. Use `frameport skills install --force` to replace the skill.",
        )
    };
    let Some(content) = read_inside(dir, RECORD)? else { return Ok(None) };
    let record: Record = serde_json::from_slice(&content).map_err(|_| damaged())?;
    // The record can come from someone else's repository.
    let safe = record.files.keys().all(|name| check_relative(name).is_ok() && name != RECORD);
    if safe && record.schema_version == RECORD_VERSION { Ok(Some(record)) } else { Err(damaged()) }
}

/// The place of `name` below `dir`. A linked directory in between could lead
/// out of the skill, so it is refused.
fn locate(dir: &Path, name: &str) -> Result<PathBuf> {
    check_relative(name)?;
    let mut path = dir.to_owned();
    let mut parts = name.split('/').peekable();
    while let Some(part) = parts.next() {
        path.push(part);
        if parts.peek().is_some() && std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_symlink()) {
            return Err(Error::new(
                ErrorCode::UnsafePath,
                Stage::Request,
                format!("'{part}' in the skill directory is a link. Remove it and try again."),
            ));
        }
    }
    Ok(path)
}

fn file_error(name: &str, e: &std::io::Error) -> Error {
    let mut error = Error::from(std::io::Error::from(e.kind()));
    error.message = format!("Skill file '{name}' could not be accessed: {}.", e.kind());
    error
}

fn read_inside(dir: &Path, name: &str) -> Result<Option<Vec<u8>>> {
    match std::fs::read(locate(dir, name)?) {
        Ok(content) => Ok(Some(content)),
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => Ok(None),
        Err(e) => Err(file_error(name, &e)),
    }
}

/// Appears complete or not at all. Without `replace`, an existing file wins.
fn write_inside(dir: &Path, name: &str, content: &[u8], replace: bool) -> Result<()> {
    let path = locate(dir, name)?;
    let parent = path.parent().unwrap_or(dir);
    let write = || {
        std::fs::create_dir_all(parent)?;
        #[cfg_attr(not(unix), expect(unused_mut, reason = "only Unix has permissions to set"))]
        let mut builder = tempfile::Builder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(std::fs::Permissions::from_mode(0o644));
        }
        let mut file = builder.tempfile_in(parent)?;
        file.write_all(content)?;
        let saved = if replace { file.persist(&path) } else { file.persist_noclobber(&path) };
        saved.map(drop).map_err(|e| e.error)
    };
    write().map_err(|e| file_error(name, &e))
}

/// Also removes the skill's own directories once they are empty.
fn remove_inside(dir: &Path, name: &str) -> Result<()> {
    let path = locate(dir, name)?;
    match std::fs::remove_file(&path) {
        Err(e) if e.kind() != ErrorKind::NotFound => return Err(file_error(name, &e)),
        _ => {}
    }
    let mut parent = path.parent();
    while let Some(current) = parent.filter(|p| p.starts_with(dir)) {
        if std::fs::remove_dir(current).is_err() {
            break;
        }
        parent = current.parent();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn installer(base: &Path, version: &str, files: &[(&str, &'static str)]) -> Installer {
        Installer {
            bundle: files.iter().map(|(name, text)| ((*name).to_owned(), text.as_bytes())).collect(),
            version: version.parse().unwrap(),
            base: base.to_owned(),
            place: SkillPlace { target: SkillTarget::Codex, scope: SkillScope::Project },
            dry_run: false,
            force: false,
        }
    }

    const V1: &[(&str, &str)] = &[("SKILL.md", "one"), ("references/cli.md", "cli one"), ("old.md", "old")];
    const V2: &[(&str, &str)] = &[("SKILL.md", "two"), ("references/cli.md", "cli two"), ("new.md", "new")];

    struct Fixture {
        base: tempfile::TempDir,
        dir: PathBuf,
    }

    impl Fixture {
        /// Version 1 is installed.
        fn new() -> Self {
            let base = tempfile::tempdir().unwrap();
            installer(base.path(), "1.0.0", V1).run(Action::Install).unwrap();
            let dir = base.path().join(".agents/skills/frameport");
            Self { base, dir }
        }
        fn v2(&self) -> Installer {
            installer(self.base.path(), "2.0.0", V2)
        }
        fn read(&self, name: &str) -> Option<String> {
            std::fs::read_to_string(self.dir.join(name)).ok()
        }
        fn write(&self, name: &str, text: &str) {
            std::fs::write(self.dir.join(name), text).unwrap();
        }
    }

    fn one(report: SkillsReport) -> Installation {
        report.installations.into_iter().next().unwrap()
    }

    fn change(i: &Installation, name: &str) -> Option<Change> {
        i.files.iter().find(|f| f.path == name).unwrap().change
    }

    #[test]
    fn update_replaces_only_unedited_files() {
        let f = Fixture::new();
        assert_eq!(one(f.v2().run(Action::Status).unwrap()).state, InstallState::Outdated);
        f.write("references/cli.md", "mine");
        let report = one(f.v2().run(Action::Update).unwrap());
        assert_eq!(report.state, InstallState::Edited);
        assert_eq!(change(&report, "references/cli.md"), Some(Change::Keep));
        assert_eq!(f.read("SKILL.md").as_deref(), Some("two"));
        assert_eq!(f.read("references/cli.md").as_deref(), Some("mine"));
        assert_eq!((f.read("new.md").as_deref(), f.read("old.md")), (Some("new"), None));

        // The edit is still recognized later.
        assert_eq!(
            change(&one(f.v2().run(Action::Update).unwrap()), "references/cli.md"),
            Some(Change::Keep)
        );
        let forced = Installer { force: true, ..f.v2() }.run(Action::Update).unwrap();
        assert_eq!(one(forced).state, InstallState::Current);
        assert_eq!(f.read("references/cli.md").as_deref(), Some("cli two"));
    }

    #[test]
    fn uninstall_leaves_everything_that_is_not_ours() {
        let f = Fixture::new();
        f.write("SKILL.md", "mine");
        f.write("references/notes.md", "my notes");
        let v1 = installer(f.base.path(), "1.0.0", V1);
        assert_eq!(one(v1.run(Action::Uninstall).unwrap()).state, InstallState::NotInstalled);
        assert_eq!(f.read("SKILL.md").as_deref(), Some("mine"));
        assert_eq!(f.read("references/notes.md").as_deref(), Some("my notes"));
        assert_eq!((f.read("references/cli.md"), f.read("old.md"), f.read(RECORD)), (None, None, None));

        // The files that stayed are the user's from now on.
        let report = one(v1.run(Action::Install).unwrap());
        assert_eq!(change(&report, "SKILL.md"), Some(Change::Keep));
        assert_eq!(f.read("SKILL.md").as_deref(), Some("mine"));
    }

    #[test]
    fn uninstall_removes_its_empty_directories_only() {
        let f = Fixture::new();
        std::fs::write(f.base.path().join(".agents/skills/other.md"), "other").unwrap();
        f.v2().run(Action::Uninstall).unwrap();
        assert!(!f.dir.exists());
        assert!(f.base.path().join(".agents/skills/other.md").exists());
    }

    #[test]
    fn identical_files_that_we_did_not_write_are_not_removed() {
        let base = tempfile::tempdir().unwrap();
        let dir = base.path().join(".agents/skills/frameport");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("old.md"), "old").unwrap();
        let v1 = installer(base.path(), "1.0.0", V1);
        assert_eq!(one(v1.run(Action::Install).unwrap()).state, InstallState::Current);
        v1.run(Action::Uninstall).unwrap();
        assert!(dir.join("old.md").exists() && !dir.join("SKILL.md").exists());
    }

    #[test]
    fn dry_runs_write_nothing() {
        let base = tempfile::tempdir().unwrap();
        let v1 = Installer { dry_run: true, ..installer(base.path(), "1.0.0", V1) };
        let report = one(v1.run(Action::Install).unwrap());
        assert_eq!(change(&report, "SKILL.md"), Some(Change::Create));
        assert_eq!(std::fs::read_dir(base.path()).unwrap().count(), 0);

        let f = Fixture::new();
        for action in [Action::Update, Action::Uninstall] {
            Installer { dry_run: true, ..f.v2() }.run(action).unwrap();
        }
        assert_eq!((f.read("SKILL.md").as_deref(), f.read("old.md").as_deref()), (Some("one"), Some("old")));
    }

    #[test]
    fn an_interrupted_update_is_completed() {
        let f = Fixture::new();
        // The new file was written, but the record still has the old digest.
        f.write("SKILL.md", "two");
        let report = one(f.v2().run(Action::Update).unwrap());
        assert_eq!(report.state, InstallState::Current);
        f.v2().run(Action::Uninstall).unwrap();
        assert!(!f.dir.exists());
    }

    #[test]
    fn an_older_frameport_does_not_downgrade_the_skill() {
        let f = Fixture::new();
        f.v2().run(Action::Update).unwrap();
        let v1 = installer(f.base.path(), "1.0.0", V1);
        assert_eq!(one(v1.run(Action::Status).unwrap()).state, InstallState::Newer);
        assert_eq!(v1.run(Action::Update).unwrap_err().code, ErrorCode::InvalidState);
        assert_eq!(f.read("SKILL.md").as_deref(), Some("two"));
    }

    #[test]
    fn a_hostile_record_cannot_reach_other_files() {
        let f = Fixture::new();
        let victim = f.base.path().join("victim.txt");
        std::fs::write(&victim, "keep").unwrap();
        let digest = Digest::of(b"keep");
        let record = format!(
            r#"{{"schema_version":1,"version":"1.0.0","files":{{"../../../victim.txt":"{digest}"}}}}"#
        );
        f.write(RECORD, &record);
        assert_eq!(f.v2().run(Action::Uninstall).unwrap_err().code, ErrorCode::InvalidState);
        assert!(victim.exists());
    }

    #[cfg(unix)]
    #[test]
    fn linked_directories_are_refused() {
        let f = Fixture::new();
        let outside = tempfile::tempdir().unwrap();
        std::fs::remove_dir_all(f.dir.join("references")).unwrap();
        std::os::unix::fs::symlink(outside.path(), f.dir.join("references")).unwrap();
        assert_eq!(f.v2().run(Action::Update).unwrap_err().code, ErrorCode::UnsafePath);
        assert_eq!(std::fs::read_dir(outside.path()).unwrap().count(), 0);
    }

    /// New files in the skill directory are only noticed by a clean build.
    #[test]
    fn the_embedded_skill_matches_the_repository() {
        fn visit(dir: &Path, root: &Path, found: &mut BTreeMap<String, Vec<u8>>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.file_name().unwrap().to_string_lossy().starts_with('.') {
                    continue;
                }
                if path.is_dir() {
                    visit(&path, root, found);
                } else {
                    let name = path.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
                    found.insert(name, std::fs::read(&path).unwrap());
                }
            }
        }
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/frameport");
        let mut on_disk = BTreeMap::new();
        visit(&root, &root, &mut on_disk);
        let embedded: BTreeMap<String, Vec<u8>> =
            embedded().into_iter().map(|(name, content)| (name, content.to_vec())).collect();
        assert!(embedded == on_disk, "Run `cargo clean -p frameport-cli` and build again.");
        assert!(embedded.contains_key("SKILL.md"));
        embedded.keys().for_each(|name| check_relative(name).unwrap());
    }
}
