//! The service log: one redacted line per event, in files of limited size.

use frameport_ipc::Layout;
use frameport_worker::Sanitizer;
use std::{
    fs::{self, File},
    io::{self, Write},
    path::PathBuf,
    sync::{Arc, Mutex, PoisonError},
};
use tracing_subscriber::{EnvFilter, fmt::MakeWriter};

const FILE_LIMIT: u64 = 8 * 1024 * 1024;
const OLD_FILES: u32 = 3;
pub(crate) const CURRENT: &str = "service.log";

/// Starts logging unless the host program already set up its own.
pub(crate) fn init(layout: &Layout) {
    let filter = EnvFilter::try_from_env("FRAMEPORT_LOG").unwrap_or_else(|_| EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_ansi(false)
        .with_writer(Log::new(layout.logs(), FILE_LIMIT, sanitizer(layout, &[])))
        .try_init();
}

pub(crate) fn sanitizer(layout: &Layout, words: &[String]) -> Sanitizer {
    Sanitizer::for_this_user(vec![layout.home().to_owned()], words)
}

#[derive(Clone)]
struct Log(Arc<Shared>);

struct Shared {
    dir: PathBuf,
    limit: u64,
    sanitizer: Sanitizer,
    /// Opened with the first line, so an unused logger leaves no file.
    file: Mutex<Option<(File, u64)>>,
}

impl Log {
    fn new(dir: PathBuf, limit: u64, sanitizer: Sanitizer) -> Self {
        Self(Arc::new(Shared { dir, limit, sanitizer, file: Mutex::default() }))
    }
}

impl Shared {
    fn append(&self, event: &str) -> io::Result<()> {
        let mut line = self.sanitizer.clean(event.trim_end());
        line.push('\n');
        let mut open = self.file.lock().unwrap_or_else(PoisonError::into_inner);
        if open.as_ref().is_some_and(|(_, size)| size + line.len() as u64 > self.limit) {
            *open = None;
            self.rotate()?;
        }
        if open.is_none() {
            let file = File::options().create(true).append(true).open(self.dir.join(CURRENT))?;
            let size = file.metadata()?.len();
            *open = Some((file, size));
        }
        let (file, size) = open.as_mut().expect("the file was just opened");
        file.write_all(line.as_bytes())?;
        *size += line.len() as u64;
        Ok(())
    }

    fn rotate(&self) -> io::Result<()> {
        let old = |n: u32| self.dir.join(format!("service.{n}.log"));
        for n in (1..OLD_FILES).rev() {
            match fs::rename(old(n), old(n + 1)) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
        }
        fs::rename(self.dir.join(CURRENT), old(1))
    }
}

/// Receives one whole event per call.
struct Line(Arc<Shared>);

impl Write for Line {
    fn write(&mut self, event: &[u8]) -> io::Result<usize> {
        self.0.append(&String::from_utf8_lossy(event))?;
        Ok(event.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl MakeWriter<'_> for Log {
    type Writer = Line;
    fn make_writer(&self) -> Line {
        Line(self.0.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_are_redacted_and_files_rotate() {
        let dir = tempfile::tempdir().unwrap();
        let words = ["Studio-Tower".to_owned()];
        let log = Log::new(dir.path().to_owned(), 200, Sanitizer::new(&[], &words));
        let subscriber = tracing_subscriber::fmt().with_ansi(false).with_writer(log).finish();
        tracing::subscriber::with_default(subscriber, || {
            for n in 0..20 {
                tracing::info!(n, "Studio-Tower opened /srv/films/take.mp4\nwith token=abcdef123");
            }
        });
        let read = |name: &str| fs::read_to_string(dir.path().join(name)).unwrap();
        let newest = read(CURRENT);
        assert!(newest.contains("n=19") && newest.ends_with('\n'), "{newest}");
        for text in [newest, read("service.1.log"), read("service.3.log")] {
            assert!(text.len() <= 200 && !text.is_empty());
            for private in ["Studio", "/srv", "abcdef"] {
                assert!(!text.contains(private), "{text}");
            }
        }
        assert!(!dir.path().join("service.4.log").exists());
    }
}
