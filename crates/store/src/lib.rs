//! Durable state for a Frameport service.
//!
//! [`Db`] is the SQLite database: profiles, the queue, the event journal,
//! peers and the worker's own journal. [`Objects`] is the content-addressed
//! file store. Both are cheap to clone and safe to share between threads.
//! Every call may block on disk I/O, so async code uses `spawn_blocking`.

mod db;
mod disk;
mod events;
mod fault;
mod jobs;
mod logs;
mod objects;
mod peers;
mod profiles;
mod worker;

pub use db::Db;
pub use disk::{available_space, ensure_space};
pub use events::{EventFilter, EventPage, Snapshot};
pub use jobs::{Attempt, Change, Delivery, DeliveryRecord, JobRecord, NewJob, Submission};
pub use logs::{LogRole, MAX_LOG_BYTES};
pub use objects::{Hold, Objects, Staged};
pub use peers::ApprovalRequest;
pub use worker::{WorkerJob, WorkerUpdate};

use frameport_core::Result;
use std::path::Path;

/// The database and object store of one data directory.
#[derive(Clone)]
pub struct Store {
    pub db: Db,
    pub objects: Objects,
}

impl Store {
    /// Opens `state.sqlite`, `objects/` and `staging/` under `home`, creating
    /// what is missing. Only one process may use a data directory at a time.
    pub fn open(home: &Path) -> Result<Self> {
        std::fs::create_dir_all(home)?;
        let db = Db::open(&home.join("state.sqlite"))?;
        let objects = Objects::open(&home.join("objects"), &home.join("staging"), db.clone())?;
        Ok(Self { db, objects })
    }
}
