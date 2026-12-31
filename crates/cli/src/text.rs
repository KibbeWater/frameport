//! Results as text for people. Programs should use `--json`.

use crate::{output::describe, service::ServiceState};
use frameport_core::{
    Error, PeerId,
    api::{
        AttemptLog, CacheInfo, Capabilities, CatalogProject, Discovery, Hardware, ImportResult, OverallState,
        PairingSession, ShaderReport, SpareGame, Status, Submitted, WorkerEntry,
    },
    event::{Event, EventBody},
    job::{Artifacts, Job, Progress, WorkerTarget},
    manifest::ValidationReport,
    peer::{Approval, PeerRecord},
    profile::{ContentSource, DiffReport, ModEntry, PackContent, ProfileRevision},
};
use serde::Serialize;
use serde_json::Value;

/// The wire spelling of a plain enum.
fn word(value: &impl Serialize) -> String {
    match serde_json::to_value(value) {
        Ok(Value::String(s)) => s,
        other => other.unwrap_or_default().to_string(),
    }
}

pub fn json(value: &impl Serialize) -> String {
    serde_json::to_string_pretty(value).unwrap_or_default()
}

pub fn table<const N: usize>(header: [&str; N], rows: impl IntoIterator<Item = [String; N]>) -> String {
    let rows: Vec<[String; N]> = std::iter::once(header.map(str::to_owned)).chain(rows).collect();
    if rows.len() == 1 {
        return "None.".into();
    }
    let widths: [usize; N] =
        std::array::from_fn(|i| rows.iter().map(|r| r[i].chars().count()).max().unwrap_or(0));
    let line = |row: &[String; N]| {
        let cells: Vec<String> = row.iter().zip(widths).map(|(cell, w)| format!("{cell:<w$}")).collect();
        cells.join("  ").trim_end().to_owned()
    };
    rows.iter().map(line).collect::<Vec<_>>().join("\n")
}

/// Joins the lines that have something to say.
fn lines(parts: impl IntoIterator<Item = String>) -> String {
    parts.into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join("\n")
}

fn list(title: &str, items: impl IntoIterator<Item = String>) -> String {
    let items: Vec<String> = items.into_iter().map(|i| format!("  {}", i.replace('\n', "\n  "))).collect();
    if items.is_empty() { String::new() } else { format!("{title}:\n{}", items.join("\n")) }
}

fn errors(title: &str, errors: &[Error]) -> String {
    list(title, errors.iter().map(describe))
}

fn bytes(n: u64) -> String {
    const UNITS: [&str; 4] = ["KiB", "MiB", "GiB", "TiB"];
    if n < 1024 {
        return format!("{n} B");
    }
    let mut value = n as f64 / 1024.0;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

fn yes(value: bool) -> String {
    if value { "yes" } else { "no" }.into()
}

pub fn status(s: &Status) -> String {
    let roles = [(s.roles.controller, "controller"), (s.roles.worker, "worker")];
    let roles: Vec<&str> = roles.iter().filter(|(on, _)| *on).map(|(_, name)| *name).collect();
    let state = match s.state {
        OverallState::Offline => "has no worker to render on",
        OverallState::Ready => "is ready",
        OverallState::Active => "is rendering",
        OverallState::Paused => "is paused",
        OverallState::Attention => "needs attention",
    };
    lines([
        format!("Frameport {} {state}", s.app_version),
        format!("Roles: {}", if roles.is_empty() { "none".into() } else { roles.join(", ") }),
        format!("Queued: {}{}", s.queued, if s.queue_paused { ", queue paused" } else { "" }),
        list("Active", s.active.iter().map(|id| id.to_string())),
        if s.hosted > 0 { format!("Active for other computers: {}", s.hosted) } else { String::new() },
        if s.pending_approvals > 0 {
            format!("Approvals waiting: {}. See `frameport approvals list`.", s.pending_approvals)
        } else {
            String::new()
        },
        s.hardware.as_ref().map(hardware).unwrap_or_default(),
        errors("Problems", &s.problems),
    ])
}

fn hardware(h: &Hardware) -> String {
    let gpu = match (&h.gpu, h.gpu_memory_bytes) {
        (Some(name), Some(memory)) => format!("{name} with {}. ", bytes(memory)),
        (Some(name), None) => format!("{name}. "),
        _ => String::new(),
    };
    let setting = match h.spare_game {
        SpareGame::Automatic => "automatic",
        SpareGame::On => "on",
        SpareGame::Off => "off",
    };
    format!("Graphics: {gpu}{} Recommended `spare_game`: {setting}.", h.advice)
}

pub fn service(s: &ServiceState) -> String {
    match &s.status {
        Some(status) if s.stopping => {
            format!("Stopping. Active jobs: {}.", status.active.len() + status.hosted as usize)
        }
        Some(status) => self::status(status),
        None => "The service is not running.".into(),
    }
}

pub fn workers(workers: &[WorkerEntry]) -> String {
    let renderers = |w: &WorkerEntry| {
        let renderers = w.info.iter().flat_map(|i| &i.renderers);
        let names: Vec<String> = renderers
            .map(|r| format!("{} {}{}", r.id, r.version, if r.available { "" } else { " (unavailable)" }))
            .collect();
        names.join(", ")
    };
    table(
        ["NAME", "CONNECTED", "ACCEPTING", "PLATFORM", "FREE", "RENDERERS"],
        workers.iter().map(|w| {
            let info = w.info.as_ref();
            [
                w.name.clone(),
                yes(w.connected),
                info.map_or("?".into(), |i| i.unavailable_reason.clone().unwrap_or(yes(i.accepting_jobs))),
                info.map_or("?".into(), |i| i.platform.clone()),
                info.map_or("?".into(), |i| bytes(i.free_bytes)),
                renderers(w),
            ]
        }),
    )
}

pub fn capabilities(c: &Capabilities) -> String {
    lines([
        format!("Frameport {}, API {}, events {}", c.app_version, c.api_version, c.event_version),
        format!(
            "Manifest versions: {}",
            c.manifest_versions.iter().map(u32::to_string).collect::<Vec<_>>().join(", ")
        ),
        list("Profiles", c.profiles.iter().cloned()),
        workers(&c.workers),
    ])
}

pub fn profiles(profiles: &[ProfileRevision]) -> String {
    table(
        ["NAME", "REVISION", "MINECRAFT", "MODS", "EXPORT"],
        profiles.iter().map(|p| {
            let (spec, export) = (&p.spec, &p.spec.export);
            [
                spec.name.clone(),
                p.number.to_string(),
                spec.runtime.minecraft.clone(),
                spec.mods.iter().filter(|m| m.enabled).count().to_string(),
                format!("{}x{} at {} fps", export.width, export.height, export.fps),
            ]
        }),
    )
}

fn source(s: &ContentSource) -> String {
    match s {
        ContentSource::Modrinth { project_id, version_id } => format!("Modrinth {project_id}/{version_id}"),
        ContentSource::Local { label } => format!("local file {label}"),
        ContentSource::WorkerProvided { label } => format!("{label}, installed on the worker"),
    }
}

pub fn diff(d: &DiffReport) -> String {
    let ready = if d.ready { "Ready to render" } else { "Not ready" };
    lines([
        ready.into(),
        format!(
            "To transfer: {}. Needed on disk: {}. Free: {}.",
            bytes(d.transfer_bytes),
            bytes(d.required_bytes),
            bytes(d.free_bytes)
        ),
        errors("Problems", &d.problems),
        list(
            "Needs approval on the worker",
            d.approvals.iter().map(|a| {
                let (what, name) = (word(&a.permission), format!("{} {}", a.label, a.version));
                format!("{what}: {}, {}, {}", name.trim_end(), source(&a.source), a.digest)
            }),
        ),
        list("Missing", d.missing.iter().map(|m| format!("{}, {}", m.label, bytes(m.size)))),
        list("Substitutions", d.substitutions.iter().cloned()),
        match d.restart {
            frameport_core::profile::RestartNeed::None => String::new(),
            _ => format!("Afterwards: {}", word(&d.restart)),
        },
    ])
}

pub fn mods(mods: &[ModEntry]) -> String {
    table(
        ["ID", "VERSION", "FILE", "SIZE"],
        mods.iter().map(|m| [m.id.clone(), m.version.clone(), m.asset.filename.clone(), bytes(m.asset.size)]),
    )
}

pub fn imported(result: &ImportResult) -> String {
    let (what, warnings) = match result {
        ImportResult::Mod { entry, warnings } => {
            (format!("Imported mod {} {}", entry.id, entry.version), warnings)
        }
        ImportResult::Pack { content, options, warnings, .. } => {
            let name = match content {
                PackContent::Zip { asset } => &asset.filename,
                PackContent::Folder { name, .. } => name,
            };
            (format!("Imported pack {name} with {} options", options.len()), warnings)
        }
    };
    lines([
        what,
        list("Warnings", warnings.iter().cloned()),
        "Use --json to get the entry for a profile.".into(),
    ])
}

pub fn shader(r: &ShaderReport, saved: bool) -> String {
    let patched = r.patched_by.as_ref().map(|by| format!("Changed by {by} when the game starts."));
    let settings = r.settings.as_ref().map(|s| {
        let verb = if saved { "Saved" } else { "The profile can use" };
        format!("{verb} {} values from the settings file.", s.values.len())
    });
    let unknown = r.settings.iter().flat_map(|s| s.unknown.iter().cloned());
    lines([
        format!("{} with {} options", r.pack, r.options.len()),
        patched.unwrap_or_default(),
        list("Presets", r.presets.iter().cloned()),
        settings.unwrap_or_default(),
        list("Not offered by this pack", unknown),
        list("Warnings", r.warnings.iter().cloned()),
        "Use --json for the options and their values.".into(),
    ])
}

pub fn catalog(projects: &[CatalogProject]) -> String {
    table(
        ["PROJECT", "TITLE", "LICENSE", "DOWNLOADS"],
        projects.iter().map(|p| {
            let license = p.license.clone().unwrap_or("?".into());
            [p.project_id.clone(), p.title.clone(), license, p.downloads.to_string()]
        }),
    )
}

pub fn validation(r: &ValidationReport) -> String {
    lines([
        if r.valid { "Valid".into() } else { "Not valid".into() },
        errors("Errors", &r.errors),
        list("Warnings", r.warnings.iter().cloned()),
        list("Not checked", r.unverified.iter().cloned()),
        r.expected_frames.map_or(String::new(), |n| format!("Expected frames: {n}")),
        r.transfer_bytes.map_or(String::new(), |n| format!("To transfer: {}", bytes(n))),
    ])
}

pub fn submitted(s: &Submitted) -> String {
    let watch = match (&s.batch_id, s.jobs.first()) {
        (Some(batch), _) => format!("--batch {batch}"),
        (None, Some(job)) => job.id.to_string(),
        (None, None) => String::new(),
    };
    lines([
        if s.existing { "Already submitted".into() } else { "Submitted".into() },
        jobs(&s.jobs),
        list("Warnings", s.warnings.iter().cloned()),
        format!("Follow it with `frameport watch {watch}`."),
    ])
}

fn progress(p: &Progress) -> String {
    let ratio = |done: u64, total: u64| (total > 0).then(|| format!("{} of {}", bytes(done), bytes(total)));
    let frames = p.frames_done.map(|done| match p.frames_total {
        Some(total) => format!("frame {done} of {total}"),
        None => format!("frame {done}"),
    });
    frames
        .or_else(|| ratio(p.bytes_received, p.bytes_to_receive))
        .or_else(|| ratio(p.bytes_sent, p.bytes_to_send))
        .unwrap_or_default()
}

fn worker(target: &WorkerTarget) -> String {
    match target {
        WorkerTarget::Local => "local".into(),
        WorkerTarget::Peer(id) => id.to_string(),
        WorkerTarget::Pool => "any".into(),
    }
}

pub fn jobs(jobs: &[Job]) -> String {
    table(
        ["JOB", "EXTERNAL ID", "STATE", "ATTEMPT", "WORKER"],
        jobs.iter().map(|j| {
            [
                j.id.to_string(),
                j.external_id.clone(),
                word(&j.state),
                j.attempt.to_string(),
                worker(&j.worker),
            ]
        }),
    )
}

pub fn job(j: &Job) -> String {
    let doing = progress(&j.progress);
    lines([
        format!("{} is {} (attempt {})", j.id, word(&j.state), j.attempt),
        format!("External ID: {}", j.external_id),
        j.batch_id.as_ref().map_or(String::new(), |b| format!("Batch: {b}")),
        format!("Worker: {}{}", worker(&j.worker), if j.worker_connected { "" } else { ", not connected" }),
        if j.state.is_terminal() || doing.is_empty() { String::new() } else { format!("Progress: {doing}") },
        j.error.as_ref().map_or(String::new(), |e| format!("Error: {}", describe(e))),
        j.artifacts.as_ref().map_or(String::new(), artifacts),
    ])
}

pub fn artifacts(a: &Artifacts) -> String {
    lines([
        format!("Video: {}", a.video),
        format!("Report: {}", a.report),
        a.log.as_ref().map_or(String::new(), |l| format!("Log: {l}")),
        a.files.iter().map(|f| format!("File: {f}")).collect::<Vec<_>>().join("\n"),
    ])
}

pub fn logs(logs: &[AttemptLog]) -> String {
    if logs.is_empty() {
        return "No logs yet.".into();
    }
    let text = |l: &AttemptLog| {
        let truncated = if l.truncated { ", shortened" } else { "" };
        format!("--- attempt {}{truncated} ---\n{}", l.attempt, l.text.trim_end())
    };
    logs.iter().map(text).collect::<Vec<_>>().join("\n")
}

pub fn devices(devices: &[PeerRecord]) -> String {
    let name =
        |id: &PeerId| devices.iter().find(|d| d.id == *id).map_or_else(|| id.to_string(), |d| d.name.clone());
    table(
        ["DEVICE", "NAME", "CONNECTED", "LAST SEEN", "ADDED BY"],
        devices.iter().map(|d| {
            let state = if d.revoked { "removed".into() } else { yes(d.connected) };
            [
                d.id.to_string(),
                d.name.clone(),
                state,
                d.last_seen.as_ref().map_or("never".into(), |t| t.0.clone()),
                d.introduced_by.as_ref().map_or("pairing".into(), name),
            ]
        }),
    )
}

pub fn permissions(device: &PeerRecord) -> String {
    table(
        ["PERMISSION", "DECISION"],
        device.permissions.0.iter().map(|(permission, grant)| [word(permission), word(grant)]),
    )
}

pub fn discovery(d: &Discovery) -> String {
    let versions = |min, max| if min == max { format!("{min}") } else { format!("{min} to {max}") };
    lines([
        table(
            ["ADDRESS", "PROTOCOL"],
            d.peers.iter().map(|p| [p.addresses.join(", "), versions(p.protocol_min, p.protocol_max)]),
        ),
        errors("Problems", &d.problems),
    ])
}

pub fn pairing(p: &PairingSession) -> String {
    let address = p.addresses.first().map_or("<address>", |a| a);
    lines([
        format!("Code: {}", p.code),
        format!("Expires: {}", p.expires_at.0),
        list("Addresses", p.addresses.iter().cloned()),
        format!(
            "On the other device run `frameport devices pair {address} --code {}`. Each side joins the other's network.",
            p.code
        ),
    ])
}

pub fn approvals(list: &[Approval]) -> String {
    table(
        ["APPROVAL", "FOR", "CONTENT", "VERSION", "STATED SOURCE", "DIGEST", "DECISION"],
        list.iter().map(|a| {
            let decision = a.granted.map_or("waiting", |g| if g { "approved" } else { "denied" });
            [
                a.id.to_string(),
                word(&a.permission),
                a.label.clone(),
                a.version.clone(),
                source(&a.source),
                a.digest.to_string(),
                decision.into(),
            ]
        }),
    )
}

pub fn cache(c: &CacheInfo) -> String {
    format!(
        "{} objects, {} of {}. In use: {}.",
        c.objects,
        bytes(c.bytes),
        bytes(c.limit_bytes),
        bytes(c.pinned_bytes)
    )
}

pub fn event(e: &Event) -> String {
    use EventBody as B;
    let what = match &e.body {
        B::JobState { job_id, state, attempt, .. } => format!("{job_id} {} (attempt {attempt})", word(state)),
        B::JobProgress { job_id, state, progress, .. } => {
            format!("{job_id} {} {}", word(state), self::progress(progress))
        }
        B::JobCompleted { job_id, artifacts, .. } => format!("{job_id} completed {}", artifacts.video),
        B::JobFailed { job_id, error, .. } => format!("{job_id} failed: {}", describe(error)),
        B::JobCancelled { job_id, .. } => format!("{job_id} cancelled"),
        B::JobAssigned { job_id, worker: target, attempt, .. } => {
            format!("{job_id} goes to {} (attempt {attempt})", worker(target))
        }
        B::BatchFinished { batch_id, summary: s } => format!(
            "{batch_id} finished: {} completed, {} failed, {} cancelled",
            s.completed.len(),
            s.failed.len(),
            s.cancelled.len()
        ),
        B::QueueChanged { paused } => format!("queue {}", if *paused { "paused" } else { "resumed" }),
        B::HostedChanged { hosted } => format!("{hosted} active for other computers"),
        B::WorkerConnection { peer_id, connected } => {
            format!("{peer_id} {}", if *connected { "connected" } else { "disconnected" })
        }
        B::DevicePaired { peer_id, name } => format!("{peer_id} paired: {name}"),
        B::DeviceJoined { peer_id, name, introduced_by } => {
            format!("{peer_id} joined the network: {name}, introduced by {introduced_by}")
        }
        B::DeviceRemoved { peer_id } => format!("{peer_id} left the network"),
        B::ApprovalRequested { approval_id, label } => format!("{approval_id} needs approval: {label}"),
        B::ApprovalDecided { approval_id, granted } => {
            format!("{approval_id} {}", if *granted { "approved" } else { "denied" })
        }
    };
    format!("{}  {what}", e.cursor)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_state_reads_as_a_sentence() {
        let status = |state: &str| {
            let roles = serde_json::json!({"controller": true, "worker": true});
            let json = serde_json::json!({
                "app_version": "1.0.0", "api_version": 1, "state": state, "roles": roles, "queue_paused": false,
                "queued": 0, "active": [], "pending_approvals": 0, "cursor": "evt_0", "problems": []
            });
            let text = super::status(&serde_json::from_value(json).unwrap());
            text.lines().next().unwrap().to_owned()
        };
        assert_eq!(
            ["offline", "ready", "active", "paused", "attention"].map(status),
            [
                "Frameport 1.0.0 has no worker to render on",
                "Frameport 1.0.0 is ready",
                "Frameport 1.0.0 is rendering",
                "Frameport 1.0.0 is paused",
                "Frameport 1.0.0 needs attention",
            ]
        );
    }

    #[test]
    fn columns_line_up() {
        let rows = [["a".into(), "1".into()], ["längre".into(), "22".into()]];
        assert_eq!(table(["ID", "N"], rows), "ID      N\na       1\nlängre  22");
        assert_eq!(table(["ID"], []), "None.");
        assert_eq!((bytes(12), bytes(1536)), ("12 B".into(), "1.5 KiB".into()));
    }
}
