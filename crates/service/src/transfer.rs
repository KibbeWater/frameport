//! Sends content to a worker and reads its logs. Large files resume where
//! they stopped.

use crate::{SELF, lock, progress::Metered, service::Inner};
use frameport_core::{
    Digest, Error, ErrorCode, JobId, Result, Stage,
    peer::{ArtifactKind, BlobNeed},
    profile::{DiffReport, ProfileRevision},
    traits::WorkerEndpoint,
};
use frameport_store::{MAX_LOG_BYTES, Objects};
use serde_json::json;
use std::{
    collections::{HashMap, HashSet},
    io::SeekFrom,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncSeekExt},
    time::{sleep, timeout},
};

/// Repeats after damaged transfers while the connection itself works.
const ROUNDS: usize = 4;
const LOG_TIMEOUT: Duration = Duration::from_secs(60);

const RESUMABLE: u64 = 1 << 20;
/// A worker needs a moment to keep what arrived before an upload was cut off.
const RELEASE: Duration = Duration::from_millis(100);
const RELEASES: usize = 20;

/// Uploads that ended early. Their beginning may be on a worker.
#[derive(Default)]
pub(crate) struct CutUploads(Mutex<HashSet<Digest>>);

impl CutUploads {
    fn contains(&self, digest: &Digest) -> bool {
        lock(&self.0).contains(digest)
    }
    fn remove(&self, digest: &Digest) {
        lock(&self.0).remove(digest);
    }
}

/// Receives sent and expected bytes.
pub(crate) type Report = Arc<dyn Fn(u64, u64) + Send + Sync>;

/// Sends whatever the worker lacks of `wanted`.
pub(crate) async fn upload(
    inner: &Inner,
    worker: &dyn WorkerEndpoint,
    wanted: &[(Digest, u64)],
    report: Report,
) -> Result<()> {
    let objects = &inner.store.objects;
    let sizes: HashMap<_, _> = wanted.iter().cloned().collect();
    let mut last = None;
    for _ in 0..ROUNDS {
        let needs = missing(inner, worker, wanted).await?;
        let needs: Vec<_> = needs
            .into_iter()
            .filter_map(|n| sizes.get(&n.digest).map(|size| (n.digest, *size, n.have.min(*size))))
            .collect();
        let total: u64 = needs.iter().map(|(_, size, have)| size - have).sum();
        if needs.is_empty() {
            return Ok(());
        }
        let sent = Arc::new(AtomicU64::new(0));
        report(0, total);
        last = None;
        for (digest, size, have) in needs {
            let (sent, report) = (sent.clone(), report.clone());
            let count = move |n| report(sent.fetch_add(n, Relaxed) + n, total);
            // Stays if this future is dropped halfway. Small files just start over.
            if size - have >= RESUMABLE {
                lock(&inner.cut_uploads.0).insert(digest.clone());
            }
            match send(worker, objects, &digest, size, have, Arc::new(count)).await {
                Ok(()) => inner.cut_uploads.remove(&digest),
                Err(e) if matches!(e.code, ErrorCode::DigestMismatch | ErrorCode::TransferInterrupted) => {
                    check_local(objects, digest).await?;
                    last = Some(e);
                }
                Err(e) => return Err(e),
            }
        }
    }
    Err(last.unwrap_or_else(|| {
        let message = "The worker keeps reporting files as missing after they were sent. Check its disk.";
        Error::new(ErrorCode::TransferInterrupted, Stage::Transfer, message)
    }))
}

async fn missing(
    inner: &Inner,
    worker: &dyn WorkerEndpoint,
    wanted: &[(Digest, u64)],
) -> Result<Vec<BlobNeed>> {
    let cut = &inner.cut_uploads;
    for _ in 0..RELEASES {
        let needs = worker.missing(SELF, wanted).await?;
        if !needs.iter().any(|n| n.have == 0 && cut.contains(&n.digest)) {
            return Ok(needs);
        }
        sleep(RELEASE).await;
    }
    // Nothing was kept, for example because the worker restarted.
    let needs = worker.missing(SELF, wanted).await?;
    needs.iter().for_each(|n| cut.remove(&n.digest));
    Ok(needs)
}

async fn send(
    worker: &dyn WorkerEndpoint,
    objects: &Objects,
    digest: &Digest,
    size: u64,
    offset: u64,
    count: Arc<dyn Fn(u64) + Send + Sync>,
) -> Result<()> {
    let (store, wanted) = (objects.clone(), digest.clone());
    let file = crate::blocking(move || store.read(&wanted)).await.map_err(|e| match e.code {
        ErrorCode::NotFound => gone(digest),
        _ => e,
    })?;
    let mut file = tokio::fs::File::from_std(file);
    file.seek(SeekFrom::Start(offset)).await.map_err(|e| Error::from(e).at(Stage::Transfer))?;
    let data = Metered::new(file.take(size - offset), count);
    worker.put_blob(SELF, digest, size, offset, Box::pin(data)).await
}

fn gone(digest: &Digest) -> Error {
    let message = "A file this shot needs is no longer stored here. Import it or submit the shot again.";
    Error::new(ErrorCode::InputMissing, Stage::Transfer, message).with_details(json!({ "digest": digest }))
}

/// A mismatch can also mean that the copy on this device is damaged.
async fn check_local(objects: &Objects, digest: Digest) -> Result<()> {
    let objects = objects.clone();
    crate::blocking(move || objects.verify(&digest).map_err(|_| gone(&digest))).await
}

/// Makes a profile revision usable on the worker. Asks for approvals before
/// anything is sent.
pub(crate) async fn sync_profile(
    inner: &Inner,
    worker: &dyn WorkerEndpoint,
    revision: &ProfileRevision,
    report: Report,
) -> Result<DiffReport> {
    let diff = worker.diff(SELF, revision).await?;
    if let Some(problem) = diff.problems.first() {
        return Err(problem.clone());
    }
    if diff.approvals.is_empty() {
        let assets: Vec<_> = frameport_profiles::transferable_assets(&revision.spec).into_iter().collect();
        upload(inner, worker, &assets, report).await?;
    }
    worker.activate(SELF, revision).await?;
    Ok(diff)
}

/// The worker's log of one attempt.
pub(crate) async fn fetch_log(worker: &dyn WorkerEndpoint, job: &JobId, attempt: u32) -> Result<String> {
    let fetched = async {
        let log = worker.open_artifact(SELF, job, attempt, ArtifactKind::Log, 0).await?;
        let mut bytes = Vec::new();
        log.take(MAX_LOG_BYTES as u64).read_to_end(&mut bytes).await.map_err(interrupted)?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    };
    timeout(LOG_TIMEOUT, fetched).await.unwrap_or_else(|_| {
        Err(Error::new(ErrorCode::Timeout, Stage::Return, "The worker did not send its log in time."))
    })
}

/// Artifact streams report a lost connection as an I/O error.
pub(crate) fn interrupted(_: std::io::Error) -> Error {
    let message =
        "The connection was lost while a file was transferred. It continues once the worker is back.";
    Error::new(ErrorCode::TransferInterrupted, Stage::Return, message)
}
