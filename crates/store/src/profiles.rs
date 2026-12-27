use crate::{
    Db,
    db::{json, tag, to_json},
    fault::Outcome,
    peers::caller_key,
};
use frameport_core::{
    Digest, Error, ErrorCode, ProfileId, Result, Stage, Timestamp,
    peer::Caller,
    profile::{ProfileRevision, ProfileSpec},
};
use rusqlite::{OptionalExtension, Row, Transaction, params};

/// Activated revisions a worker remembers for each device.
const KEPT_REVISIONS: u32 = 16;

const SELECT: &str = "SELECT r.* FROM profile_revisions r JOIN profiles p ON p.id = r.profile_id";
const NEWEST: &str = "r.number = (SELECT MAX(number) FROM profile_revisions WHERE profile_id = p.id)";

impl Db {
    /// Creates the profile named in `spec`, or adds a revision if its content
    /// differs from the newest one. Saving identical content changes nothing.
    pub fn save_profile(&self, spec: &ProfileSpec) -> Result<ProfileRevision> {
        self.write(|tx| {
            let digest = spec.digest();
            let existing = find(tx, "p.name = ?1", &spec.name)?;
            if let Some(r) = existing.as_ref().filter(|r| r.digest == digest) {
                return Ok(r.clone());
            }
            let now = Timestamp::now();
            let (profile_id, number) = match existing {
                Some(r) => (r.profile_id, r.number + 1),
                None => {
                    let id = ProfileId::generate();
                    tx.execute(
                        "INSERT INTO profiles (id, name, created_at) VALUES (?1, ?2, ?3)",
                        params![id.as_str(), spec.name, now.0],
                    )?;
                    (id, 1)
                }
            };
            tx.execute(
                "INSERT INTO profile_revisions (profile_id, number, digest, created_at, spec)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![profile_id.as_str(), number, digest.as_str(), now.0, to_json(spec)?],
            )?;
            put_assets(tx, &digest, spec)?;
            Ok(ProfileRevision { profile_id, number, digest, created_at: now, spec: spec.clone() })
        })
    }

    /// The newest revision of every profile, by name.
    pub fn profiles(&self) -> Result<Vec<ProfileRevision>> {
        self.read(|tx| {
            tx.prepare_cached(&format!("{SELECT} WHERE p.deleted_at IS NULL AND {NEWEST} ORDER BY p.name"))?
                .query_and_then([], from_row)?
                .collect()
        })
    }

    /// The newest revision of a profile, given its ID or name.
    pub fn profile(&self, id_or_name: &str) -> Result<ProfileRevision> {
        self.read(|tx| {
            let found = match find(tx, "p.id = ?1", id_or_name)? {
                Some(r) => Some(r),
                None => find(tx, "p.name = ?1", id_or_name)?,
            };
            found.ok_or_else(|| Error::not_found(format!("Profile '{id_or_name}'")).into())
        })
    }

    /// A frozen revision by digest, including those of deleted profiles.
    pub fn revision(&self, digest: &Digest) -> Result<ProfileRevision> {
        self.read(|tx| {
            tx.prepare_cached(&format!(
                "{SELECT} WHERE r.digest = ?1 ORDER BY r.created_at DESC, r.number DESC"
            ))?
            .query_and_then([digest.as_str()], from_row)?
            .next()
            .unwrap_or_else(|| Err(Error::not_found("The profile revision").into()))
        })
    }

    /// Refused while an unfinished job uses any revision of the profile.
    /// Revisions are kept so finished jobs can still be retried.
    pub fn delete_profile(&self, id: &ProfileId) -> Result<()> {
        self.write(|tx| {
            if find(tx, "p.id = ?1", id.as_str())?.is_none() {
                return Err(Error::not_found(format!("Profile {id}")).into());
            }
            let user: Option<String> = tx
                .query_row(
                    "SELECT id FROM jobs
                     WHERE state NOT IN ('completed', 'failed', 'cancelled')
                       AND profile_revision IN (SELECT digest FROM profile_revisions WHERE profile_id = ?1)
                     LIMIT 1",
                    [id.as_str()],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(job) = user {
                return Err(Error::new(
                    ErrorCode::InvalidState,
                    Stage::Request,
                    format!("Job {job} still uses this profile. Wait for it to finish or cancel it first."),
                )
                .into());
            }
            tx.execute(
                "UPDATE profiles SET deleted_at = ?2 WHERE id = ?1",
                params![id.as_str(), Timestamp::now().0],
            )?;
            Ok(())
        })
    }

    /// Worker side: remembers a revision that `caller` activated here. Older
    /// ones of this caller are forgotten unless a job still needs them.
    pub fn save_worker_revision(&self, caller: &Caller, revision: &ProfileRevision) -> Result<()> {
        self.write(|tx| {
            let caller = caller_key(caller);
            tx.execute(
                "INSERT OR REPLACE INTO worker_revisions (caller, digest, revision) VALUES (?1, ?2, ?3)",
                params![caller, revision.digest.as_str(), to_json(revision)?],
            )?;
            put_assets(tx, &revision.digest, &revision.spec)?;
            forget_worker_revisions(tx, caller, KEPT_REVISIONS)
        })
    }

    /// Whether `caller` activated this revision and it is still remembered.
    pub fn has_worker_revision(&self, caller: &Caller, digest: &Digest) -> Result<bool> {
        self.read(|tx| {
            let sql = "SELECT EXISTS (SELECT 1 FROM worker_revisions WHERE caller = ?1 AND digest = ?2)";
            Ok(tx.prepare_cached(sql)?.query_row([caller_key(caller), digest.as_str()], |r| r.get(0))?)
        })
    }

    pub fn worker_revision(&self, digest: &Digest) -> Result<Option<ProfileRevision>> {
        self.read(|tx| {
            tx.prepare_cached("SELECT revision FROM worker_revisions WHERE digest = ?1")?
                .query_and_then([digest.as_str()], |r| json(r, "revision"))?
                .next()
                .transpose()
        })
    }

    /// Worker side: every remembered revision, most recently activated first.
    pub fn worker_revisions(&self) -> Result<Vec<ProfileRevision>> {
        self.read(|tx| {
            tx.prepare_cached("SELECT revision FROM worker_revisions ORDER BY seq DESC")?
                .query_and_then([], |r| json(r, "revision"))?
                .collect()
        })
    }
}

/// Deletes what `caller` activated, except for its `keep` newest revisions and
/// those of attempts whose result was not acknowledged.
pub(crate) fn forget_worker_revisions(tx: &Transaction<'_>, caller: &str, keep: u32) -> Outcome<()> {
    let forgotten = tx
        .prepare_cached(
            "DELETE FROM worker_revisions WHERE caller = ?1
                 AND seq NOT IN (SELECT seq FROM worker_revisions WHERE caller = ?1 ORDER BY seq DESC LIMIT ?2)
                 AND digest NOT IN (SELECT profile_revision FROM worker_jobs WHERE acknowledged = 0)
             RETURNING digest",
        )?
        .query_map(params![caller, keep], |r| r.get(0))?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    for digest in forgotten {
        tx.execute(
            "DELETE FROM revision_assets WHERE revision = ?1
                 AND NOT EXISTS (SELECT 1 FROM worker_revisions WHERE digest = ?1)
                 AND NOT EXISTS (SELECT 1 FROM profile_revisions WHERE digest = ?1)",
            [digest],
        )?;
    }
    Ok(())
}

fn find(tx: &Transaction<'_>, condition: &str, value: &str) -> Outcome<Option<ProfileRevision>> {
    tx.prepare_cached(&format!("{SELECT} WHERE p.deleted_at IS NULL AND {condition} AND {NEWEST}"))?
        .query_and_then([value], from_row)?
        .next()
        .transpose()
}

fn put_assets(tx: &Transaction<'_>, revision: &Digest, spec: &ProfileSpec) -> Outcome<()> {
    let mut insert =
        tx.prepare_cached("INSERT OR IGNORE INTO revision_assets (revision, digest) VALUES (?1, ?2)")?;
    for digest in spec.assets().keys() {
        insert.execute([revision.as_str(), digest.as_str()])?;
    }
    Ok(())
}

fn from_row(r: &Row<'_>) -> Outcome<ProfileRevision> {
    Ok(ProfileRevision {
        profile_id: ProfileId(r.get("profile_id")?),
        number: r.get("number")?,
        digest: tag(r, "digest")?,
        created_at: Timestamp(r.get("created_at")?),
        spec: json(r, "spec")?,
    })
}
