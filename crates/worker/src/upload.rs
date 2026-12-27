//! Receives objects without telling one peer what another one has.

use crate::{blocking, lock, offer::check_space, runtime::Inner};
use frameport_core::{
    Digest, Error, ErrorCode, Result, Stage,
    peer::{BlobNeed, Caller},
    traits::ByteStream,
};
use std::{collections::HashMap, sync::Arc};
use tokio::{io::AsyncReadExt, sync::mpsc, time::timeout};

const CHUNK: usize = 256 * 1024;
/// Sending less than this again costs nothing, so it is never resumed.
const RESUMABLE: u64 = 1 << 20;

fn transfer(code: ErrorCode, message: impl Into<String>) -> Error {
    Error::new(code, Stage::Transfer, message)
}

/// Uploads in progress.
#[derive(Default)]
pub struct Uploads {
    writers: HashMap<Digest, Upload>,
    /// Bytes that admitted uploads may still write.
    pub reserved: u64,
}

#[derive(Default)]
struct Upload {
    writers: usize,
    /// A second upload of the same object ran at some point.
    shared: bool,
}

/// An upload's part of `Uploads::reserved`. Dropping it returns the rest.
struct Reservation {
    inner: Arc<Inner>,
    left: u64,
}

impl Reservation {
    /// `bytes` are on the disk now, where the free space shows them.
    fn written(&mut self, bytes: u64) {
        let bytes = bytes.min(self.left);
        self.left -= bytes;
        lock(&self.inner.uploads).reserved -= bytes;
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        self.written(self.left);
    }
}

fn owner_key(digest: &Digest) -> String {
    format!("worker.partial.{}", digest.hex())
}

impl Inner {
    /// Objects the caller has to send, as far as it may know. An object only
    /// others have sent counts as missing.
    pub fn missing(&self, caller: &Caller, wanted: &[(Digest, u64)]) -> Result<Vec<BlobNeed>> {
        self.access.permissions(caller)?;
        if *caller == Caller::Local {
            return self.store.objects.missing(wanted);
        }
        let mut out = Vec::new();
        for item in wanted {
            let absent = self.store.objects.missing(std::slice::from_ref(item))?.pop();
            let have = match absent {
                None if self.access.may_use(caller, &item.0)? => continue,
                None => 0,
                Some(need) if need.have > 0 && self.owns_partial(caller, &item.0)? => need.have,
                Some(_) => 0,
            };
            out.push(BlobNeed { digest: item.0.clone(), have });
        }
        Ok(out)
    }

    /// Whoever completes a partial object may use it, so only the device that
    /// sent the first part may continue it.
    fn owns_partial(&self, caller: &Caller, digest: &Digest) -> Result<bool> {
        let Caller::Peer(id) = caller else { return Ok(true) };
        let owner: Option<Option<String>> = self.store.db.value(&owner_key(digest))?;
        Ok(owner.flatten().as_deref() == Some(id.as_str()))
    }

    fn set_partial_owner(&self, digest: &Digest, caller: Option<&Caller>) -> Result<()> {
        let owner = caller.map(|c| match c {
            Caller::Local => "",
            Caller::Peer(id) => id.as_str(),
        });
        self.store.db.set_value(&owner_key(digest), &owner)
    }

    pub async fn receive(
        self: &Arc<Self>,
        caller: &Caller,
        digest: &Digest,
        size: u64,
        offset: u64,
        mut data: ByteStream,
    ) -> Result<()> {
        let plan = {
            let (inner, caller, digest) = (self.clone(), caller.clone(), digest.clone());
            blocking(move || inner.plan_upload(&caller, &digest, size, offset)).await?
        };
        if matches!(plan, Plan::Nothing) {
            return Ok(());
        }
        let (tx, rx) = mpsc::channel::<Vec<u8>>(4);
        // The writer owns the partial file. If this future is dropped, the
        // channel closes and the writer keeps the prefix for a resume.
        let writer = {
            let (inner, caller, digest) = (self.clone(), caller.clone(), digest.clone());
            tokio::task::spawn_blocking(move || match plan {
                Plan::Prove => inner.prove(&caller, &digest, size, rx),
                Plan::Store(space) => inner.write_upload(&caller, &digest, size, offset, space, rx),
                Plan::Nothing => Ok(()),
            })
        };
        loop {
            let mut chunk = Vec::with_capacity(CHUNK);
            let read = timeout(self.config.transfer_timeout, data.read_buf(&mut chunk));
            match read.await {
                Ok(Ok(n)) if n > 0 => {
                    // A closed channel means the writer failed and says why.
                    if tx.send(chunk).await.is_err() {
                        break;
                    }
                }
                // The end, an error and a stall look alike to the writer: what
                // arrived is either complete or can be resumed.
                _ => break,
            }
        }
        drop(tx);
        writer
            .await
            .unwrap_or_else(|_| Err(transfer(ErrorCode::Internal, "The transfer stopped unexpectedly.")))
    }

    fn plan_upload(
        self: &Arc<Self>,
        caller: &Caller,
        digest: &Digest,
        size: u64,
        offset: u64,
    ) -> Result<Plan> {
        self.access.check_upload(caller)?;
        if offset > size {
            return Err(Error::invalid("The resume offset is past the end of the object."));
        }
        let limit = self.config.quotas.max_input_bytes.max(self.config.limits.max_file_bytes);
        if *caller != Caller::Local && size > limit {
            return Err(transfer(ErrorCode::LimitExceeded, "The file is larger than the worker accepts.")
                .versions(limit.to_string(), size.to_string()));
        }
        if self.store.objects.contains(digest, size)? {
            return Ok(if self.access.may_use(caller, digest)? {
                Plan::Nothing
            } else if offset > 0 {
                return Err(restart());
            } else {
                Plan::Prove
            });
        }
        if offset > 0 && !self.owns_partial(caller, digest)? {
            return Err(restart());
        }
        let mut uploads = lock(&self.uploads);
        let left = size - offset;
        check_space(self.space_beside(&uploads)?, left, Stage::Transfer)?;
        uploads.reserved += left;
        Ok(Plan::Store(Reservation { inner: self.clone(), left }))
    }

    /// Checks that the caller really has an object that is already stored.
    fn prove(
        &self,
        caller: &Caller,
        digest: &Digest,
        size: u64,
        mut rx: mpsc::Receiver<Vec<u8>>,
    ) -> Result<()> {
        let mut hasher = blake3::Hasher::new();
        while let Some(chunk) = rx.blocking_recv() {
            hasher.update(&chunk);
            if hasher.count() > size {
                return Err(transfer(
                    ErrorCode::LimitExceeded,
                    "The sender sent more bytes than it announced.",
                ));
            }
        }
        if hasher.count() < size {
            return Err(restart());
        }
        if Digest::from_hash(hasher.finalize()) != *digest {
            return Err(transfer(
                ErrorCode::DigestMismatch,
                "The received data does not match its digest. Transfer it again.",
            ));
        }
        self.access.grant_object(caller, digest)
    }

    fn write_upload(
        &self,
        caller: &Caller,
        digest: &Digest,
        size: u64,
        offset: u64,
        mut space: Reservation,
        mut rx: mpsc::Receiver<Vec<u8>>,
    ) -> Result<()> {
        let first = {
            let mut uploads = lock(&self.uploads);
            let upload = uploads.writers.entry(digest.clone()).or_default();
            upload.writers += 1;
            upload.shared |= upload.writers > 1;
            upload.writers == 1
        };
        let result = (|| {
            if first && offset == 0 && size >= RESUMABLE {
                self.set_partial_owner(digest, Some(caller))?;
            }
            let mut staged = self.store.objects.stage(digest, size, offset)?;
            while let Some(chunk) = rx.blocking_recv() {
                staged.write(&chunk)?;
                space.written(chunk.len() as u64);
            }
            staged.commit()
        })();
        let shared = {
            let mut uploads = lock(&self.uploads);
            let upload = uploads.writers.get_mut(digest).expect("this writer is registered");
            upload.writers -= 1;
            let shared = upload.shared;
            if upload.writers == 0 {
                uploads.writers.remove(digest);
            }
            shared
        };
        match result {
            Ok(()) => self.access.grant_object(caller, digest),
            Err(e) => {
                // With two writers it is unclear whose bytes were kept.
                if shared {
                    self.set_partial_owner(digest, None)?;
                }
                Err(e)
            }
        }
    }
}

enum Plan {
    /// Stored already, and the caller may use it.
    Nothing,
    /// Stored by someone else. The caller has to show that it has the data.
    Prove,
    Store(Reservation),
}

fn restart() -> Error {
    transfer(ErrorCode::TransferInterrupted, "The transfer cannot continue. Start again from offset 0.")
}
