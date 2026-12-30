//! Answers every method of the local API.

use crate::{
    blocking,
    service::Inner,
    submit::ProfileObjects,
    transfer::{self, fetch_log},
};
use async_trait::async_trait;
use frameport_core::{
    API_VERSION, EVENT_VERSION, Error, ErrorCode, JobId, MANIFEST_VERSION, Result, Stage,
    api::{
        AttemptLog, Capabilities, Empty, Hardware, ImportKind, ImportResult, JobFilter, OverallState,
        Request, Settings, ShaderReport, Status, WatchRequest, WatchSnapshot,
    },
    job::{Job, JobState},
    profile::{DiffReport, ProfileRevision, ProfileSpec},
};
use frameport_ipc::{Handler, WatchEvents};
use frameport_profiles::{Facts, Limits, modrinth::Modrinth};
use frameport_store::{LogRole, MAX_LOG_BYTES};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    fs::File,
    io::Read,
    path::PathBuf,
    sync::{Arc, LazyLock},
};

const MAX_NAME_CHARS: usize = 64;
const MAX_AUTOMATIC_RETRIES: u32 = 20;

pub(crate) struct Api(pub Arc<Inner>);

fn reply(result: impl Serialize) -> Result<Value> {
    serde_json::to_value(result).map_err(|_| Error::internal("The reply could not be encoded."))
}

#[async_trait]
impl Handler for Api {
    async fn watch(&self, request: WatchRequest) -> Result<(WatchSnapshot, WatchEvents)> {
        self.0.watch(request).await
    }

    async fn call(&self, request: Request) -> Result<Value> {
        let inner = &self.0;
        match request {
            Request::Status => reply(inner.status().await?),
            Request::WorkersList => reply(inner.workers().await?),
            Request::Capabilities => reply(inner.capabilities().await?),

            Request::ProfilesList => reply(inner.with_store(|s| s.db.profiles()).await?),
            Request::ProfilesGet { profile } => {
                reply(inner.with_store(move |s| s.db.profile(&profile)).await?)
            }
            Request::ProfilesSave { spec } => reply(inner.save_profile(*spec).await?),
            Request::ProfilesDelete { profile_id } => {
                inner.with_store(move |s| s.db.delete_profile(&profile_id)).await?;
                reply(Empty {})
            }
            Request::ProfilesDiff { profile, worker } => {
                let (revision, worker) = inner.profile_on(profile, &worker).await?;
                reply(worker.diff(crate::SELF, &revision).await?)
            }
            Request::ProfilesSync { profile, worker } => reply(inner.sync_profile(profile, &worker).await?),
            Request::ProfilesShader { spec, settings } => reply(inner.shader(*spec, settings).await?),
            Request::AssetsImport { path, kind } => reply(inner.import(path, kind).await?),
            Request::CatalogSearch { query, kind, minecraft } => {
                reply(Modrinth::new(None)?.search(&query, kind, &minecraft).await?)
            }
            Request::CatalogResolve { project_id, version_id, minecraft } => {
                let store = Arc::new(ProfileObjects(inner.store.objects.clone()));
                let (mods, warnings) = Modrinth::new(None)?
                    .install_mod(&project_id, version_id.as_deref(), &minecraft, store, &Limits::default())
                    .await?;
                for warning in warnings {
                    tracing::warn!("{warning}");
                }
                reply(mods)
            }
            Request::CatalogResolvePack { project_id, version_id, kind, minecraft } => {
                let store = Arc::new(ProfileObjects(inner.store.objects.clone()));
                let version = version_id.as_deref();
                let limits = Limits::default();
                let modrinth = Modrinth::new(None)?;
                reply(modrinth.install_pack(&project_id, version, &minecraft, kind, store, &limits).await?)
            }

            Request::Validate(shot) => reply(inner.validate(*shot).await?),
            Request::Submit(shot) => reply(inner.submit_shot(*shot).await?),
            Request::SubmitBatch(batch) => reply(inner.submit_batch(*batch).await?),

            Request::JobsGet { job_id } => {
                let job = inner.with_store(move |s| s.db.job(&job_id)).await?;
                reply(inner.progress.overlay(job))
            }
            Request::JobsList(filter) => {
                let jobs = inner.with_store(move |s| s.db.jobs(&filter)).await?;
                reply(jobs.into_iter().map(|j| inner.progress.overlay(j)).collect::<Vec<Job>>())
            }
            Request::JobsCancel { job_id } => reply(inner.cancel(job_id).await?),
            Request::JobsRetry { job_id } => reply(inner.retry(job_id).await?),
            Request::BatchesRetryFailed { batch_id } => {
                let (jobs, _) = inner.with_store(move |s| s.db.retry_failed(&batch_id)).await?;
                jobs.iter().for_each(|job| inner.requeued(job));
                reply(jobs)
            }
            Request::JobsFetch { job_id, output } => reply(inner.fetch(job_id, output).await?),
            Request::JobsLogs { job_id, attempt } => reply(inner.logs(job_id, attempt).await?),
            Request::Watch(_) => Err(Error::internal("The transport handles watches separately.")),

            Request::QueuePause => reply(inner.set_paused(true).await?),
            Request::QueueResume => reply(inner.set_paused(false).await?),

            Request::DevicesList => reply(inner.devices().await?),
            Request::DevicesDiscover => reply(inner.discover().await?),
            Request::DevicesPairListen => reply(inner.pair_listen(false).await?),
            Request::DevicesInternetListen => reply(inner.pair_listen(true).await?),
            Request::DevicesIdentity => reply(inner.public_id().await?),
            Request::DevicesConnect { peer_id } => {
                if let Some(remote) = inner.network.remote(&peer_id) {
                    remote.request_connection();
                }
                reply(Empty {})
            }
            Request::DevicesPairConnect { address, code } => {
                reply(inner.pair_connect(&address, &code).await?)
            }
            Request::DevicesPairCancel => {
                inner.pair_cancel();
                reply(Empty {})
            }
            Request::DevicesRevoke { peer_id } => {
                inner.revoke(peer_id).await?;
                reply(Empty {})
            }
            Request::DevicesSetPermissions { peer_id, permissions } => {
                reply(inner.with_store(move |s| s.db.set_permissions(&peer_id, &permissions)).await?)
            }

            Request::ApprovalsList { pending_only } => {
                reply(inner.with_store(move |s| s.db.approvals(pending_only)).await?)
            }
            Request::ApprovalsDecide { approval_id, grant } => {
                let decided = inner.with_store(move |s| s.db.decide_approval(&approval_id, grant)).await?;
                reply(decided.0)
            }

            Request::CacheInfo => reply(inner.with_store(|s| s.objects.info()).await?),
            Request::CacheEvict { target_bytes } => {
                reply(inner.with_store(move |s| s.objects.evict(target_bytes)).await?)
            }
            Request::SettingsGet => reply(inner.settings()),
            Request::SettingsSet(settings) => reply(inner.change_settings(*settings).await?),
            Request::SupportPreview => reply(inner.support_bundle().await?),
            Request::ServiceStop { mode } => {
                inner.request_stop(mode);
                reply(Empty {})
            }
        }
    }
}

/// It does not change while the service runs.
static HARDWARE: LazyLock<Hardware> = LazyLock::new(frameport_render::hardware);

impl Inner {
    pub async fn status(&self) -> Result<Status> {
        let open = JobState::ALL.into_iter().filter(|s| !s.is_terminal()).collect();
        let (jobs, queue_paused, approvals, cursor) = self
            .with_store(move |s| {
                let jobs = s.db.jobs(&JobFilter { states: open, ..Default::default() })?;
                Ok((jobs, s.db.queue_paused()?, s.db.approvals(true)?.len(), s.db.latest_cursor()?))
            })
            .await?;
        let (active, waiting): (Vec<_>, Vec<_>) = jobs.into_iter().partition(|j| j.state.is_active());
        let hosted = self.hosted().await?;
        let settings = self.settings();
        let mut problems = self.problems();
        problems.extend(self.network.problems());
        let here = self.local.last_info().map(|i| i.renderers).unwrap_or_default();
        if settings.roles.worker && here.is_empty() {
            let message = "This device is a worker but has no renderer. Set one up in the settings.";
            problems.push(Error::new(ErrorCode::RendererUnavailable, Stage::Preflight, message));
        }
        problems.extend(here.iter().filter(|r| !r.available).flat_map(|r| r.problems.clone()));
        let hardware = settings.roles.worker.then(|| HARDWARE.clone());
        let reachable = !here.is_empty() || self.network.any_connected();
        let state = if !problems.is_empty() || approvals > 0 {
            OverallState::Attention
        } else if !active.is_empty() || hosted > 0 || self.local.outstanding() > 0 {
            OverallState::Active
        } else if queue_paused {
            OverallState::Paused
        } else if reachable {
            OverallState::Ready
        } else {
            OverallState::Offline
        };
        Ok(Status {
            app_version: env!("CARGO_PKG_VERSION").into(),
            api_version: API_VERSION,
            state,
            roles: settings.roles,
            queue_paused,
            queued: waiting.len() as u32,
            active: active.into_iter().map(|j| j.id).collect(),
            hosted,
            pending_approvals: approvals as u32,
            cursor,
            problems,
            hardware,
        })
    }

    pub async fn capabilities(&self) -> Result<Capabilities> {
        let profiles = self.with_store(|s| s.db.profiles()).await?;
        Ok(Capabilities {
            app_version: env!("CARGO_PKG_VERSION").into(),
            api_version: API_VERSION,
            manifest_versions: vec![MANIFEST_VERSION],
            event_version: EVENT_VERSION,
            workers: self.workers().await?,
            profiles: profiles.into_iter().map(|p| p.spec.name).collect(),
        })
    }

    async fn set_paused(&self, paused: bool) -> Result<Status> {
        self.with_store(move |s| s.db.set_queue_paused(paused).map(drop)).await?;
        self.poke();
        self.status().await
    }

    async fn save_profile(&self, spec: ProfileSpec) -> Result<ProfileRevision> {
        self.with_store(move |store| {
            let assets: Vec<_> = frameport_profiles::transferable_assets(&spec).into_iter().collect();
            let missing = store.objects.missing(&assets)?;
            if !missing.is_empty() {
                let message =
                    "Some files of this profile were never imported here. Import them, then save again.";
                let digests: Vec<_> = missing.iter().map(|n| &n.digest).collect();
                return Err(Error::new(ErrorCode::InputMissing, Stage::Request, message)
                    .with_details(json!({ "missing": digests })));
            }
            let digests: Vec<_> = assets.into_iter().map(|(digest, _)| digest).collect();
            let _hold = store.objects.hold(&digests)?;
            let mut facts = Facts::load(&spec, &ProfileObjects(store.objects.clone()), &Limits::default())?;
            // The mod, the pack and the options that depend on both can only be
            // changed one after the other. Shots are still refused until they fit.
            if spec.mods.iter().any(|m| m.id == frameport_profiles::euphoria::MOD_ID) {
                (facts.shader, facts.patch_problem) = (None, None);
            }
            if let Some(error) = frameport_profiles::validate(&spec, &facts).errors.into_iter().next() {
                return Err(error);
            }
            store.db.save_profile(&spec)
        })
        .await
    }

    async fn profile_on(
        &self,
        profile: String,
        worker: &str,
    ) -> Result<(ProfileRevision, Arc<dyn frameport_core::traits::WorkerEndpoint>)> {
        let revision = self.with_store(move |s| s.db.profile(&profile)).await?;
        let target = self.resolve_worker(Some(worker)).await?;
        Ok((revision, self.connected_endpoint(&target)?))
    }

    async fn sync_profile(&self, profile: String, worker: &str) -> Result<DiffReport> {
        let (revision, worker) = self.profile_on(profile, worker).await?;
        let synced = transfer::sync_profile(self, &*worker, &revision, Arc::new(|_, _| {})).await;
        // The new report names whatever is still in the way, such as an approval.
        let report = worker.diff(crate::SELF, &revision).await?;
        match synced {
            Err(e) if report.problems.is_empty() && report.approvals.is_empty() => Err(e),
            _ => Ok(report),
        }
    }

    async fn import(&self, path: String, kind: ImportKind) -> Result<ImportResult> {
        let path = PathBuf::from(path);
        if !path.is_absolute() {
            return Err(Error::invalid("The path must be absolute."));
        }
        let store = ProfileObjects(self.store.objects.clone());
        blocking(move || frameport_profiles::import(&path, kind, None, &store, &Limits::default())).await
    }

    async fn shader(&self, spec: ProfileSpec, settings: Option<String>) -> Result<ShaderReport> {
        const MAX_SETTINGS_BYTES: u64 = 1 << 20;
        let store = ProfileObjects(self.store.objects.clone());
        blocking(move || {
            let text = settings
                .map(|path| {
                    let path = PathBuf::from(path);
                    if !path.is_absolute() {
                        return Err(Error::invalid("The path must be absolute."));
                    }
                    let mut data = Vec::new();
                    File::open(&path)?.take(MAX_SETTINGS_BYTES + 1).read_to_end(&mut data)?;
                    if data.len() as u64 > MAX_SETTINGS_BYTES {
                        return Err(Error::invalid("This file is too large for shader settings."));
                    }
                    String::from_utf8(data).map_err(|_| Error::invalid("This is not a text file."))
                })
                .transpose()?;
            frameport_profiles::shader::report(&spec, &store, text.as_deref())
        })
        .await
    }

    /// Stored logs, and what the worker has so far for a running attempt.
    async fn logs(&self, id: JobId, attempt: Option<u32>) -> Result<Vec<AttemptLog>> {
        let copy = id.clone();
        let (job, mut logs) = self
            .with_store(move |s| Ok((s.db.job(&copy)?, s.db.logs(LogRole::Controller, &copy, attempt)?)))
            .await?;
        let wanted = attempt.is_none_or(|n| n == job.attempt);
        if wanted
            && job.state.is_active()
            && !logs.iter().any(|l| l.attempt == job.attempt)
            && let Some(worker) = self.endpoint(&job.worker)
            && let Ok(text) = fetch_log(&*worker, &id, job.attempt).await
            && !text.is_empty()
        {
            let truncated = text.len() >= MAX_LOG_BYTES;
            logs.push(AttemptLog { attempt: job.attempt, text, truncated });
        }
        Ok(logs)
    }

    async fn change_settings(self: &Arc<Self>, settings: Settings) -> Result<Settings> {
        check_settings(&settings)?;
        let copy = settings.clone();
        self.with_store(move |s| s.db.set_settings(&copy)).await?;
        self.settings.send_replace(settings);
        if self.local.outstanding() == 0 {
            self.apply_local_worker().await;
        } else {
            // Applies once the accepted renders are finished.
            let inner = self.clone();
            self.spawn(async move { inner.apply_local_worker().await });
        }
        self.apply_network(false).await;
        self.enforce_cache_limit().await;
        Ok(self.settings())
    }
}

fn check_settings(settings: &Settings) -> Result<()> {
    let host = &settings.coordinator_host;
    if !host.is_empty()
        && (host.len() > 253
            || host.split('.').any(|label| {
                label.is_empty()
                    || label.len() > 63
                    || label.starts_with('-')
                    || label.ends_with('-')
                    || !label.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
            }))
    {
        return Err(Error::invalid("Use a lowercase coordinator DNS name without a scheme, port or path."));
    }
    let name = &settings.device_name;
    if name.trim().is_empty() || name.chars().count() > MAX_NAME_CHARS || name.chars().any(char::is_control) {
        return Err(Error::invalid("The device name must be 1 to 64 printable characters."));
    }
    if settings.max_retries > MAX_AUTOMATIC_RETRIES {
        return Err(Error::invalid(format!("max_retries must be at most {MAX_AUTOMATIC_RETRIES}.")));
    }
    if settings.flashback.as_ref().is_some_and(|f| !PathBuf::from(&f.source_instance).is_absolute()) {
        return Err(Error::invalid("The Flashback instance must be an absolute path."));
    }
    Ok(())
}
