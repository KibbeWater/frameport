//! Who may do what, and which content belongs to whom.

use crate::preflight;
use frameport_core::{
    Digest, Error, ErrorCode, JobId, Result, Stage,
    job::JobOffer,
    peer::{Approval, Caller, Grant, Permission, Permissions},
    profile::{ApprovalNeed, ContentSource, ProfileSpec},
};
use frameport_profiles::check_authorized;
use frameport_store::{ApprovalRequest, Db, WorkerJob};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use tokio::sync::broadcast;

const ALL: [Permission; 5] = [
    Permission::SubmitRenders,
    Permission::SyncResourcePacks,
    Permission::SyncShaders,
    Permission::ChangeSettings,
    Permission::InstallMods,
];

/// Reads the database on every call, so a change applies at once. Blocking.
pub struct Access {
    db: Db,
    requests: broadcast::Sender<Approval>,
}

impl Access {
    pub fn new(db: Db) -> Self {
        Self { db, requests: broadcast::Sender::new(64) }
    }

    pub fn requests(&self) -> broadcast::Receiver<Approval> {
        self.requests.subscribe()
    }

    /// Fails for devices that are not paired or no longer trusted.
    pub fn permissions(&self, caller: &Caller) -> Result<Permissions> {
        let Caller::Peer(id) = caller else {
            return Ok(Permissions(BTreeMap::from(ALL.map(|p| (p, Grant::Allow)))));
        };
        let peer = self.db.peer(id).map_err(|e| match e.code {
            ErrorCode::NotFound => {
                Error::new(ErrorCode::PermissionDenied, Stage::Request, "This device is not paired.")
            }
            _ => e,
        })?;
        if peer.revoked {
            return Err(Error::new(
                ErrorCode::PeerRevoked,
                Stage::Request,
                "The worker no longer trusts this device. Pair the devices again.",
            ));
        }
        Ok(peer.permissions)
    }

    /// Someone who may do nothing with content may not fill the disk either.
    pub fn check_upload(&self, caller: &Caller) -> Result<()> {
        let granted = self.permissions(caller)?;
        let content = ALL.into_iter().filter(|p| *p != Permission::ChangeSettings);
        if content.into_iter().all(|p| granted.get(p) == Grant::Deny) {
            return Err(Error::new(
                ErrorCode::PermissionDenied,
                Stage::Transfer,
                "The worker does not accept content from this device.",
            ));
        }
        Ok(())
    }

    /// The caller's own attempt. Other callers' attempts look like missing ones.
    pub fn own_job(&self, caller: &Caller, job: &JobId, attempt: u32) -> Result<WorkerJob> {
        self.permissions(caller)?;
        self.db
            .worker_job(job, attempt)?
            .filter(|w| w.caller == *caller)
            .ok_or_else(|| Error::not_found(format!("Attempt {attempt} of job {job}")))
    }

    /// Whether the caller sent this object itself, or got it approved.
    pub fn may_use(&self, caller: &Caller, digest: &Digest) -> Result<bool> {
        let Some(key) = object_key(caller, digest) else { return Ok(true) };
        Ok(self.db.value(&key)?.unwrap_or(false)
            || self.db.unauthorized(caller, std::slice::from_ref(digest))?.is_empty())
    }

    pub fn grant_object(&self, caller: &Caller, digest: &Digest) -> Result<()> {
        object_key(caller, digest).map_or(Ok(()), |key| self.db.set_value(&key, &true))
    }

    /// Whether the caller activated this revision itself.
    pub fn may_use_revision(&self, caller: &Caller, revision: &Digest) -> Result<bool> {
        let Some(key) = revision_key(caller, revision) else { return Ok(true) };
        Ok(self.db.value(&key)?.unwrap_or(false))
    }

    pub fn grant_revision(&self, caller: &Caller, revision: &Digest) -> Result<()> {
        revision_key(caller, revision).map_or(Ok(()), |key| self.db.set_value(&key, &true))
    }

    /// Content of `spec` that needs approval and has it.
    pub fn authorized(&self, caller: &Caller, spec: &ProfileSpec) -> Result<BTreeSet<Digest>> {
        let mut digests: BTreeSet<Digest> = match self.needs(&self.permissions(caller)?, spec) {
            Ok(needs) => needs.into_iter().map(|n| n.digest).collect(),
            // The caller reports denied permissions by itself.
            Err(e) if e.code == ErrorCode::PermissionDenied => BTreeSet::new(),
            Err(e) => return Err(e),
        };
        let all: Vec<Digest> = digests.iter().cloned().collect();
        for open in self.db.unauthorized(caller, &all)? {
            digests.remove(&open);
        }
        Ok(digests)
    }

    /// Checks everything in a profile against the permissions and approvals of
    /// this moment. Asks the local user about content that needs approval.
    pub fn authorize_profile(&self, caller: &Caller, spec: &ProfileSpec) -> Result<()> {
        let needs = self.needs(&self.permissions(caller)?, spec)?;
        self.require(caller, needs)
    }

    pub fn authorize_job(&self, caller: &Caller, offer: &JobOffer) -> Result<()> {
        match self.permissions(caller)?.get(Permission::SubmitRenders) {
            Grant::Allow => Ok(()),
            Grant::Deny => Err(preflight(
                ErrorCode::PermissionDenied,
                "The worker does not allow this device to submit renders.",
            )),
            Grant::Ask => {
                // Without the attempt, so an approved shot can be retried.
                let content = (&offer.manifest, &offer.inputs, &offer.profile_revision);
                let bytes = serde_json::to_vec(&content)
                    .map_err(|_| Error::invalid("The offer cannot be serialized."))?;
                let name = &offer.manifest.external_id;
                let need = ApprovalNeed {
                    digest: Digest::of(&bytes),
                    label: format!("Render '{name}'"),
                    version: String::new(),
                    source: ContentSource::Local { label: name.clone() },
                };
                self.require(caller, vec![need])
            }
        }
    }

    /// Everything that has to be approved at some point, approved or not.
    fn needs(&self, granted: &Permissions, spec: &ProfileSpec) -> Result<Vec<ApprovalNeed>> {
        let Err(e) = check_authorized(spec, granted, &BTreeSet::new()) else { return Ok(Vec::new()) };
        if e.code != ErrorCode::AuthorizationRequired {
            return Err(e);
        }
        e.details
            .and_then(|mut d| serde_json::from_value(d.get_mut("approvals")?.take()).ok())
            .ok_or_else(|| Error::internal("The list of required approvals could not be read."))
    }

    fn require(&self, caller: &Caller, needs: Vec<ApprovalNeed>) -> Result<()> {
        let digests: Vec<Digest> = needs.iter().map(|n| n.digest.clone()).collect();
        let open = self.db.unauthorized(caller, &digests)?;
        let mut approvals = Vec::new();
        for need in needs.into_iter().filter(|n| open.contains(&n.digest)) {
            let ApprovalNeed { digest, label, version, source } = need;
            let request = ApprovalRequest { digest, label, version, source };
            let (approval, event) = self.db.request_approval(caller, &request)?;
            if event.is_some() {
                // Nobody has to listen. The request is in the journal.
                let _ = self.requests.send(approval.clone());
            }
            approvals.push(approval);
        }
        if approvals.is_empty() {
            return Ok(());
        }
        let list = |denied: bool| {
            let matching = approvals.iter().filter(|a| (a.granted == Some(false)) == denied);
            matching.map(|a| format!("{} {}", a.label, a.version).trim().to_owned()).collect::<Vec<_>>()
        };
        let denied = list(true);
        let error = if denied.is_empty() {
            let message = format!("Approve this content on the worker first: {}.", list(false).join(", "));
            preflight(ErrorCode::AuthorizationRequired, message)
        } else {
            let message = format!("The owner of the worker declined this content: {}.", denied.join(", "));
            preflight(ErrorCode::PermissionDenied, message)
        };
        Err(error.with_details(json!({ "approvals": approvals })))
    }
}

/// `None` for the local user, who owns everything here.
fn object_key(caller: &Caller, digest: &Digest) -> Option<String> {
    match caller {
        Caller::Local => None,
        Caller::Peer(id) => Some(format!("worker.object.{id}.{}", digest.hex())),
    }
}

fn revision_key(caller: &Caller, digest: &Digest) -> Option<String> {
    match caller {
        Caller::Local => None,
        Caller::Peer(id) => Some(format!("worker.revision.{id}.{}", digest.hex())),
    }
}
