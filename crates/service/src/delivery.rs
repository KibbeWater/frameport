//! Brings a finished render to its output directory.
//!
//! Everything is received and checked in a temporary file next to its final
//! place. Then the log, the report and the video appear in that order. Every
//! step can be repeated after a crash.

use crate::{
    SELF, blocking,
    publish::{self, failed, occupied},
    service::Inner,
    submit::{Names, digest_file},
    transfer::{fetch_log, interrupted},
};
use frameport_core::{
    Error, ErrorCode, JobId, Result, Stage, Timestamp,
    api::JobFilter,
    job::{Artifacts, JobState, MediaCheck, MediaInfo, RenderReport, Timing},
    peer::{ArtifactKind, WorkerResult},
    traits::{MediaExpectation, WorkerEndpoint},
};
use frameport_store::{Change, Delivery, JobRecord, LogRole, Store, ensure_space};
use std::{
    collections::HashMap,
    io::{ErrorKind, SeekFrom},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt},
    sync::OwnedMutexGuard,
    time::timeout,
};

const REPORT_VERSION: u32 = 1;
/// Whole downloads before a digest mismatch is given up on.
const DOWNLOADS: usize = 3;
/// A stream that sends nothing for this long counts as lost.
const STALLED: Duration = Duration::from_secs(60);

/// Moments at which a crash leaves a different state behind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Step {
    /// A lane chose a job and asked its worker about it.
    Chosen,
    Received,
    Planned,
    LogPublished,
    ReportPublished,
    VideoPublished,
    Completed,
}

/// A result that waits on a worker.
pub(crate) struct Shipment {
    pub record: JobRecord,
    pub worker: Arc<dyn WorkerEndpoint>,
    /// The attempt that made the video. Lower than the job's own if an
    /// earlier export is delivered again.
    pub source: u32,
    pub result: WorkerResult,
    pub transfer_ms: Option<u64>,
}

/// Lets one delivery of a job run at a time. The lane and a fetch may use the
/// same output directory, and with it the same temporary file.
#[derive(Default)]
pub(crate) struct Deliveries(Mutex<HashMap<JobId, Arc<tokio::sync::Mutex<()>>>>);

impl Deliveries {
    pub async fn turn(&self, job: &JobId) -> OwnedMutexGuard<()> {
        let turn = {
            let mut jobs = crate::lock(&self.0);
            jobs.retain(|_, turn| Arc::strong_count(turn) > 1);
            jobs.entry(job.clone()).or_default().clone()
        };
        turn.lock_owned().await
    }
}

/// Received, checked and ready to appear.
pub(crate) struct Ready {
    dir: PathBuf,
    names: Names,
    /// `None` if the same video is in place already.
    temp: Option<PathBuf>,
    log: String,
    report: String,
    delivery: Delivery,
}

fn report_key(job: &JobId, attempt: u32) -> String {
    format!("service.report.{job}.{attempt}")
}

/// Marks a failed use of the database. The export is fine, so trying again helps.
fn unrecorded(stage: Stage) -> impl FnOnce(Error) -> Error {
    move |e| e.at(stage).retryable(true)
}

fn temp_name(job: &JobId, source: u32) -> String {
    format!(".frameport-{job}-{source}.part")
}

/// Paths as the caller spelled the directory.
fn artifacts(names: &Names, label: &str) -> Artifacts {
    let label = label.strip_prefix("./").or_else(|| label.strip_prefix(".\\")).unwrap_or(label);
    let dir = Path::new(if label == "." { "" } else { label });
    let path = |name: &str| dir.join(name).to_string_lossy().into_owned();
    Artifacts { video: path(&names.video), report: path(&names.report), log: Some(path(&names.log)) }
}

fn job_artifacts(record: &JobRecord) -> Artifacts {
    let label = record.output_label.as_deref().unwrap_or(&record.output_dir);
    artifacts(&Names::of(&record.manifest), label)
}

fn delivery_to(dir: &Path, names: &Names, video: &MediaInfo) -> Delivery {
    Delivery {
        directory: dir.to_str().unwrap_or_default().to_owned(),
        video: names.video.clone(),
        report: names.report.clone(),
        log: Some(names.log.clone()),
        digest: video.digest.clone(),
        bytes: video.bytes,
    }
}

fn is_video(path: &Path, delivery: &Delivery) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file() && m.len() == delivery.bytes)
        && digest_file(path).is_ok_and(|(digest, _)| digest == delivery.digest)
}

fn millis_between(from: Option<&Timestamp>, to: Option<&Timestamp>) -> Option<u64> {
    let (from, to) = (from?.unix_millis()?, to?.unix_millis()?);
    u64::try_from(to - from).ok()
}

/// Removes what an unfinished delivery left in the output directory.
pub(crate) async fn discard(record: &JobRecord, source: u32) {
    let temp = Path::new(&record.output_dir).join(temp_name(&record.job.id, source));
    let _ = tokio::fs::remove_file(temp).await;
}

impl Shipment {
    /// Downloads into `dir` and checks the video there. Repeating it after an
    /// interruption continues the download.
    pub async fn receive(&self, inner: &Inner, dir: &Path) -> Result<Ready> {
        let started = Instant::now();
        let (job, info) = (&self.record.job, &self.result.media.info);
        let names = Names::of(&self.record.manifest);
        let delivery = delivery_to(dir, &names, info);
        let temp = dir.join(temp_name(&job.id, self.source));
        let (target, space, wanted) = (dir.join(&names.video), dir.to_owned(), delivery.clone());
        let have = tokio::fs::metadata(&temp).await.map_or(0, |m| m.len());
        let in_place = blocking(move || {
            std::fs::create_dir_all(&space).map_err(|e| failed(&e))?;
            if publish::is_taken(&target) {
                return if is_video(&target, &wanted) { Ok(true) } else { Err(occupied(&wanted.video)) };
            }
            ensure_space(&space, wanted.bytes.saturating_sub(have)).map_err(|e| e.at(Stage::Return))?;
            Ok(false)
        })
        .await?;
        let file = if in_place { dir.join(&names.video) } else { temp.clone() };
        if !in_place {
            self.download(inner, &temp).await?;
        }
        let media = match self.check(inner, &file).await {
            Err(e) if condemns_export(&e) => {
                let (path, wanted) = (file.clone(), delivery.clone());
                let is_export = blocking(move || Ok(is_video(&path, &wanted))).await?;
                if !in_place {
                    let _ = tokio::fs::remove_file(&temp).await;
                }
                return Err(if is_export { e } else { disturbed() });
            }
            check => check?,
        };

        let log = fetch_log(&*self.worker, &job.id, self.source).await?;
        let return_ms = started.elapsed().as_millis() as u64;
        let (record, result) = (self.record.clone(), self.result.clone());
        let transfer_ms = self.transfer_ms;
        let (log, report) = inner
            .with_store(move |store| {
                let job = &record.job;
                // Read back, so that a repeated delivery writes the same bytes.
                store.db.replace_log(LogRole::Controller, &job.id, job.attempt, &log)?;
                let key = report_key(&job.id, job.attempt);
                let report = match store.db.value::<String>(&key)? {
                    Some(report) => report,
                    None => {
                        let report = report(store, &record, result, media, transfer_ms, return_ms)?;
                        store.db.set_value(&key, &report)?;
                        report
                    }
                };
                Ok((stored_log(store, &job.id, job.attempt)?, report))
            })
            .await
            .map_err(unrecorded(Stage::Return))?;
        Ok(Ready { dir: dir.to_owned(), names, temp: (!in_place).then_some(temp), log, report, delivery })
    }

    async fn download(&self, inner: &Inner, temp: &Path) -> Result<()> {
        let job = &self.record.job;
        let info = &self.result.media.info;
        for _ in 0..DOWNLOADS {
            let mut file = tokio::fs::File::options()
                .create(true)
                .write(true)
                .truncate(false)
                .open(temp)
                .await
                .map_err(|e| failed(&e))?;
            let mut have = file.metadata().await.map_err(|e| failed(&e))?.len();
            if have > info.bytes {
                file.set_len(0).await.map_err(|e| failed(&e))?;
                have = 0;
            }
            // Not opened for appending: Windows cannot shorten such a file.
            file.seek(SeekFrom::Start(have)).await.map_err(|e| failed(&e))?;
            let report = |have| {
                inner.progress.update(&job.id, job.attempt, |p| {
                    (p.bytes_received, p.bytes_to_receive) = (have, info.bytes);
                });
            };
            report(have);
            if have < info.bytes {
                let opened =
                    self.worker.open_artifact(SELF, &job.id, self.source, ArtifactKind::Video, have).await?;
                let mut data = opened.take(info.bytes - have);
                let mut buffer = vec![0; 256 * 1024];
                loop {
                    let read = timeout(STALLED, data.read(&mut buffer)).await;
                    let read = read.map_err(|_| interrupted(ErrorKind::TimedOut.into()))?;
                    let read = read.map_err(interrupted)?;
                    if read == 0 {
                        break;
                    }
                    file.write_all(&buffer[..read]).await.map_err(|e| failed(&e))?;
                    have += read as u64;
                    report(have);
                }
            }
            file.flush().await.map_err(|e| failed(&e))?;
            file.sync_all().await.map_err(|e| failed(&e))?;
            if have < info.bytes {
                return Err(interrupted(ErrorKind::UnexpectedEof.into()));
            }
            let path = temp.to_owned();
            let (digest, _) = blocking(move || digest_file(&path)).await.map_err(|e| e.at(Stage::Return))?;
            if digest == info.digest {
                return Ok(());
            }
            tracing::warn!(job = %job.id, "a returned video did not match its digest and is fetched again");
            tokio::fs::remove_file(temp).await.map_err(|e| failed(&e))?;
        }
        let message =
            "The returned video was damaged on the way several times. Check the network, then retry.";
        Err(Error::new(ErrorCode::DigestMismatch, Stage::Return, message))
    }

    /// Checks the received file on this device, whatever the worker said.
    async fn check(&self, inner: &Inner, file: &Path) -> Result<MediaCheck> {
        let revision = self.record.job.profile_revision.clone();
        let revision = inner.with_store(move |s| s.db.revision(&revision)).await;
        let revision = revision.map_err(unrecorded(Stage::Return))?;
        let settings = self.record.manifest.settings.clone();
        let frames = self.result.frames;
        let expect = MediaExpectation { settings, codec: revision.spec.export.codec, frames };
        let check = inner.options.verifier.verify(file, &expect).await?;
        if check.passed {
            return Ok(check);
        }
        let message = format!("The video does not match the shot: {}", check.discrepancies.join(" "));
        Err(Error::new(ErrorCode::OutputInvalid, Stage::Validate, message))
    }

    /// Publishes the files and completes the job. Must not be interrupted by
    /// a cancellation, because the video may already be visible.
    pub async fn complete(&self, inner: &Inner, ready: Ready) -> Result<()> {
        inner.reach(Step::Received).await;
        let (id, attempt) = (self.record.job.id.clone(), self.record.job.attempt);
        let delivery = ready.delivery.clone();
        let (job, plan) = (id.clone(), delivery.clone());
        let planned = inner.with_store(move |s| s.db.plan_delivery(&job, attempt, &plan)).await;
        planned.map_err(unrecorded(Stage::Publish))?;
        inner.reach(Step::Planned).await;
        ready.publish(inner).await?;
        inner.reach(Step::VideoPublished).await;
        let change = Change::Completed { artifacts: job_artifacts(&self.record), delivery };
        // If this fails, `finish_published` does it later.
        let recorded = inner.with_store(move |s| s.db.change_job(&id, attempt, change)).await;
        recorded.map_err(unrecorded(Stage::Publish))?;
        inner.reach(Step::Completed).await;
        Ok(())
    }
}

impl Ready {
    async fn publish(self, inner: &Inner) -> Result<()> {
        let Self { dir, names, temp, log, report, delivery } = self;
        let small = dir.join(format!(".frameport-{}.tmp", JobId::generate()));
        let write = |name: &str, content: &str| {
            let (dir, small, name, content) =
                (dir.clone(), small.clone(), name.to_owned(), content.to_owned());
            blocking(move || publish::write_new(&dir, &name, &small, content.as_bytes()))
        };
        write(&names.log, &log).await?;
        inner.reach(Step::LogPublished).await;
        let written = write(&names.report, &report).await;
        inner.reach(Step::ReportPublished).await;
        blocking(move || {
            let moved = written.and_then(|()| {
                // The small files must not be lost if the video is there.
                publish::sync_dir(&dir).map_err(|e| failed(&e))?;
                let Some(temp) = &temp else { return Ok(()) };
                let target = dir.join(&names.video);
                match publish::move_new(temp, &target) {
                    Err(e) if e.kind() != ErrorKind::AlreadyExists => return Err(failed(&e)),
                    Err(_) if !is_video(&target, &delivery) => return Err(occupied(&names.video)),
                    Err(_) => drop(std::fs::remove_file(temp)),
                    Ok(()) => {}
                }
                publish::sync_dir(&dir).map_err(|e| failed(&e))
            });
            if moved.is_err() && !is_video(&dir.join(&names.video), &delivery) {
                // Without its video the rest would only be in the way of a retry.
                for (name, content) in [(&names.log, &log), (&names.report, &report)] {
                    let path = dir.join(name);
                    if publish::holds(&path, content.as_bytes()) {
                        let _ = std::fs::remove_file(path);
                    }
                }
            }
            moved
        })
        .await
    }
}

fn stored_log(store: &Store, job: &JobId, attempt: u32) -> Result<String> {
    let logs = store.db.logs(LogRole::Controller, job, Some(attempt))?;
    Ok(logs.into_iter().map(|l| l.text).collect())
}

fn report(
    store: &Store,
    record: &JobRecord,
    result: WorkerResult,
    media: MediaCheck,
    transfer_ms: Option<u64>,
    return_ms: u64,
) -> Result<String> {
    let job = &record.job;
    let attempts = store.db.attempts(&job.id)?;
    let attempt = attempts.iter().find(|a| a.attempt == job.attempt);
    let created = attempt.map(|a| &a.created_at);
    let report = RenderReport {
        schema_version: REPORT_VERSION,
        job_id: job.id.clone(),
        external_id: job.external_id.clone(),
        attempt: job.attempt,
        manifest: record.manifest.clone(),
        profile_revision: job.profile_revision.clone(),
        input_digest: job.input_digest.clone(),
        renderer: record.manifest.renderer.clone(),
        renderer_version: result.renderer_version,
        encoder: result.encoder,
        media,
        substitutions: result.substitutions,
        timing: Timing {
            queued_ms: millis_between(created, attempt.and_then(|a| a.started_at.as_ref())),
            transfer_ms,
            return_ms: Some(return_ms),
            total_ms: millis_between(created, Some(&Timestamp::now())),
            ..result.timing
        },
        log: job_artifacts(record).log,
    };
    let mut text = serde_json::to_string_pretty(&report)
        .map_err(|_| Error::internal("The report could not be written.").at(Stage::Publish))?;
    text.push('\n');
    Ok(text)
}

impl Inner {
    #[cfg_attr(not(test), allow(clippy::unused_async))]
    pub async fn reach(&self, step: Step) {
        #[cfg(test)]
        if *crate::lock(&self.crash.at) == Some(step) {
            self.crash.reached.notify_one();
            self.crash.resume.notified().await;
        }
        #[cfg(not(test))]
        let _ = step;
    }

    /// Copies a finished result to another directory. Also reaches a result
    /// that could not be delivered but is still on the worker.
    pub async fn fetch(self: &Arc<Self>, id: JobId, output: String) -> Result<Artifacts> {
        let dir = PathBuf::from(&output);
        if !dir.is_absolute() {
            return Err(Error::invalid("The output directory must be an absolute path."));
        }
        // The lane may deliver it meanwhile, so the job is read afterwards.
        let _turn = self.deliveries.turn(&id).await;
        let record = self.with_store(move |s| s.db.job_record(&id)).await?;
        let paths = artifacts(&Names::of(&record.manifest), &output);
        let ready = if record.job.state == JobState::Completed {
            let to = dir.clone();
            self.with_store(move |store| copy_delivered(store, &record, &to)).await?
        } else {
            let shipment = self.retained(&record).await?.ok_or_else(|| {
                let message = "This job has no finished video yet.";
                Error::new(ErrorCode::InvalidState, Stage::Request, message)
            })?;
            shipment.receive(self, &dir).await?
        };
        ready.publish(self).await?;
        Ok(paths)
    }
}

fn copy_delivered(store: &Store, record: &JobRecord, dir: &Path) -> Result<Ready> {
    let job = &record.job;
    let moved = || {
        let message = "The delivered video is no longer in its output directory, or it was changed there.";
        Error::new(ErrorCode::NotFound, Stage::Return, message)
    };
    let delivery = store.db.delivery(&job.id, job.attempt)?.ok_or_else(moved)?.delivery;
    let names = Names::of(&record.manifest);
    let report = store.db.value::<String>(&report_key(&job.id, job.attempt))?.ok_or_else(moved)?;
    let log = stored_log(store, &job.id, job.attempt)?;
    std::fs::create_dir_all(dir).map_err(|e| failed(&e))?;
    let target = dir.join(&names.video);
    let mut temp = None;
    if publish::is_taken(&target) {
        if !is_video(&target, &delivery) {
            return Err(occupied(&names.video));
        }
    } else {
        ensure_space(dir, delivery.bytes).map_err(|e| e.at(Stage::Return))?;
        let copy = dir.join(format!(".frameport-{}.part", JobId::generate()));
        let source = Path::new(&delivery.directory).join(&delivery.video);
        let copied = std::fs::copy(source, &copy).map_err(|e| match e.kind() {
            ErrorKind::NotFound => moved(),
            _ => failed(&e),
        });
        let copied = copied.and_then(|_| if is_video(&copy, &delivery) { Ok(()) } else { Err(moved()) });
        copied.inspect_err(|_| drop(std::fs::remove_file(&copy)))?;
        temp = Some(copy);
    }
    Ok(Ready { dir: dir.to_owned(), names, temp, log, report, delivery })
}

/// The delivery whose files are in the output directory already, and the
/// attempt that its report names.
fn published(store: &Store, record: &JobRecord) -> Result<Option<(u32, Delivery)>> {
    let (dir, names) = (Path::new(&record.output_dir), Names::of(&record.manifest));
    for attempt in (1..=record.job.attempt).rev() {
        let Some(text) = store.db.value::<String>(&report_key(&record.job.id, attempt))? else { continue };
        if !publish::holds(&dir.join(&names.report), text.as_bytes()) {
            continue;
        }
        // The report names this job, so the video next to it is not a foreign one.
        let Ok(report) = serde_json::from_str::<RenderReport>(&text) else { continue };
        let delivery = delivery_to(dir, &names, &report.media.info);
        if is_video(&dir.join(&names.video), &delivery) {
            return Ok(Some((attempt, delivery)));
        }
    }
    Ok(None)
}

/// Completes a job whose files were published without a record of it, by this
/// attempt or an earlier one. This needs no worker. Returns whether it did.
pub(crate) fn finish_published(store: &Store, id: &JobId, attempt: u32) -> Result<bool> {
    let record = store.db.job_record(id)?;
    let job = &record.job;
    if job.attempt != attempt || job.state.is_terminal() {
        return Ok(false);
    }
    let Some((source, delivery)) = published(store, &record)? else { return Ok(false) };
    if source != attempt {
        let report = store.db.value::<String>(&report_key(id, source))?;
        store.db.set_value(&report_key(id, attempt), &report)?;
        store.db.replace_log(LogRole::Controller, id, attempt, &stored_log(store, id, source)?)?;
    }
    if job.state != JobState::Cancelling {
        store.db.change_job(id, attempt, Change::State(JobState::Returning))?;
    }
    let change = Change::Completed { artifacts: job_artifacts(&record), delivery };
    store.db.change_job(id, attempt, change).map_err(unrecorded(Stage::Publish))?;
    tracing::info!(job = %id, attempt, "completed a delivery that was not recorded before");
    Ok(true)
}

/// Completes jobs whose video was published right before the last stop.
pub(crate) async fn recover(inner: &Inner) -> Result<()> {
    inner
        .with_store(|store| {
            let active = JobState::ALL.into_iter().filter(|s| s.is_active()).collect();
            for job in store.db.jobs(&JobFilter { states: active, ..Default::default() })? {
                finish_published(store, &job.id, job.attempt)?;
            }
            Ok(())
        })
        .await
}

fn disturbed() -> Error {
    let message = "The returned video was changed or removed while it was checked. Close other programs that \
                   use the output directory, then retry the shot.";
    Error::new(ErrorCode::DeliveryFailed, Stage::Return, message)
}

/// Whether this device checked the export itself and found it unusable. After
/// any other failure the worker has to keep it, because it may be the only
/// good copy.
pub(crate) fn condemns_export(error: &Error) -> bool {
    error.code == ErrorCode::OutputInvalid
}
