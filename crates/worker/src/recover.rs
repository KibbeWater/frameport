//! Reconciles the journal with what is on disk after a restart.

use crate::{
    blocking,
    execute::{check, log_bytes, worker_result},
    jobdir::JobDir,
    lock,
    log::JobLog,
    runtime::Inner,
};
use frameport_core::{
    Error, ErrorCode, Result, Stage, Timestamp, job::JobState, peer::WorkerResult, traits::MediaExpectation,
};
use frameport_store::{WorkerJob, WorkerUpdate};
use std::sync::Arc;

/// Acknowledged attempts and their logs are kept this long for debugging.
const KEEP_FINISHED_MS: i64 = 7 * 24 * 60 * 60 * 1000;

pub async fn reconcile(inner: &Arc<Inner>) -> Result<()> {
    let db = inner.store.db.clone();
    let jobs = blocking(move || db.unacknowledged_worker_jobs()).await?;
    let mut dirs = Vec::new();
    for job in jobs {
        let dir = JobDir::of(&inner.config.jobs_dir, &job.offer);
        dirs.push(dir.clone());
        let outcome = decide(inner, &job, &dir).await?;
        let inner = inner.clone();
        blocking(move || record(&inner, job, &dir, outcome)).await?;
    }
    let inner = inner.clone();
    blocking(move || {
        JobDir::remove_others(&inner.config.jobs_dir, &dirs)?;
        let in_use = lock(&inner.instances_in_use);
        frameport_profiles::prune(&inner.config.instances_dir, &[])?;
        frameport_profiles::prune(&inner.config.spare_instances_dir, &[])?;
        drop(in_use);
        let before = Timestamp::now().unix_millis().unwrap_or(0) - KEEP_FINISHED_MS;
        inner.store.db.prune_worker_jobs(&Timestamp::from_unix_millis(before)).map(drop)
    })
    .await
}

/// The new outcome of an attempt, or `None` if its journaled one stands.
async fn decide(inner: &Arc<Inner>, job: &WorkerJob, dir: &JobDir) -> Result<Option<Result<WorkerResult>>> {
    let status = &job.status;
    if status.state.is_terminal() {
        return Ok(None);
    }
    if let Some(result) = status.result.as_ref().filter(|_| status.state == JobState::Returning) {
        let bytes = tokio::fs::metadata(dir.output()).await.map_or(0, |m| m.len());
        let (dir, files) = (dir.clone(), result.files.clone());
        let whole = bytes == result.media.info.bytes && blocking(move || Ok(dir.has_files(&files))).await?;
        return Ok((!whole).then(|| {
            let message = "The finished files are no longer on the worker. Retry the shot.";
            Err(Error::new(ErrorCode::OutputInvalid, Stage::Return, message).retryable(true))
        }));
    }
    if status.state == JobState::Cancelling {
        return Ok(Some(Err(crate::cancelled_error())));
    }
    let key = (job.offer.job_id.clone(), job.offer.attempt);
    let mut log = JobLog::new(inner.store.db.clone(), key, inner.sanitizer.clone());
    let outcome = match salvage(inner, job, dir).await? {
        Some(outcome) => {
            log.line("The worker restarted after this render had finished.");
            outcome
        }
        None => {
            let message = if dir.path().exists() {
                "The worker or the game stopped during this attempt. Retry the shot."
            } else {
                "The worker stopped before this attempt started. Retry the shot."
            };
            Err(Error::new(ErrorCode::RendererCrashed, Stage::Render, message))
        }
    };
    let outcome = outcome.map_err(|e| inner.sanitizer.clean_error(e));
    log.line(match &outcome {
        Ok(_) => "The video matches the request and was kept.",
        Err(e) => &e.message,
    });
    log.flush().await;
    Ok(Some(outcome))
}

/// Validates a video that was complete when the worker stopped.
async fn salvage(inner: &Arc<Inner>, job: &WorkerJob, dir: &JobDir) -> Result<Option<Result<WorkerResult>>> {
    let (db, digest, files) = (inner.store.db.clone(), job.offer.profile_revision.clone(), dir.clone());
    let found = blocking(move || {
        let rendered = files.rendered().filter(|r| files.has_files(&r.files));
        Ok(rendered.zip(db.worker_revision(&digest)?))
    })
    .await?;
    let Some((rendered, revision)) = found else { return Ok(None) };
    let codec = job.offer.manifest.export(&revision.spec.export)?.codec;
    let settings = job.offer.manifest.settings.clone();
    let expect = MediaExpectation { settings, codec, frames: rendered.frames };
    Ok(Some(check(inner, dir, &expect).await.map(|media| worker_result(rendered, media))))
}

fn record(inner: &Inner, job: WorkerJob, dir: &JobDir, outcome: Option<Result<WorkerResult>>) -> Result<()> {
    let mut status = job.status;
    if let Some(outcome) = outcome {
        let (state, error, result) = match outcome {
            Ok(mut result) => {
                result.log_bytes = log_bytes(inner, &job.offer)?;
                (JobState::Returning, None, Some(result))
            }
            Err(e) => {
                if e.code == ErrorCode::OutputInvalid {
                    dir.quarantine();
                }
                let cancelled = e.code == ErrorCode::Cancelled;
                (if cancelled { JobState::Cancelled } else { JobState::Failed }, Some(e), None)
            }
        };
        let update = WorkerUpdate { state, progress: status.progress, error, result };
        status = inner.store.db.update_worker_job(&job.offer.job_id, job.offer.attempt, update)?;
    }
    inner.retire(&job.caller, &status)
}
