//! Text shown in more than one place, and the rules for showing progress.

use frameport_core::{
    Error, ErrorCode, PeerId, Timestamp,
    api::WorkerEntry,
    job::{Job, JobState, WorkerTarget},
    peer::{Permission, Roles},
    profile::{ContentSource, PackContent, RestartNeed},
};

pub fn now_ms() -> i64 {
    Timestamp::now().unix_millis().unwrap_or_default()
}

/// Decimal units, as Finder and most storage vendors use.
pub fn bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = n as f64;
    let mut unit = 0;
    while value >= 999.5 && unit < UNITS.len() - 1 {
        value /= 1000.0;
        unit += 1;
    }
    match unit {
        0 => format!("{n} B"),
        _ if value < 99.95 => {
            let text = format!("{value:.1}");
            format!("{} {}", text.strip_suffix(".0").unwrap_or(&text), UNITS[unit])
        }
        _ => format!("{value:.0} {}", UNITS[unit]),
    }
}

pub fn duration(ms: i64) -> String {
    let s = ms.max(0) / 1000;
    match s {
        0..60 => format!("{s} s"),
        60..3600 => format!("{} min {:02} s", s / 60, s % 60),
        _ => format!("{} h {:02} min", s / 3600, s % 3600 / 60),
    }
}

pub fn ago(at: &Timestamp, now: i64) -> String {
    let Some(then) = at.unix_millis() else { return "at an unknown time".into() };
    match (now - then) / 60_000 {
        ..1 => "just now".into(),
        m @ 1..60 => format!("{m} min ago"),
        m @ 60..1440 => format!("{} h ago", m / 60),
        m => match m / 1440 {
            1 => "yesterday".into(),
            d => format!("{d} days ago"),
        },
    }
}

pub fn count(n: usize, one: &str, many: &str) -> String {
    if n == 1 { format!("1 {one}") } else { format!("{n} {many}") }
}

/// Enough of a digest or key to compare two of them by eye.
pub fn short_digest(digest: &str) -> String {
    let (prefix, hex) = digest.split_at(digest.find([':', '_']).map_or(0, |i| i + 1));
    format!("{prefix}{}", hex.chars().take(12).collect::<String>())
}

pub fn state(state: JobState) -> &'static str {
    match state {
        JobState::Queued => "Queued",
        JobState::WaitingForWorker => "Waiting for worker",
        JobState::Paused => "Paused",
        JobState::Transferring => "Sending files",
        JobState::Preparing => "Preparing",
        JobState::Rendering => "Rendering",
        JobState::Validating => "Checking the video",
        JobState::Returning => "Returning the video",
        JobState::Cancelling => "Cancelling",
        JobState::Completed => "Completed",
        JobState::Failed => "Failed",
        JobState::Cancelled => "Cancelled",
    }
}

pub fn worker(target: &WorkerTarget, workers: &[WorkerEntry]) -> String {
    match target {
        WorkerTarget::Local => "This computer".into(),
        WorkerTarget::Peer(id) => peer_name(id, workers),
        WorkerTarget::Pool => "Next free computer".into(),
    }
}

fn peer_name(id: &PeerId, workers: &[WorkerEntry]) -> String {
    workers
        .iter()
        .find(|w| matches!(&w.target, WorkerTarget::Peer(p) if p == id))
        .map_or_else(|| short_digest(id.as_str()), |w| w.name.clone())
}

pub fn roles(roles: Roles) -> &'static str {
    match (roles.controller, roles.worker) {
        (true, true) => "Directs and renders",
        (true, false) => "Directs renders",
        (false, true) => "Renders",
        (false, false) => "No role",
    }
}

pub fn permission(p: Permission) -> (&'static str, &'static str) {
    match p {
        Permission::SubmitRenders => ("Submit renders", "Send shots to this computer"),
        Permission::SyncResourcePacks => ("Sync resource packs", "Copy packs into the rendering instance"),
        Permission::SyncShaders => ("Sync shaders", "Copy shader packs into the rendering instance"),
        Permission::ChangeSettings => ("Change settings", "Game and export settings of a profile"),
        Permission::InstallMods => ("Install mods", "Mods are programs. Ask shows each one here first"),
    }
}

pub fn source(source: &ContentSource) -> String {
    match source {
        ContentSource::Modrinth { project_id, version_id } => {
            format!("Modrinth, project {project_id}, release {version_id}")
        }
        ContentSource::Local { label } => format!("Imported file, {label}"),
        ContentSource::WorkerProvided { label } => format!("Installed on the worker, {label}"),
    }
}

pub fn source_kind(source: &ContentSource) -> &'static str {
    match source {
        ContentSource::Modrinth { .. } => "Modrinth",
        ContentSource::Local { .. } => "Imported",
        ContentSource::WorkerProvided { .. } => "On worker",
    }
}

pub fn pack_name(content: &PackContent) -> &str {
    match content {
        PackContent::Zip { asset } => &asset.filename,
        PackContent::Folder { name, .. } => name,
    }
}

pub fn pack_size(content: &PackContent) -> u64 {
    match content {
        PackContent::Zip { asset } => asset.size,
        PackContent::Folder { files, .. } => files.iter().map(|f| f.size).sum(),
    }
}

pub fn restart(need: RestartNeed) -> &'static str {
    match need {
        RestartNeed::None => "Nothing to restart",
        RestartNeed::ReloadResources => "Reloads resources between shots",
        RestartNeed::RestartClient => "Restarts Minecraft between shots",
    }
}

/// The stable code as it appears in the CLI and the documentation.
pub fn error_code(code: ErrorCode) -> String {
    serde_json::to_value(code).ok().and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_default()
}

/// What to do about an error. The message says what happened.
pub fn next_step(error: &Error) -> &'static str {
    use ErrorCode as C;
    match error.code {
        C::InvalidManifest | C::InvalidInput | C::UnsafePath | C::UnsupportedExtension => {
            "Correct the input and submit it again."
        }
        C::InputMissing => "Put the missing file back, then submit the shot again.",
        C::UnsupportedVersion | C::ProtocolMismatch => {
            "Update Frameport on both computers to the same version."
        }
        C::UnsupportedSetting => "Change this setting in the profile or the shot.",
        C::LimitExceeded => "Reduce the size, or raise the limit in Settings.",
        C::NotFound => "It may have been removed. Refresh and choose another one.",
        C::ExternalIdConflict => "Give the changed shot a new external ID.",
        C::InvalidState => "Wait for the current step to finish, then try again.",
        C::AuthorizationRequired => "Approve the request on the computer that renders, under Devices.",
        C::PermissionDenied => "Allow this under Devices on the computer that renders.",
        C::PeerRevoked => "Pair the two computers again under Devices.",
        C::PairingFailed => "Show a new code on the other computer and enter it before it expires.",
        C::WorkerUnavailable => {
            "Turn on the other computer and open Frameport there. Queued shots wait for it."
        }
        C::OutcomeUnknown => {
            "Wait for the worker to reconnect. Frameport asks it before starting anything twice."
        }
        C::ProfileMismatch | C::DependencyMissing => "Open the profile, check the differences and sync it.",
        C::InsufficientDisk => "Free some disk space or lower the cache under Storage.",
        C::ActivationFailed => "The last working revision is still in place. Check the log, then sync again.",
        C::RendererUnavailable => "Check the renderer setup under Settings on the computer that renders.",
        C::RenderFailed | C::RendererCrashed | C::OutputInvalid => "Read the log, then retry the shot.",
        C::TransferInterrupted | C::DigestMismatch => "Retry. Frameport resumes from the verified part.",
        C::DestinationExists => "Submit with a new file name. The earlier take was kept.",
        C::DeliveryFailed => "Check that the destination folder can be written, then retry.",
        C::Cancelled => "Retry the shot if you still need it.",
        C::Timeout | C::StreamError => "Check the connection and try again.",
        C::CursorExpired => "Reload to start from the current state.",
        C::ServiceUnavailable => "Frameport keeps trying. If this stays, restart it and check the log.",
        C::UpdateRejected => "Do not install this update by hand. Check again later.",
        C::Internal => "Try again. If it repeats, open Support and share the bundle.",
    }
}

/// What may be said about a job right now. Values the renderer did not report
/// are left out, never estimated.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProgressView {
    pub stage: &'static str,
    /// 0 to 1. `None` shows an indeterminate bar.
    pub fraction: Option<f32>,
    pub details: Vec<String>,
}

pub fn progress(job: &Job) -> ProgressView {
    let p = &job.progress;
    let mut view = ProgressView { stage: state(job.state), ..Default::default() };
    let mut transfer = |verb: &str, done: u64, total: u64| {
        if total > 0 {
            view.fraction = Some((done as f64 / total as f64).clamp(0.0, 1.0) as f32);
            view.details.push(format!("{} of {} {verb}", bytes(done.min(total)), bytes(total)));
        } else if done > 0 {
            view.details.push(format!("{} {verb}", bytes(done)));
        }
    };
    match job.state {
        JobState::Transferring => transfer("sent", p.bytes_sent, p.bytes_to_send),
        JobState::Returning => transfer("received", p.bytes_received, p.bytes_to_receive),
        JobState::Rendering => {
            match (p.frames_done, p.frames_total) {
                (Some(done), Some(total)) if total > 0 => {
                    let fraction = (done as f64 / total as f64).clamp(0.0, 1.0);
                    view.fraction = Some(fraction as f32);
                    view.details.push(format!("{} of {total} frames", done.min(total)));
                    // Rounding up would claim 100% before the last frame.
                    view.details.push(format!("{}%", (fraction * 100.0).floor()));
                }
                (Some(done), _) => view.details.push(count(done as usize, "frame", "frames")),
                _ => {}
            }
            if let Some(fps) = p.render_fps.filter(|f| f.is_finite() && *f > 0.0) {
                view.details.push(format!("{fps:.1} fps"));
            }
            if let Some(eta) = p.eta_seconds.filter(|e| e.is_finite() && *e >= 0.0) {
                view.details.push(format!("{} left", duration((eta * 1000.0) as i64)));
            }
        }
        JobState::Completed => view.fraction = Some(1.0),
        _ => {}
    }
    view
}

/// Time since the attempt started, or how long it took.
pub fn elapsed(job: &Job, now: i64) -> Option<String> {
    let start = job.started_at.as_ref()?.unix_millis()?;
    let end = job.finished_at.as_ref().and_then(Timestamp::unix_millis).unwrap_or(now);
    Some(duration(end - start))
}

#[cfg(test)]
mod tests {
    use super::*;
    use frameport_core::job::Progress;
    use frameport_ipc::testing::job;

    fn rendering(progress: Progress) -> ProgressView {
        let mut job = job("a", JobState::Rendering);
        job.progress = progress;
        super::progress(&job)
    }

    #[test]
    fn unknown_progress_is_indeterminate_and_says_nothing_else() {
        let view = rendering(Progress::default());
        assert_eq!(view, ProgressView { stage: "Rendering", fraction: None, details: vec![] });
        for state in [JobState::Preparing, JobState::Validating, JobState::Transferring, JobState::Returning]
        {
            let view = progress(&job("a", state));
            assert_eq!((view.fraction, view.details), (None, vec![]), "{state:?}");
        }
    }

    #[test]
    fn reported_frames_give_a_percentage_but_never_an_invented_eta() {
        let view =
            rendering(Progress { frames_done: Some(239), frames_total: Some(240), ..Progress::default() });
        assert_eq!(view.details, ["239 of 240 frames", "99%"]);
        assert!(view.fraction.unwrap() < 1.0);
    }

    #[test]
    fn frames_without_a_total_stay_indeterminate() {
        for total in [None, Some(0)] {
            let view =
                rendering(Progress { frames_done: Some(12), frames_total: total, ..Progress::default() });
            assert_eq!((view.fraction, view.details), (None, vec!["12 frames".to_owned()]));
        }
    }

    #[test]
    fn rate_and_eta_appear_only_when_usable() {
        let view = rendering(Progress {
            frames_done: Some(60),
            frames_total: Some(240),
            render_fps: Some(12.5),
            eta_seconds: Some(14.4),
            ..Progress::default()
        });
        assert_eq!(view.details, ["60 of 240 frames", "25%", "12.5 fps", "14 s left"]);
        let odd = rendering(Progress {
            render_fps: Some(f64::NAN),
            eta_seconds: Some(-1.0),
            ..Progress::default()
        });
        assert!(odd.details.is_empty());
    }

    #[test]
    fn transfers_use_bytes_and_old_frame_counts_do_not_leak_into_other_stages() {
        let mut job = job("a", JobState::Transferring);
        job.progress = Progress {
            bytes_sent: 5_000_000,
            bytes_to_send: 20_000_000,
            frames_done: Some(3),
            frames_total: Some(9),
            ..Progress::default()
        };
        let view = progress(&job);
        assert_eq!((view.fraction, view.details), (Some(0.25), vec!["5 MB of 20 MB sent".to_owned()]));
        job.state = JobState::Validating;
        assert_eq!(progress(&job).fraction, None);
    }

    #[test]
    fn text() {
        assert_eq!(bytes(999), "999 B");
        assert_eq!(bytes(999_999), "1 MB");
        assert_eq!(bytes(21_474_836_480), "21.5 GB");
        assert_eq!(duration(3_725_000), "1 h 02 min");
        assert_eq!(short_digest(&format!("b3:{}", "ab".repeat(32))), "b3:abababababab");
        assert_eq!(error_code(ErrorCode::ProfileMismatch), "PROFILE_MISMATCH");
        let at = Timestamp::from_unix_millis(0);
        assert_eq!(ago(&at, 59_000), "just now");
        assert_eq!(ago(&at, 86_400_000), "yesterday");
    }
}
