//! HTTPS access for metadata and payloads.

use async_trait::async_trait;
use frameport_core::{Error, ErrorCode, Result, Stage};
use futures::{TryStreamExt, stream};
use reqwest::{Client, Response, StatusCode, header};
use std::time::Duration;
use tough::{Transport, TransportError, TransportErrorKind, TransportStream};
use url::Url;

/// Marks failures that say nothing about the metadata itself.
#[derive(Debug)]
pub(crate) struct Unreachable(String);

impl std::fmt::Display for Unreachable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "update server unreachable: {}", self.0)
    }
}
impl std::error::Error for Unreachable {}

#[derive(Clone, Debug)]
pub(crate) struct Http(Client);

impl Http {
    pub(crate) fn new(https_only: bool) -> Result<Self> {
        Client::builder()
            // No version or platform: a check should not identify the installation.
            .user_agent("Frameport")
            .https_only(https_only)
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(Duration::from_secs(30))
            .build()
            .map(Self)
            .map_err(|_| Error::internal("The update client could not start."))
    }

    /// Requests `url` from `offset`. The server may ignore the offset, so the
    /// caller has to look at the status.
    pub(crate) async fn get(&self, url: Url, offset: u64) -> Result<Response> {
        let mut request = self.0.get(url);
        if offset > 0 {
            request = request.header(header::RANGE, format!("bytes={offset}-"));
        }
        request.send().await.map_err(|e| interrupted(&e))
    }
}

pub(crate) fn interrupted(e: &reqwest::Error) -> Error {
    tracing::debug!(error = %e, "update download interrupted");
    Error::new(
        ErrorCode::TransferInterrupted,
        Stage::Transfer,
        "The update download was interrupted. It continues from the same place on the next attempt.",
    )
}

async fn fetch(client: Client, url: Url) -> Result<TransportStream, TransportError> {
    let unreachable = {
        let url = url.clone();
        move |why: String| {
            TransportError::new_with_cause(TransportErrorKind::Other, url.clone(), Unreachable(why))
        }
    };
    let response = client.get(url.clone()).send().await.map_err(|e| unreachable(e.to_string()))?;
    match response.status() {
        StatusCode::OK => {}
        // Static hosts answer 403 for objects that do not exist.
        StatusCode::NOT_FOUND | StatusCode::FORBIDDEN | StatusCode::GONE => {
            return Err(TransportError::new(TransportErrorKind::FileNotFound, url));
        }
        status => return Err(unreachable(status.to_string())),
    }
    Ok(Box::pin(response.bytes_stream().map_err(move |e| unreachable(e.to_string()))))
}

#[async_trait]
impl Transport for Http {
    /// Reports every failure inside the stream. `tough` reads an error from
    /// this call while it looks for a newer root as "there is none", which
    /// would hide a network failure.
    async fn fetch(&self, url: Url) -> Result<TransportStream, TransportError> {
        Ok(Box::pin(stream::once(fetch(self.0.clone(), url)).try_flatten()))
    }
}
