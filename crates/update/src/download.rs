//! Fetches one payload and proves it is the file the metadata describes.

use crate::{
    feed::{Release, rejected},
    transport::{Http, interrupted},
};
use aws_lc_rs::digest::{Context, SHA256};
use frameport_core::{Error, ErrorCode, Result, Stage};
use futures::StreamExt;
use reqwest::{Response, StatusCode, header};
use std::path::{Path, PathBuf};
use tokio::{
    fs::{self, File, OpenOptions},
    io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt},
};

/// Bytes on disk so far and in total.
pub type Progress<'a> = &'a (dyn Fn(u64, u64) + Send + Sync);

/// Returns the verified file. A failed transfer keeps what arrived, and the
/// next call continues from there.
pub(crate) async fn download(
    http: &Http,
    downloads: &Path,
    release: &Release,
    progress: Progress<'_>,
) -> Result<PathBuf> {
    // Named by digest, so bytes of another release are never continued.
    let folder = downloads.join(&release.sha256);
    remove_others(downloads, &folder).await?;
    fs::create_dir_all(&folder).await?;
    let finished = folder.join(&release.file_name);
    if fs::try_exists(&finished).await? {
        if matches(&finished, release).await? {
            progress(release.size, release.size);
            return Ok(finished);
        }
        fs::remove_file(&finished).await?;
    }

    let partial = folder.join("download.partial");
    let mut file =
        OpenOptions::new().create(true).truncate(false).read(true).write(true).open(&partial).await?;
    let mut hasher = Context::new(&SHA256);
    let mut have = hash_into(&mut file, &mut hasher).await?;
    if have > release.size {
        (have, hasher) = restart(&mut file).await?;
    }

    if have < release.size {
        let response = http.get(release.url.clone(), have).await?;
        if !continues_at(&response, have)? {
            (have, hasher) = restart(&mut file).await?;
        }
        progress(have, release.size);
        let mut body = response.bytes_stream();
        while let Some(chunk) = body.next().await {
            let chunk = match chunk {
                Ok(chunk) => chunk,
                Err(e) => {
                    file.sync_all().await?;
                    return Err(interrupted(&e));
                }
            };
            have += chunk.len() as u64;
            if have > release.size {
                drop(file);
                fs::remove_file(&partial).await?;
                return Err(tampered());
            }
            hasher.update(&chunk);
            file.write_all(&chunk).await?;
            progress(have, release.size);
        }
        file.sync_all().await?;
        if have < release.size {
            return Err(Error::new(
                ErrorCode::TransferInterrupted,
                Stage::Transfer,
                "The update download ended early. It continues from the same place on the next attempt.",
            ));
        }
    }
    drop(file);

    if hex::encode(hasher.finish()) != release.sha256 {
        fs::remove_file(&partial).await?;
        return Err(tampered());
    }
    fs::rename(&partial, &finished).await?;
    Ok(finished)
}

/// True if the body starts at `offset`, false if it starts at zero.
fn continues_at(response: &Response, offset: u64) -> Result<bool> {
    match response.status() {
        StatusCode::OK => Ok(false),
        StatusCode::PARTIAL_CONTENT => {
            let start = response.headers().get(header::CONTENT_RANGE).and_then(|v| {
                v.to_str().ok()?.strip_prefix("bytes ")?.split('-').next()?.parse::<u64>().ok()
            });
            if start == Some(offset) {
                Ok(true)
            } else {
                Err(unavailable("The update server returned the wrong part of the download."))
            }
        }
        status => {
            tracing::debug!(%status, "update payload unavailable");
            Err(unavailable("The update server could not provide the download. Try again later."))
        }
    }
}

fn unavailable(message: &str) -> Error {
    Error::new(ErrorCode::ServiceUnavailable, Stage::Transfer, message)
}

fn tampered() -> Error {
    rejected("The downloaded update does not match its signed description. It was deleted.")
}

async fn restart(file: &mut File) -> Result<(u64, Context)> {
    file.set_len(0).await?;
    file.rewind().await?;
    Ok((0, Context::new(&SHA256)))
}

async fn hash_into(file: &mut File, hasher: &mut Context) -> Result<u64> {
    let mut buffer = vec![0; 256 * 1024];
    let mut total = 0;
    loop {
        let n = file.read(&mut buffer).await?;
        if n == 0 {
            return Ok(total);
        }
        hasher.update(&buffer[..n]);
        total += n as u64;
    }
}

pub(crate) async fn matches(path: &Path, release: &Release) -> Result<bool> {
    let mut hasher = Context::new(&SHA256);
    let size = hash_into(&mut File::open(path).await?, &mut hasher).await?;
    Ok(size == release.size && hex::encode(hasher.finish()) == release.sha256)
}

async fn remove_others(downloads: &Path, keep: &Path) -> Result<()> {
    let mut entries = match fs::read_dir(downloads).await {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    while let Some(entry) = entries.next_entry().await? {
        if entry.path() != keep {
            fs::remove_dir_all(entry.path()).await?;
        }
    }
    Ok(())
}
