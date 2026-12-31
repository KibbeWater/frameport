//! Frames, messages and close codes shared by both ends.
//!
//! Each call uses one bidirectional stream. A frame is a big-endian `u32`
//! length and that many bytes of JSON. Blob and artifact bytes follow the
//! frame unframed, so QUIC flow control applies back pressure.

use frameport_core::{
    Digest, Error, ErrorCode, JobId, Result, Stage,
    job::JobOffer,
    peer::{ArtifactKind, Member},
    profile::ProfileRevision,
    traits::{ByteStream, unavailable},
};
use futures::StreamExt;
use quinn::{ConnectionError, ReadError, ReadExactError, RecvStream, SendStream, VarInt, WriteError};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::ops::RangeInclusive;
use tokio_util::io::ReaderStream;

pub const CLOSE_DONE: VarInt = VarInt::from_u32(0);
pub const CLOSE_NOT_PAIRED: VarInt = VarInt::from_u32(1);
pub const CLOSE_REVOKED: VarInt = VarInt::from_u32(2);
pub const CLOSE_PROTOCOL: VarInt = VarInt::from_u32(3);
pub const CLOSE_REPLACED: VarInt = VarInt::from_u32(4);
/// Stream reset: the sender stopped before the end.
const RESET_INTERRUPTED: VarInt = VarInt::from_u32(1);

/// First message in both directions on every connection. Its shape never
/// changes, so any two versions can tell that they do not match.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Hello {
    pub protocol_min: u32,
    pub protocol_max: u32,
}

impl Hello {
    pub fn new(range: &RangeInclusive<u32>) -> Self {
        Self { protocol_min: *range.start(), protocol_max: *range.end() }
    }
}

/// Picks the newest version both sides speak. Both sides reach the same answer.
pub fn negotiate(ours: &RangeInclusive<u32>, theirs: &Hello) -> Result<u32> {
    let version = theirs.protocol_max.min(*ours.end());
    if version >= theirs.protocol_min && version >= *ours.start() {
        return Ok(version);
    }
    let who = if theirs.protocol_max < *ours.start() { "the other device" } else { "this device" };
    Err(Error::new(
        ErrorCode::ProtocolMismatch,
        Stage::Preflight,
        format!("The two devices run incompatible versions. Update Frameport on {who}."),
    )
    .versions(show_range(ours), show_range(&(theirs.protocol_min..=theirs.protocol_max))))
}

fn show_range(r: &RangeInclusive<u32>) -> String {
    if r.start() == r.end() { r.start().to_string() } else { format!("{}-{}", r.start(), r.end()) }
}

/// One worker call. The caller's identity is absent because the server takes
/// it from the certificate.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "method", content = "params", rename_all = "snake_case")]
pub enum Request {
    Info,
    Diff {
        revision: Box<ProfileRevision>,
    },
    Missing {
        wanted: Vec<(Digest, u64)>,
    },
    /// Followed by `size - offset` raw bytes.
    PutBlob {
        digest: Digest,
        size: u64,
        offset: u64,
    },
    Activate {
        revision: Box<ProfileRevision>,
    },
    Offer {
        offer: Box<JobOffer>,
    },
    JobStatus {
        job: JobId,
        attempt: u32,
    },
    Cancel {
        job: JobId,
        attempt: u32,
    },
    /// The reply is followed by one frame per status.
    Updates {
        after: u64,
    },
    /// The reply is followed by raw bytes.
    OpenArtifact {
        job: JobId,
        attempt: u32,
        kind: ArtifactKind,
        offset: u64,
    },
    Acknowledge {
        job: JobId,
        attempt: u32,
    },
    /// The devices the caller knows. The reply has the devices the callee
    /// knows. Not a worker call: any member of the network answers it.
    Members {
        members: Vec<Member>,
    },
}

pub type Reply<T> = std::result::Result<T, Error>;

/// Resets the stream when dropped before `finish`. Quinn's own stream would
/// end cleanly instead, and the peer would mistake a cut for the end.
pub struct Sender {
    stream: SendStream,
    finished: bool,
}

impl Sender {
    pub fn new(stream: SendStream) -> Self {
        Self { stream, finished: false }
    }

    pub fn finish(&mut self) {
        self.finished = true;
        // Fails only when the peer already stopped the stream.
        let _ = self.stream.finish();
    }

    pub async fn write(&mut self, bytes: bytes::Bytes) -> Result<()> {
        self.stream.write_chunk(bytes).await.map_err(write_error)
    }

    pub async fn send<T: Serialize>(&mut self, value: &T, max: u32) -> Result<()> {
        self.write(encode(value, max)?).await
    }

    /// Sends all of `data`. The outer error is a local read failure. The inner
    /// one is a lost connection. Ends early, without an error, when the peer
    /// wants no more, even while `data` stalls.
    pub async fn copy(&mut self, data: ByteStream) -> std::io::Result<Result<()>> {
        let mut chunks = ReaderStream::with_capacity(data, 64 * 1024);
        let stopped = self.stopped();
        tokio::pin!(stopped);
        loop {
            let chunk = tokio::select! {
                () = &mut stopped => return Ok(Ok(())),
                chunk = chunks.next() => chunk,
            };
            let Some(chunk) = chunk else { return Ok(Ok(())) };
            if let Err(e) = self.write(chunk?).await {
                return Ok(Err(e));
            }
        }
    }

    /// Resolves when the peer has everything, no longer wants it, or is gone.
    pub fn stopped(&self) -> impl Future<Output = ()> + Send + 'static {
        let stopped = self.stream.stopped();
        async move {
            let _ = stopped.await;
        }
    }
}

impl Drop for Sender {
    fn drop(&mut self) {
        if !self.finished {
            let _ = self.stream.reset(RESET_INTERRUPTED);
        }
    }
}

pub fn encode<T: Serialize>(value: &T, max: u32) -> Result<bytes::Bytes> {
    let mut frame = vec![0; 4];
    serde_json::to_writer(&mut frame, value)
        .map_err(|_| Error::internal("A message could not be encoded."))?;
    let len = u32::try_from(frame.len() - 4).ok().filter(|len| *len <= max).ok_or_else(|| too_large(max))?;
    frame[..4].copy_from_slice(&len.to_be_bytes());
    Ok(frame.into())
}

fn too_large(max: u32) -> Error {
    Error::new(
        ErrorCode::LimitExceeded,
        Stage::Transfer,
        format!("A message between devices is larger than the limit of {max} bytes."),
    )
}

/// Reads one frame. `None` means the stream ended cleanly before a frame.
pub async fn read_optional<T: DeserializeOwned>(recv: &mut RecvStream, max: u32) -> Result<Option<T>> {
    let mut len = [0; 4];
    match recv.read_exact(&mut len).await {
        Ok(()) => {}
        Err(ReadExactError::FinishedEarly(0)) => return Ok(None),
        Err(ReadExactError::FinishedEarly(_)) => return Err(cut_short()),
        Err(ReadExactError::ReadError(e)) => return Err(read_error(e)),
    }
    let len = u32::from_be_bytes(len);
    if len > max {
        return Err(too_large(max));
    }
    // Grows with the data that arrives, not with the length that was claimed.
    let mut body = Vec::new();
    while body.len() < len as usize {
        match recv.read_chunk(len as usize - body.len(), true).await.map_err(read_error)? {
            Some(chunk) => body.extend_from_slice(&chunk.bytes),
            None => return Err(cut_short()),
        }
    }
    serde_json::from_slice(&body)
        .map(Some)
        .map_err(|_| Error::invalid("The other device sent a message this version does not understand."))
}

pub async fn read<T: DeserializeOwned>(recv: &mut RecvStream, max: u32) -> Result<T> {
    read_optional(recv, max).await?.ok_or_else(cut_short)
}

fn cut_short() -> Error {
    unavailable("The other device ended the call early.")
}

pub fn read_error(e: ReadError) -> Error {
    match e {
        ReadError::ConnectionLost(e) => connection_error(&e),
        _ => unavailable("The other device stopped the transfer."),
    }
}

fn write_error(e: WriteError) -> Error {
    match e {
        WriteError::ConnectionLost(e) => connection_error(&e),
        _ => unavailable("The other device stopped the transfer."),
    }
}

pub fn revoked() -> Error {
    Error::new(
        ErrorCode::PeerRevoked,
        Stage::Preflight,
        "Access between these devices was revoked. Pair them again to continue.",
    )
}

pub fn not_paired() -> Error {
    Error::new(
        ErrorCode::PermissionDenied,
        Stage::Preflight,
        "The devices are not paired. Pair them and try again.",
    )
}

pub fn no_code_shown() -> Error {
    Error::new(
        ErrorCode::PairingFailed,
        Stage::Preflight,
        "The other device is not showing a pairing code. Start pairing there first.",
    )
}

pub fn connection_error(e: &ConnectionError) -> Error {
    let alert = quinn::TransportErrorCode::crypto;
    match e {
        ConnectionError::ApplicationClosed(c) if c.error_code == CLOSE_REVOKED => revoked(),
        ConnectionError::ApplicationClosed(c) if c.error_code == CLOSE_NOT_PAIRED => not_paired(),
        ConnectionError::ApplicationClosed(c) if c.error_code == CLOSE_PROTOCOL => Error::new(
            ErrorCode::ProtocolMismatch,
            Stage::Preflight,
            "The two devices run incompatible versions. Update Frameport on both.",
        ),
        ConnectionError::ApplicationClosed(_) => unavailable("The other device closed the connection."),
        // TLS alerts from the other side: certificate_revoked, access_denied, no_application_protocol.
        ConnectionError::ConnectionClosed(c) if c.error_code == alert(44) => revoked(),
        ConnectionError::ConnectionClosed(c) if c.error_code == alert(49) => not_paired(),
        ConnectionError::ConnectionClosed(c) if c.error_code == alert(120) => no_code_shown(),
        // Raised here when the certificate is not the expected one.
        ConnectionError::TransportError(t) if t.code == alert(49) => {
            unavailable("A different device answers at this address.")
        }
        ConnectionError::TransportError(t) if t.code == alert(44) => revoked(),
        ConnectionError::TimedOut => unavailable(
            "The other device does not answer. Check that Frameport runs there and that its firewall allows it.",
        ),
        _ => unavailable("The connection to the other device was lost."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn negotiation() {
        let hello = |a, b| Hello { protocol_min: a, protocol_max: b };
        assert_eq!(negotiate(&(1..=3), &hello(2, 5)).unwrap(), 3);
        assert_eq!(negotiate(&(2..=5), &hello(1, 3)).unwrap(), 3);
        let e = negotiate(&(3..=4), &hello(1, 2)).unwrap_err();
        assert_eq!(e.code, ErrorCode::ProtocolMismatch);
        assert_eq!((e.required.as_deref(), e.available.as_deref()), (Some("3-4"), Some("1-2")));
        assert!(e.message.contains("the other device"));
        assert!(negotiate(&(1..=1), &hello(2, 2)).unwrap_err().message.contains("this device"));
        // Nonsense from the peer must not pass.
        assert!(negotiate(&(1..=3), &hello(9, 2)).is_err());
    }
}
