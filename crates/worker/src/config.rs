use frameport_profiles::Limits;
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

const GIB: u64 = 1 << 30;

/// Machine-local worker setup. Peers cannot see or change it.
#[derive(Clone, Debug)]
pub struct WorkerConfig {
    /// Isolated game directories.
    pub instances_dir: PathBuf,
    /// Copies for the second game that loads the next shot.
    pub spare_instances_dir: PathBuf,
    /// One private directory per attempt, on the same disk as `instances_dir`.
    pub jobs_dir: PathBuf,
    /// The launcher instance that provides Minecraft and worker-provided
    /// mods, as in `FlashbackSetup::source_instance`. Only ever read.
    pub source_instance: Option<PathBuf>,
    pub limits: Limits,
    pub quotas: Quotas,
    /// Stops a warm renderer after this long without work.
    pub idle_timeout: Duration,
    /// Shortest time between two live progress updates.
    pub progress_interval: Duration,
    /// How long a renderer may take to stop before it is abandoned.
    pub cancel_grace: Duration,
    /// A transfer that sends nothing for this long is interrupted.
    pub transfer_timeout: Duration,
    /// More words to remove from logs, for example the launcher account name.
    pub private_words: Vec<String>,
}

impl WorkerConfig {
    /// Defaults for a data directory as laid out in `docs/architecture.md`.
    pub fn new(home: &Path) -> Self {
        Self {
            instances_dir: home.join("instances"),
            spare_instances_dir: home.join("instances-spare"),
            jobs_dir: home.join("jobs"),
            source_instance: None,
            limits: Limits::default(),
            quotas: Quotas::default(),
            idle_timeout: Duration::from_secs(600),
            progress_interval: Duration::from_millis(500),
            cancel_grace: Duration::from_secs(60),
            transfer_timeout: Duration::from_secs(60),
            private_words: Vec::new(),
        }
    }
}

/// Checked before anything is staged. All but `reserve_bytes` apply to peers only.
#[derive(Clone, Debug)]
pub struct Quotas {
    pub max_input_bytes: u64,
    /// All inputs of one job.
    pub max_job_bytes: u64,
    /// All content of one profile.
    pub max_profile_bytes: u64,
    /// Expanded size of one input archive, such as a replay.
    pub max_expanded_bytes: u64,
    /// Attempts of one peer that are waiting, running or not acknowledged.
    pub max_open_jobs: usize,
    /// Disk space that is always left free.
    pub reserve_bytes: u64,
}

impl Default for Quotas {
    fn default() -> Self {
        Self {
            max_input_bytes: 8 * GIB,
            max_job_bytes: 16 * GIB,
            max_profile_bytes: 8 * GIB,
            max_expanded_bytes: 32 * GIB,
            max_open_jobs: 1000,
            reserve_bytes: 2 * GIB,
        }
    }
}
