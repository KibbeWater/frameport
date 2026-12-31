//! Commands that make one request to the service, or a fixed few.

use crate::{
    args,
    manifest::{Manifest, absolute, base_dir, check_offline, merge, read_text, rejected},
    output::Reply,
    session::Session,
    text,
    watch::deadline,
};
use frameport_core::{
    Error, ErrorCode, ExitCode, Result, Stage,
    api::{
        AttemptLog, CacheInfo, Capabilities, CatalogProject, Discovery, Empty, ImportKind, ImportResult,
        JobFilter, PairingSession, Request, Settings, ShaderReport, Status, SubmitBatch, SubmitShot,
        Submitted, SupportBundle, WorkerEntry,
    },
    job::{Artifacts, Job, WorkerTarget},
    manifest::ValidationReport,
    peer::{Approval, Grant, PeerRecord},
    profile::{DiffReport, ModEntry, ProfileRevision, ProfileSpec},
};
use frameport_ipc::Client;
use frameport_profiles::{Starter, starter};
use serde_json::Value;
use std::{path::Path, time::Duration};
use tokio::time::{sleep, timeout_at};

pub async fn status(session: &Session) -> Result<Reply> {
    let status: Status = session.client().await?.call(Request::Status).await?;
    Reply::new(&status, text::status(&status))
}

pub async fn capabilities(session: &Session) -> Result<Reply> {
    let found: Capabilities = session.client().await?.call(Request::Capabilities).await?;
    Reply::new(&found, text::capabilities(&found))
}

pub async fn workers(session: &Session, command: args::Workers) -> Result<Reply> {
    let workers = match command {
        args::Workers::List => session.client().await?.call(Request::WorkersList).await?,
        args::Workers::Wait { worker, timeout } => {
            let waiting = wait_for_worker(session, &worker);
            let entry = match deadline(timeout) {
                Some(deadline) => timeout_at(deadline, waiting).await.unwrap_or_else(|_| {
                    let message = format!("The time limit was reached before '{worker}' was connected.");
                    Err(Error::new(ErrorCode::Timeout, Stage::Request, message))
                }),
                None => waiting.await,
            };
            vec![entry?]
        }
    };
    Reply::new(&workers, text::workers(&workers))
}

/// Asks again instead of listening. A device that also connects from its side
/// is reported once, maybe before it can be used as a worker.
async fn wait_for_worker(session: &Session, name: &str) -> Result<WorkerEntry> {
    let client = session.client().await?;
    let mut ask = std::time::Instant::now();
    loop {
        let workers: Vec<WorkerEntry> = client.call(Request::WorkersList).await?;
        let entry = find_worker(workers, name)?;
        if entry.connected {
            return Ok(entry);
        }
        if let WorkerTarget::Peer(peer_id) = entry.target
            && std::time::Instant::now() >= ask
        {
            let _: Empty = client.call(Request::DevicesConnect { peer_id }).await?;
            ask = std::time::Instant::now() + Duration::from_secs(30);
        }
        sleep(Duration::from_millis(500)).await;
    }
}

/// Accepts the names that a submission accepts.
fn find_worker(mut workers: Vec<WorkerEntry>, name: &str) -> Result<WorkerEntry> {
    let has_id = |w: &WorkerEntry| matches!(&w.target, WorkerTarget::Peer(id) if id.as_str() == name);
    if let Some(found) = workers.iter().position(has_id) {
        return Ok(workers.swap_remove(found));
    }
    workers.retain(|w| match w.target {
        WorkerTarget::Local => name == w.name,
        WorkerTarget::Peer(_) => name.eq_ignore_ascii_case(&w.name),
        WorkerTarget::Pool => false,
    });
    match workers.len() {
        0 => Err(Error::not_found(format!("Worker '{name}'"))),
        1 => Ok(workers.remove(0)),
        _ => Err(Error::invalid(format!("Several devices are called '{name}'. Use the device ID instead."))),
    }
}

pub async fn profiles(session: &Session, command: args::Profiles) -> Result<Reply> {
    use args::Profiles as P;
    let get = async |client: &Client, profile: String| {
        client.call::<ProfileRevision>(Request::ProfilesGet { profile }).await
    };
    let save = async |client: &Client, spec: ProfileSpec| {
        let request = Request::ProfilesSave { spec: Box::new(spec) };
        let saved: ProfileRevision = client.call(request).await?;
        Reply::new(&saved, format!("Saved {}, revision {}.", saved.spec.name, saved.number))
    };
    match command {
        P::List => {
            let profiles: Vec<ProfileRevision> = session.client().await?.call(Request::ProfilesList).await?;
            Reply::new(&profiles, text::profiles(&profiles))
        }
        P::Show { profile } => {
            let profile = get(&session.client().await?, profile).await?;
            Reply::new(&profile, text::json(&profile.spec))
        }
        P::Create { name, preset } => {
            let mut spec = starter(match preset {
                args::Preset::Preview => Starter::Preview,
                args::Preset::Cinematic => Starter::Cinematic,
            });
            if let Some(name) = name {
                spec.name = name;
            }
            let client = session.client().await?;
            match get(&client, spec.name.clone()).await {
                Err(e) if e.code == ErrorCode::NotFound => save(&client, spec).await,
                Err(e) => Err(e),
                Ok(_) => Err(Error::new(
                    ErrorCode::InvalidState,
                    Stage::Request,
                    format!("Profile '{}' already exists. Change it with `profiles save`.", spec.name),
                )),
            }
        }
        P::Save { file } => {
            let spec = serde_json::from_str(&read_text(&file, "profile")?)
                .map_err(|e| Error::invalid(format!("The profile does not match the schema: {e}.")))?;
            save(&session.client().await?, spec).await
        }
        P::Diff(args::ProfileOnWorker { profile, worker }) => {
            let request = Request::ProfilesDiff { profile, worker };
            let diff: DiffReport = session.client().await?.call(request).await?;
            Reply::new(&diff, text::diff(&diff))
        }
        P::Sync(args::ProfileOnWorker { profile, worker }) => {
            let request = Request::ProfilesSync { profile, worker };
            let diff: DiffReport = session.client().await?.call(request).await?;
            Ok(Reply::new(&diff, text::diff(&diff))?.exit(sync_exit(&diff)))
        }
        P::Shader { profile, settings, save: keep } => {
            let client = session.client().await?;
            let ProfileRevision { mut spec, .. } = get(&client, profile).await?;
            let settings = settings.map(|path| absolute(&path)).transpose()?;
            let request = Request::ProfilesShader { spec: Box::new(spec.clone()), settings };
            let report: ShaderReport = client.call(request).await?;
            if let (true, Some(found), Some(shader)) = (keep, &report.settings, &mut spec.shader) {
                shader.preset = None;
                shader.options = found.values.clone();
                let request = Request::ProfilesSave { spec: Box::new(spec) };
                let _: ProfileRevision = client.call(request).await?;
            }
            Reply::new(&report, text::shader(&report, keep))
        }
        P::Delete { profile } => {
            let client = session.client().await?;
            let ProfileRevision { profile_id, spec, .. } = get(&client, profile).await?;
            let done: Empty = client.call(Request::ProfilesDelete { profile_id }).await?;
            Reply::new(&done, format!("Deleted {}.", spec.name))
        }
    }
}

/// A sync succeeds only if the worker can use the profile afterwards.
fn sync_exit(diff: &DiffReport) -> ExitCode {
    if diff.ready {
        ExitCode::Success
    } else if let Some(problem) = diff.problems.first() {
        problem.exit_code()
    } else if !diff.approvals.is_empty() {
        ExitCode::AuthorizationRequired
    } else {
        ExitCode::IncompatibleProfile
    }
}

pub async fn assets(session: &Session, command: args::Assets) -> Result<Reply> {
    let args::Assets::Import { path, kind } = command;
    let request = Request::AssetsImport { path: absolute(&path)?, kind };
    let imported: ImportResult = session.client().await?.call(request).await?;
    Reply::new(&imported, text::imported(&imported))
}

pub async fn catalog(session: &Session, command: args::Catalog) -> Result<Reply> {
    match command {
        args::Catalog::Search { query, kind, minecraft } => {
            let request = Request::CatalogSearch { query, kind, minecraft };
            let found: Vec<CatalogProject> = session.client().await?.call(request).await?;
            Reply::new(&found, text::catalog(&found))
        }
        args::Catalog::Resolve { project: project_id, kind, version: version_id, minecraft } => {
            let client = session.client().await?;
            if kind == ImportKind::Mod {
                let request = Request::CatalogResolve { project_id, version_id, minecraft };
                let mods: Vec<ModEntry> = client.call(request).await?;
                return Reply::new(&mods, text::mods(&mods));
            }
            let request = Request::CatalogResolvePack { project_id, version_id, kind, minecraft };
            let pack: ImportResult = client.call(request).await?;
            Reply::new(&pack, text::imported(&pack))
        }
    }
}

pub async fn validate(session: &Session, args: args::Validate) -> Result<Reply> {
    let report = validation(session, args).await?;
    let exit = match report.errors.first() {
        _ if report.valid => ExitCode::Success,
        Some(error) => error.exit_code(),
        None => ExitCode::InvalidInput,
    };
    Ok(Reply::new(&report, text::validation(&report))?.exit(exit))
}

pub async fn validation(session: &Session, args: args::Validate) -> Result<ValidationReport> {
    let text = read_text(&args.file, "manifest")?;
    let manifest = match Manifest::parse(&text) {
        Ok(manifest) => manifest,
        Err(error) => return Ok(rejected(error)),
    };
    let base_dir = base_dir(&args.file)?;
    let offline = check_offline(&manifest, Path::new(&base_dir), args.output.as_deref());
    if args.worker.is_none() || !offline.valid {
        return Ok(offline);
    }
    let client = session.client().await?;
    let mut reports = Vec::new();
    for shot in manifest.shots() {
        let request = Request::Validate(Box::new(SubmitShot {
            manifest: shot.clone(),
            base_dir: base_dir.clone(),
            worker: args.worker.clone(),
            output_dir: args.output.as_deref().map(absolute).transpose()?,
            output_label: args.output.as_ref().map(|o| o.to_string_lossy().into_owned()),
            project: None,
        }));
        reports.push(client.call(request).await?);
    }
    Ok(merge(&manifest, reports))
}

pub async fn submit(session: &Session, args: args::Submit) -> Result<Reply> {
    let submitted = submission(session, args).await?;
    Reply::new(&submitted, text::submitted(&submitted))
}

pub async fn submission(session: &Session, args: args::Submit) -> Result<Submitted> {
    let args::Submit { file, worker, output, project } = args;
    let manifest = Manifest::parse(&read_text(&file, "manifest")?)?;
    let base_dir = base_dir(&file)?;
    let output_dir = absolute(&output)?;
    let output_label = Some(output.to_string_lossy().into_owned());
    let request = match manifest {
        Manifest::Shot(manifest) => Request::Submit(Box::new(SubmitShot {
            manifest: *manifest,
            base_dir,
            worker,
            output_dir: Some(output_dir),
            output_label,
            project,
        })),
        Manifest::Batch(manifest) => Request::SubmitBatch(Box::new(SubmitBatch {
            manifest,
            base_dir,
            worker,
            output_dir,
            output_label,
            project,
        })),
    };
    session.client().await?.call(request).await
}

pub async fn jobs(session: &Session, command: args::Jobs) -> Result<Reply> {
    use args::Jobs as J;
    let job = async |request| {
        let job: Job = session.client().await?.call(request).await?;
        Reply::new(&job, text::job(&job))
    };
    match command {
        J::Get { job: job_id } => job(Request::JobsGet { job_id }).await,
        J::Cancel { job: job_id } => job(Request::JobsCancel { job_id }).await,
        J::Retry { job: job_id } => job(Request::JobsRetry { job_id }).await,
        J::List { batch, state, external_id, project, limit } => {
            let filter = JobFilter { batch_id: batch, external_id, project, states: state, limit };
            let jobs: Vec<Job> = session.client().await?.call(Request::JobsList(filter)).await?;
            Reply::new(&jobs, text::jobs(&jobs))
        }
        J::Fetch { job: job_id, output } => {
            let request = Request::JobsFetch { job_id, output: absolute(&output)? };
            let mut artifacts: Artifacts = session.client().await?.call(request).await?;
            // The service only knows the absolute directory. Scripts get it as they wrote it, like in events.
            let dir = output.strip_prefix(".").unwrap_or(&output);
            let Artifacts { video, report, log, files } = &mut artifacts;
            for path in [Some(video), Some(report), log.as_mut()].into_iter().flatten() {
                if let Some(name) = Path::new(path.as_str()).file_name() {
                    *path = dir.join(name).to_string_lossy().into_owned();
                }
            }
            for path in files {
                let mut names = Path::new(path.as_str()).components().rev();
                if let (Some(name), Some(parent)) = (names.next(), names.next()) {
                    *path = dir.join(parent).join(name).to_string_lossy().into_owned();
                }
            }
            Reply::new(&artifacts, text::artifacts(&artifacts))
        }
        J::Logs { job: job_id, attempt } => {
            let logs: Vec<AttemptLog> =
                session.client().await?.call(Request::JobsLogs { job_id, attempt }).await?;
            Reply::new(&logs, text::logs(&logs))
        }
        J::Wait { target, timeout } => crate::watch::wait(session, target, timeout).await,
    }
}

pub async fn batches(session: &Session, command: args::Batches) -> Result<Reply> {
    let args::Batches::RetryFailed { batch } = command;
    let request = Request::BatchesRetryFailed { batch_id: batch };
    let jobs: Vec<Job> = session.client().await?.call(request).await?;
    Reply::new(&jobs, text::jobs(&jobs))
}

pub async fn queue(session: &Session, command: args::Queue) -> Result<Reply> {
    let request = match command {
        args::Queue::Pause => Request::QueuePause,
        args::Queue::Resume => Request::QueueResume,
    };
    let status: Status = session.client().await?.call(request).await?;
    Reply::new(&status, text::status(&status))
}

pub async fn devices(session: &Session, command: args::Devices) -> Result<Reply> {
    use args::Devices as D;
    let client = session.client().await?;
    match command {
        D::Identity => {
            let id: String = client.call(Request::DevicesIdentity).await?;
            Reply::new(&id, id.clone())
        }
        D::Internet { listen: true } => {
            let invitation: PairingSession = client.call(Request::DevicesInternetListen).await?;
            Reply::new(
                &invitation,
                format!(
                    "{}:{}\nExpires at {}",
                    invitation.addresses[0], invitation.code, invitation.expires_at.0
                ),
            )
        }
        D::Internet { listen: false } => {
            let mut line = String::new();
            std::io::stdin().read_line(&mut line)?;
            let (address, code) = line
                .trim()
                .split_once(':')
                .filter(|(a, _)| a.starts_with("fp1-"))
                .ok_or_else(|| Error::invalid("Paste a complete internet invitation."))?;
            let device: PeerRecord = client
                .call(Request::DevicesPairConnect { address: address.into(), code: code.into() })
                .await?;
            Reply::new(&device, format!("Paired with {} ({}).", device.name, device.id))
        }
        D::List => {
            let devices: Vec<PeerRecord> = client.call(Request::DevicesList).await?;
            Reply::new(&devices, text::devices(&devices))
        }
        D::Discover => {
            let found: Discovery = client.call(Request::DevicesDiscover).await?;
            Reply::new(&found, text::discovery(&found))
        }
        D::Pair { address: Some(address), code: Some(code), .. } => {
            let device: PeerRecord = client.call(Request::DevicesPairConnect { address, code }).await?;
            let text = format!(
                "Paired with {} ({}). The devices it trusts join this one's network within a minute.",
                device.name, device.id
            );
            Reply::new(&device, text)
        }
        D::Pair { cancel: true, .. } => {
            let done: Empty = client.call(Request::DevicesPairCancel).await?;
            Reply::new(&done, "Stopped listening.")
        }
        D::Pair { .. } => {
            let session: PairingSession = client.call(Request::DevicesPairListen).await?;
            Reply::new(&session, text::pairing(&session))
        }
        D::Revoke { device } => {
            let PeerRecord { id: peer_id, name, .. } = find_device(&client, &device).await?;
            let done: Empty = client.call(Request::DevicesRevoke { peer_id }).await?;
            Reply::new(&done, format!("Removed {name} from the network."))
        }
        D::Permissions { device, allow, ask, deny } => {
            let mut device = find_device(&client, &device).await?;
            let changes = [(allow, Grant::Allow), (ask, Grant::Ask), (deny, Grant::Deny)];
            let changed = changes.iter().any(|(list, _)| !list.is_empty());
            // The strictest wins if one permission is given twice.
            for (permissions, grant) in changes {
                device.permissions.0.extend(permissions.into_iter().map(|p| (p, grant)));
            }
            if changed {
                let request =
                    Request::DevicesSetPermissions { peer_id: device.id, permissions: device.permissions };
                device = client.call(request).await?;
            }
            Reply::new(&device, text::permissions(&device))
        }
    }
}

async fn find_device(client: &Client, wanted: &str) -> Result<PeerRecord> {
    let mut devices: Vec<PeerRecord> = client.call(Request::DevicesList).await?;
    if let Some(i) = devices.iter().position(|d| d.id.as_str() == wanted) {
        return Ok(devices.swap_remove(i));
    }
    devices.retain(|d| d.name == wanted && !d.revoked);
    match devices.len() {
        0 => Err(Error::not_found(format!("Device '{wanted}'"))),
        1 => Ok(devices.swap_remove(0)),
        _ => Err(Error::invalid(format!("Several devices are named '{wanted}'. Use the device ID."))),
    }
}

pub async fn approvals(session: &Session, command: args::Approvals) -> Result<Reply> {
    let client = session.client().await?;
    let (approval_id, grant) = match command {
        args::Approvals::List { all } => {
            let list: Vec<Approval> = client.call(Request::ApprovalsList { pending_only: !all }).await?;
            return Reply::new(&list, text::approvals(&list));
        }
        args::Approvals::Approve { approval } => (approval, true),
        args::Approvals::Deny { approval } => (approval, false),
    };
    let decided: Approval = client.call(Request::ApprovalsDecide { approval_id, grant }).await?;
    Reply::new(&decided, text::approvals(std::slice::from_ref(&decided)))
}

pub async fn cache(session: &Session, command: args::Cache) -> Result<Reply> {
    let request = match command {
        args::Cache::Info => Request::CacheInfo,
        args::Cache::Evict { target_bytes } => Request::CacheEvict { target_bytes },
    };
    let info: CacheInfo = session.client().await?.call(request).await?;
    Reply::new(&info, text::cache(&info))
}

pub async fn settings(session: &Session, command: args::Settings) -> Result<Reply> {
    let client = session.client().await?;
    let current: Settings = client.call(Request::SettingsGet).await?;
    match command {
        args::Settings::Get { key: None } => Reply::new(&current, text::json(&current)),
        args::Settings::Get { key: Some(key) } => {
            let mut settings = Reply::new(&current, "")?.value;
            let value = locate(&mut settings, &key)?;
            Reply::new(value, text::json(value))
        }
        args::Settings::Set { key, value } => {
            let settings = Box::new(changed(&current, &key, &value)?);
            let saved: Settings = client.call(Request::SettingsSet(settings)).await?;
            Reply::new(&saved, text::json(&saved))
        }
    }
}

/// Finds a dotted name. Missing optional groups become empty ones.
fn locate<'a>(settings: &'a mut Value, key: &str) -> Result<&'a mut Value> {
    let unknown = || Error::not_found(format!("Setting '{key}'"));
    let mut place = settings;
    for part in key.split('.') {
        if place.is_null() {
            *place = Value::Object(Default::default());
            place = &mut place[part];
        } else {
            place = place.get_mut(part).ok_or_else(unknown)?;
        }
    }
    Ok(place)
}

fn changed(current: &Settings, key: &str, value: &str) -> Result<Settings> {
    let apply = |value: Value| {
        let mut settings = serde_json::to_value(current)
            .map_err(|e| Error::internal(format!("The settings could not be encoded: {e}")))?;
        *locate(&mut settings, key)? = value;
        serde_json::from_value(settings)
            .map_err(|e| Error::invalid(format!("Setting '{key}' does not accept this value: {e}.")))
    };
    let text = || Value::String(value.to_owned());
    match serde_json::from_str(value) {
        // A device may be named `42`.
        Ok(parsed) => apply(parsed).or_else(|error| apply(text()).map_err(|_| error)),
        Err(_) => apply(text()),
    }
}

pub async fn support(session: &Session, args::Support::Preview: args::Support) -> Result<Reply> {
    let bundle: SupportBundle = session.client().await?.call(Request::SupportPreview).await?;
    Reply::new(&bundle, bundle.text.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_setting_changes_at_a_time() {
        let old = Settings::default();
        let set = |key, value| changed(&old, key, value);
        assert_eq!(set("idle_timeout_seconds", "30").unwrap().idle_timeout_seconds, 30);
        assert!(set("roles.worker", "true").unwrap().roles.worker);
        assert_eq!(set("device_name", "Studio").unwrap().device_name, "Studio");
        assert_eq!(set("device_name", "42").unwrap().device_name, "42");
        assert_eq!(
            set("flashback.source_instance", "/instances/a").unwrap().flashback.unwrap().source_instance,
            "/instances/a"
        );
        assert_eq!(set("roles.workr", "true").unwrap_err().code, ErrorCode::NotFound);
        assert_eq!(set("max_retries", "many").unwrap_err().code, ErrorCode::InvalidInput);
        assert_eq!(set("flashback.nope", "1").unwrap_err().code, ErrorCode::InvalidInput);
    }
}
