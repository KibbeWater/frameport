//! Newline-delimited JSON with a size limit.

use frameport_core::{Error, ErrorCode, Result, Stage};
use serde::Serialize;
use std::{io, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader},
    sync::mpsc,
};

/// Longest line either side accepts, without its newline.
pub const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;

/// A peer that accepts no bytes for this long is dropped.
pub(crate) const WRITE_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug)]
pub(crate) enum ReadError {
    TooLong,
    Io(io::Error),
}

pub(crate) struct FrameReader<R> {
    inner: BufReader<R>,
    line: Vec<u8>,
}

impl<R: AsyncRead + Unpin> FrameReader<R> {
    pub fn new(inner: R) -> Self {
        Self { inner: BufReader::new(inner), line: Vec::new() }
    }

    /// Cancel safe. `None` at the end of the stream, where a partial line is
    /// discarded because its writer died.
    pub async fn next(&mut self) -> Result<Option<Vec<u8>>, ReadError> {
        loop {
            let chunk = self.inner.fill_buf().await.map_err(ReadError::Io)?;
            if chunk.is_empty() {
                return Ok(None);
            }
            let newline = chunk.iter().position(|b| *b == b'\n');
            let take = newline.unwrap_or(chunk.len());
            if self.line.len() + take > MAX_FRAME_BYTES {
                return Err(ReadError::TooLong);
            }
            self.line.extend_from_slice(&chunk[..take]);
            self.inner.consume(take + usize::from(newline.is_some()));
            if newline.is_some() {
                let line = std::mem::take(&mut self.line);
                if !line.trim_ascii().is_empty() {
                    return Ok(Some(line));
                }
            }
        }
    }
}

pub(crate) fn encode(frame: &impl Serialize) -> Result<Vec<u8>> {
    let mut line =
        serde_json::to_vec(frame).map_err(|_| Error::internal("A message could not be encoded."))?;
    if line.len() > MAX_FRAME_BYTES {
        return Err(too_long());
    }
    line.push(b'\n');
    Ok(line)
}

pub(crate) fn too_long() -> Error {
    Error::new(
        ErrorCode::LimitExceeded,
        Stage::Request,
        format!("A message is larger than {} MiB. Ask for less at once.", MAX_FRAME_BYTES >> 20),
    )
}

/// Runs until every sender is gone, a write fails or the peer stops reading.
pub(crate) async fn write_frames(mut writer: impl AsyncWrite + Unpin, mut frames: mpsc::Receiver<Vec<u8>>) {
    while let Some(frame) = frames.recv().await {
        let write = async {
            writer.write_all(&frame).await?;
            writer.flush().await
        };
        match tokio::time::timeout(WRITE_TIMEOUT, write).await {
            Ok(Ok(())) => {}
            Ok(Err(_)) => return,
            Err(_) => {
                tracing::warn!("local API peer stopped reading");
                return;
            }
        }
    }
    let _ = writer.shutdown().await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn splits_lines_and_drops_a_partial_one() {
        let mut r = FrameReader::new(&b"{\"a\":1}\n\n  \n{\"b\":2}\npartial"[..]);
        assert_eq!(r.next().await.unwrap().unwrap(), b"{\"a\":1}");
        assert_eq!(r.next().await.unwrap().unwrap(), b"{\"b\":2}");
        assert!(r.next().await.unwrap().is_none());
    }

    #[tokio::test]
    async fn survives_cancellation_in_the_middle_of_a_line() {
        let (mut tx, rx) = tokio::io::duplex(64);
        let mut r = FrameReader::new(rx);
        tx.write_all(b"hel").await.unwrap();
        assert!(tokio::time::timeout(Duration::from_millis(5), r.next()).await.is_err());
        tx.write_all(b"lo\n").await.unwrap();
        assert_eq!(r.next().await.unwrap().unwrap(), b"hello");
    }

    #[tokio::test]
    async fn enforces_the_limit_both_ways() {
        let long = vec![b'x'; MAX_FRAME_BYTES + 1];
        assert!(matches!(FrameReader::new(&long[..]).next().await, Err(ReadError::TooLong)));
        let text = String::from_utf8(long).unwrap();
        assert_eq!(encode(&text).unwrap_err().code, ErrorCode::LimitExceeded);
    }
}
