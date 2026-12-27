//! A text that a user can read and then attach to a bug report.

use crate::{logging, service::Inner};
use frameport_core::{
    Result, Timestamp,
    api::{JobFilter, Settings, SupportBundle},
    job::{JobState, WorkerTarget},
};
use std::{
    collections::HashMap,
    fmt::Write,
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::Path,
};

const LOG_BYTES: u64 = 64 * 1024;
const FAILED_JOBS: u32 = 20;

impl Inner {
    pub async fn support_bundle(&self) -> Result<SupportBundle> {
        let status = self.status().await?;
        let settings = self.settings();
        let filter =
            JobFilter { limit: Some(FAILED_JOBS), states: vec![JobState::Failed], ..Default::default() };
        let (peers, failed, cache, queue) = self
            .with_store(move |s| {
                let mut queue: HashMap<JobState, usize> = HashMap::new();
                for job in s.db.jobs(&JobFilter::default())? {
                    *queue.entry(job.state).or_default() += 1;
                }
                Ok((s.db.peers()?, s.db.jobs(&filter)?, s.objects.info()?, queue))
            })
            .await?;

        // Names say who owns a device, so numbers stand in for them.
        let mut words = vec![settings.device_name.clone()];
        words.extend(peers.iter().flat_map(|p| [p.name.clone(), p.id.to_string()]));
        // The default name is also part of every technical name here.
        words.retain(|w| !w.eq_ignore_ascii_case(&Settings::default().device_name));
        let sanitizer = logging::sanitizer(&self.layout, &words);

        let mut out = String::new();
        let mut line = |text: String| {
            let _ = writeln!(out, "{}", sanitizer.clean(&text));
        };
        line(format!("Frameport {} support summary, {}", status.app_version, Timestamp::now().0));
        line(format!("System: {} {}", std::env::consts::OS, std::env::consts::ARCH));
        line(format!("State: {:?}, queue paused: {}", status.state, status.queue_paused));
        line(format!("Roles: controller {}, worker {}", status.roles.controller, status.roles.worker));
        for problem in &status.problems {
            line(format!("Problem: {:?} at {:?}: {problem}", problem.code, problem.stage));
        }
        line(format!(
            "Settings: retries {}, idle timeout {} s, discovery {}, port {}, updates {:?}, Flashback set up {}, \
             simulated renderer {}",
            settings.max_retries,
            settings.idle_timeout_seconds,
            settings.discovery,
            settings.listen_port,
            settings.update_channel,
            settings.flashback.is_some(),
            settings.simulated_renderer
        ));
        line(format!(
            "Cache: {} objects, {} bytes, {} pinned, limit {}",
            cache.objects, cache.bytes, cache.pinned_bytes, cache.limit_bytes
        ));
        let mut counts: Vec<_> = queue.into_iter().map(|(state, n)| format!("{state:?} {n}")).collect();
        counts.sort();
        line(format!("Jobs: {}", if counts.is_empty() { "none".into() } else { counts.join(", ") }));

        let peers = peers.iter().enumerate().map(|(n, p)| (WorkerTarget::Peer(p.id.clone()), n + 1, Some(p)));
        for (target, number, peer) in std::iter::once((WorkerTarget::Local, 0, None)).chain(peers) {
            let Some(info) = self.last_info(&target).await? else { continue };
            let connected = peer.is_none_or(|p| p.connected);
            line(format!(
                "Device {number}: app {}, {}, connected {connected}, {} bytes free",
                info.app_version, info.platform, info.free_bytes
            ));
            for r in &info.renderers {
                line(format!("  Renderer {} {}, available {}", r.id, r.version, r.available));
                for problem in &r.problems {
                    line(format!("    {:?}: {problem}", problem.code));
                }
            }
        }
        for job in &failed {
            if let Some(error) = &job.error {
                line(format!("Failed {} attempt {}: {:?}: {error}", job.id, job.attempt, error.code));
            }
        }
        line("Log:".into());
        for text in tail(&self.layout.logs().join(logging::CURRENT)).lines() {
            line(text.to_owned());
        }
        Ok(SupportBundle { text: out })
    }
}

/// The last whole lines of a file, if it can be read.
fn tail(path: &Path) -> String {
    let read = || -> std::io::Result<Vec<u8>> {
        let mut file = File::open(path)?;
        let start = file.metadata()?.len().saturating_sub(LOG_BYTES);
        file.seek(SeekFrom::Start(start))?;
        let mut bytes = Vec::new();
        file.take(LOG_BYTES).read_to_end(&mut bytes)?;
        if start > 0 {
            let line = bytes.iter().position(|b| *b == b'\n').map_or(bytes.len(), |n| n + 1);
            bytes.drain(..line);
        }
        Ok(bytes)
    };
    String::from_utf8_lossy(&read().unwrap_or_default()).into_owned()
}
