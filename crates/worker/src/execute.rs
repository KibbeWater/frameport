//! Runs accepted attempts one after the other.

use crate::{
    blocking, cancelled_error,
    jobdir::{JobDir, Rendered},
    ledger::Accepted,
    lock,
    log::JobLog,
    runtime::{Inner, Phase},
};
use frameport_core::{
    Error, ErrorCode, Result, Stage,
    job::{JobOffer, JobState, MediaCheck},
    peer::{Caller, WorkerResult},
    profile::ProfileRevision,
    scene::SceneReport,
    traits::{MediaExpectation, RenderEvent, RenderRequest, Renderer},
};
use frameport_profiles::objects::is_worker_provided;
use frameport_store::LogRole;
use futures::FutureExt;
use serde_json::json;
use std::{
    panic::AssertUnwindSafe,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{
    sync::{mpsc, watch},
    time::{MissedTickBehavior, interval, sleep},
};

const LOG_INTERVAL: Duration = Duration::from_secs(1);

/// A renderer that may still have its client open.
struct Warm {
    renderer: Arc<dyn Renderer>,
    instance: PathBuf,
}

/// Waits until `wanted` holds, or for ever if the value can no longer change.
async fn until<T>(rx: &mut watch::Receiver<T>, wanted: impl FnMut(&T) -> bool) {
    if rx.wait_for(wanted).await.is_err() {
        std::future::pending::<()>().await;
    }
}

pub async fn run(inner: Arc<Inner>) {
    let mut warm: Option<Warm> = None;
    let mut phase = inner.phase.subscribe();
    let mut outstanding = inner.ledger.outstanding();
    loop {
        let is_warm = warm.is_some();
        tokio::select! {
            biased;
            () = until(&mut phase, |p| *p != Phase::Running) => break,
            () = until(&mut outstanding, |n| *n > 0) => {}
            () = sleep(inner.config.idle_timeout), if is_warm => {
                cool(&inner, &mut warm).await;
                release(&inner, None).await;
                continue;
            }
        }
        let next = {
            let inner = inner.clone();
            blocking(move || inner.ledger.begin()).await
        };
        match next {
            Ok(Some((job, cancel))) => attempt(&inner, job, cancel, &mut warm).await,
            Ok(None) => {}
            Err(e) => {
                tracing::warn!(code = ?e.code, "could not read the next job");
                sleep(Duration::from_secs(1)).await;
            }
        }
    }
    let never_started = Error::new(
        ErrorCode::WorkerUnavailable,
        Stage::Queue,
        "The worker stopped before this shot started. Retry it.",
    );
    let queue = inner.clone();
    if let Err(e) = blocking(move || queue.ledger.abandon_queue(&never_started)).await {
        tracing::warn!(code = ?e.code, "waiting jobs are reconciled on the next start");
    }
    cool(&inner, &mut warm).await;
}

/// Closes the client that is still open, if there is one.
async fn cool(inner: &Inner, warm: &mut Option<Warm>) {
    let Some(old) = warm.take() else { return };
    if let Err(e) = old.renderer.shutdown().await {
        let e = inner.sanitizer.clean_error(e);
        tracing::warn!(code = ?e.code, "the renderer did not stop cleanly");
        lock(&inner.health).insert(old.renderer.id().to_owned(), e);
    }
}

/// Lets old instances be deleted, except the current one. Waits for a running
/// activation, so it must not block a runtime thread.
async fn release(inner: &Arc<Inner>, current: Option<PathBuf>) {
    let inner = inner.clone();
    let released = blocking(move || {
        inner.release_instances(current.as_deref());
        Ok(())
    });
    // Failing only keeps a directory for longer.
    let _ = released.await;
}

async fn attempt(inner: &Arc<Inner>, job: Accepted, cancel: watch::Receiver<bool>, warm: &mut Option<Warm>) {
    let started = Instant::now();
    let dir = JobDir::of(&inner.config.jobs_dir, &job.offer);
    let mut log = JobLog::new(inner.store.db.clone(), job.key(), inner.sanitizer.clone());
    let mut phase = inner.phase.subscribe();
    let rendered = {
        let work = execute(inner, &job, &dir, cancel, warm, &mut log);
        tokio::select! {
            biased;
            // Dropping the work also kills a running game.
            () = until(&mut phase, |p| *p == Phase::Stopped) => Err(crashed("The worker stopped during this attempt. Retry it.")),
            done = AssertUnwindSafe(work).catch_unwind() => {
                done.unwrap_or_else(|_| Err(crashed("The renderer failed unexpectedly. Retry the shot.")))
            }
        }
    };
    let outcome = match rendered {
        Ok((rendered, media, validation_ms)) => {
            let mut result = worker_result(rendered, media);
            result.timing.queued_ms = Some((started - job.at).as_millis() as u64);
            result.timing.validation_ms = Some(validation_ms);
            result.timing.total_ms = Some(started.elapsed().as_millis() as u64);
            Ok(result)
        }
        Err(e) => {
            let e = inner.sanitizer.clean_error(e);
            log.line(&format!("Failed: {}", e.message));
            Err(e)
        }
    };
    log.flush().await;
    let finished = {
        let (inner, caller) = (inner.clone(), job.caller.clone());
        blocking(move || {
            let settled = settle(&inner, &caller, &job.offer, &dir, outcome);
            inner.ledger.done();
            settled
        })
        .await
    };
    if let Err(e) = finished {
        tracing::error!(code = ?e.code, "could not record how a job ended; the next start reconciles it");
    }
}

pub fn worker_result(rendered: Rendered, media: MediaCheck) -> WorkerResult {
    let Rendered { renderer_version, encoder, substitutions, frames, applied, scene, files, timing } =
        rendered;
    WorkerResult {
        media,
        renderer_version,
        encoder,
        substitutions,
        frames,
        applied,
        scene,
        files,
        timing,
        log_bytes: 0,
    }
}

/// Journals the outcome, then removes what is no longer needed.
fn settle(
    inner: &Inner,
    caller: &Caller,
    offer: &JobOffer,
    dir: &JobDir,
    outcome: Result<WorkerResult>,
) -> Result<()> {
    let outcome = outcome.map(|result| {
        dir.trim();
        // The size is only informative, so failing to read it must not cost the video.
        WorkerResult { log_bytes: log_bytes(inner, offer).unwrap_or(0), ..result }
    });
    let invalid = matches!(&outcome, Err(e) if e.code == ErrorCode::OutputInvalid);
    let status = inner.ledger.finish(outcome)?;
    if invalid && status.state == JobState::Failed {
        dir.quarantine();
    }
    inner.retire(caller, &status)
}

pub fn log_bytes(inner: &Inner, offer: &JobOffer) -> Result<u64> {
    let logs = inner.store.db.logs(LogRole::Worker, &offer.job_id, Some(offer.attempt))?;
    Ok(logs.iter().map(|l| l.text.len() as u64).sum())
}

fn crashed(message: &str) -> Error {
    Error::new(ErrorCode::RendererCrashed, Stage::Render, message)
}

struct Prepared {
    request: RenderRequest,
    warnings: Vec<String>,
    substitutions: Vec<String>,
}

/// Permissions may have changed while the attempt was waiting, so they are
/// checked again before anything is copied.
fn prepare(inner: &Inner, caller: &Caller, offer: JobOffer, dir: &JobDir) -> Result<Prepared> {
    inner.access.authorize_job(caller, &offer)?;
    let revision = inner.store.db.worker_revision(&offer.profile_revision)?.ok_or_else(|| {
        Error::new(
            ErrorCode::ProfileMismatch,
            Stage::Prepare,
            "The worker no longer has this profile revision.",
        )
    })?;
    let instance = inner.build_instance(caller, &revision, true)?;
    let inputs: u64 = offer.inputs.values().map(|i| i.size).fold(0, u64::saturating_add);
    let needed = inputs.saturating_add(crate::offer::output_estimate(&offer, &revision));
    inner.ensure_space(needed, Stage::Prepare)?;
    let inputs = dir.stage(&offer.inputs, &inner.store.objects)?;
    Ok(Prepared {
        substitutions: replaced_mods(inner, &revision)?,
        warnings: instance.warnings,
        request: RenderRequest {
            inputs,
            instance_dir: instance.dir,
            job_dir: dir.work(),
            output: dir.output(),
            files: dir.files(),
            offer,
            revision,
        },
    })
}

/// Worker-provided mods match by version. Another file is still a difference.
fn replaced_mods(inner: &Inner, revision: &ProfileRevision) -> Result<Vec<String>> {
    let installed = inner.environment.installed()?;
    let provided = revision.spec.mods.iter().filter(|m| m.enabled && is_worker_provided(m));
    Ok(provided
        .filter(|m| {
            let own = installed.iter().find(|i| i.id == m.id && i.version == m.version);
            own.is_some_and(|i| i.digest != m.asset.digest)
        })
        .map(|m| {
            format!(
                "The worker used its own {} {} file, which differs from the one in the profile.",
                m.id, m.version
            )
        })
        .collect())
}

/// Returns the rendered file's facts, its check and how long the check took.
async fn execute(
    inner: &Arc<Inner>,
    job: &Accepted,
    dir: &JobDir,
    mut cancel: watch::Receiver<bool>,
    warm: &mut Option<Warm>,
    log: &mut JobLog,
) -> Result<(Rendered, MediaCheck, u64)> {
    let offer = &job.offer;
    log.line(&format!("Preparing job {} attempt {}.", offer.job_id, offer.attempt));
    let renderer = inner
        .renderers
        .iter()
        .find(|r| r.id() == offer.manifest.renderer)
        .ok_or_else(|| Error::new(ErrorCode::RendererUnavailable, Stage::Prepare, "The renderer is gone."))?
        .clone();
    let Prepared { request, warnings, substitutions } = {
        let (inner, caller, offer, dir) = (inner.clone(), job.caller.clone(), offer.clone(), dir.clone());
        blocking(move || prepare(&inner, &caller, offer, &dir)).await?
    };
    for warning in warnings {
        log.line(&warning);
    }
    if *cancel.borrow() {
        return Err(cancelled_error());
    }

    // Every revision has its own directory, so this also covers a new revision.
    if warm.as_ref().is_some_and(|w| w.instance != request.instance_dir || w.renderer.id() != renderer.id()) {
        log.line("Restarting the renderer, because the environment changed.");
        cool(inner, warm).await;
    }
    let instance = request.instance_dir.clone();
    release(inner, Some(instance.clone())).await;
    *warm = Some(Warm { renderer: renderer.clone(), instance });

    let codec = offer.manifest.export(&request.revision.spec.export)?.codec;
    let outcome = render(inner, &*renderer, request, &cancel, log).await;
    {
        let mut health = lock(&inner.health);
        match &outcome {
            Err(e) if concerns_renderer(e.code) => {
                health.insert(renderer.id().to_owned(), inner.sanitizer.clean_error(e.clone()));
            }
            Ok(_) => drop(health.remove(renderer.id())),
            Err(_) => {}
        }
    }
    let mut rendered = outcome?;
    let settings = offer.manifest.settings.clone();
    let expect = MediaExpectation { settings, codec, frames: rendered.frames };
    rendered.substitutions.splice(0..0, substitutions);
    log.line(&format!("Rendered with {}.", rendered.encoder));
    for note in &rendered.substitutions {
        log.line(note);
    }
    if let Some(scene) = &rendered.scene {
        log.line(&format!(
            "The scene {} was staged by {} {} in {} ms.",
            scene.provider, scene.mod_id, scene.mod_version, scene.setup_ms
        ));
        for warning in &scene.warnings {
            log.line(&format!("Scene: {warning}"));
        }
    }
    let rendered = {
        let dir = dir.clone();
        blocking(move || {
            rendered.files = dir.collect_files()?;
            dir.save_rendered(&rendered).map_err(|e| Error::from(e).at(Stage::Validate))?;
            Ok(rendered)
        })
        .await?
    };
    advance(inner, JobState::Validating).await?;
    let checking = Instant::now();
    let media = tokio::select! {
        biased;
        () = until(&mut cancel, |c| *c) => return Err(cancelled_error()),
        media = check(inner, dir, &expect) => media?,
    };
    log.line("The video matches the request.");
    Ok((rendered, media, checking.elapsed().as_millis() as u64))
}

fn concerns_renderer(code: ErrorCode) -> bool {
    use ErrorCode as C;
    matches!(code, C::RendererCrashed | C::RendererUnavailable | C::DependencyMissing | C::Timeout)
}

/// Journals the next stage. Only a cancellation is an error: a stage that
/// could not be written is no reason to give up a render, and the outcome is
/// written separately.
async fn advance(inner: &Arc<Inner>, next: JobState) -> Result<()> {
    let inner = inner.clone();
    match blocking(move || inner.ledger.advance(next)).await {
        Err(e) if e.code != ErrorCode::Cancelled => {
            tracing::warn!(code = ?e.code, "could not record a stage: {e}");
            Ok(())
        }
        other => other,
    }
}

/// Runs the renderer while journaling its stages and collecting its log.
async fn render(
    inner: &Arc<Inner>,
    renderer: &dyn Renderer,
    request: RenderRequest,
    cancel: &watch::Receiver<bool>,
    log: &mut JobLog,
) -> Result<Rendered> {
    let (tx, mut events) = mpsc::channel(256);
    let mut work = renderer.render(request, tx, cancel.clone());
    let mut stop = cancel.clone();
    let overdue = async {
        until(&mut stop, |c| *c).await;
        sleep(inner.config.cancel_grace).await;
    };
    tokio::pin!(overdue);
    let mut flush = interval(LOG_INTERVAL);
    flush.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut rendering = false;
    let result = loop {
        tokio::select! {
            Some(event) = events.recv() => handle(inner, event, &mut rendering, log).await?,
            result = &mut work => break result,
            _ = flush.tick() => log.flush().await,
            () = &mut overdue => {
                log.line("The renderer did not stop in time and was abandoned.");
                break Err(cancelled_error());
            }
        }
    };
    while let Ok(event) = events.try_recv() {
        handle(inner, event, &mut rendering, log).await?;
    }
    match result {
        Ok(done) => Ok(Rendered {
            renderer_version: done.renderer_version,
            encoder: done.encoder,
            substitutions: done.substitutions.iter().map(|s| inner.sanitizer.clean(s)).collect(),
            frames: done.frames,
            applied: done.applied,
            scene: done.scene.map(|scene| SceneReport {
                warnings: scene.warnings.iter().map(|w| inner.sanitizer.clean(w)).collect(),
                ..scene
            }),
            files: Vec::new(),
            timing: done.timing,
        }),
        // Nobody asked for this. Someone may have closed the game.
        Err(e) if e.code == ErrorCode::Cancelled && !*cancel.borrow() => {
            let message = "The render was stopped on the worker. Retry the shot.";
            Err(Error::new(ErrorCode::RenderFailed, Stage::Render, message).retryable(true))
        }
        Err(e) => Err(e),
    }
}

async fn handle(
    inner: &Arc<Inner>,
    event: RenderEvent,
    rendering: &mut bool,
    log: &mut JobLog,
) -> Result<()> {
    match event {
        RenderEvent::Preparing => {}
        RenderEvent::Rendering if !*rendering => {
            *rendering = true;
            match advance(inner, JobState::Rendering).await {
                // The renderer was told as well and is about to stop.
                Err(e) if e.code == ErrorCode::Cancelled => {}
                other => return other,
            }
        }
        RenderEvent::Rendering => {}
        RenderEvent::Progress(progress) => inner.ledger.report(progress),
        RenderEvent::Log(line) => {
            log.line(&line);
            if log.is_full() {
                log.flush().await;
            }
        }
    }
    Ok(())
}

/// Checks the finished file against the request.
pub async fn check(inner: &Inner, dir: &JobDir, expect: &MediaExpectation) -> Result<MediaCheck> {
    let check = inner.verifier.verify(&dir.output(), expect).await?;
    if check.passed {
        return Ok(check);
    }
    let message = format!("The rendered video does not match the request. {}", check.discrepancies.join(" "));
    Err(Error::new(ErrorCode::OutputInvalid, Stage::Validate, message)
        .with_details(json!({ "discrepancies": check.discrepancies, "media": check.info })))
}
