use crate::HOME_ENV;
use rustix::process::geteuid;
use std::{
    fs::{DirBuilder, Permissions},
    io,
    os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    process::Stdio,
};
use tokio::net::{UnixListener, UnixStream};

pub(crate) type ClientStream = UnixStream;
pub(crate) type ServerStream = UnixStream;

/// `sun_path` holds 104 bytes on macOS, including the terminator.
const MAX_SOCKET_PATH: usize = 103;

pub(crate) fn create_private_dir(dir: &Path) -> io::Result<()> {
    DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    let meta = std::fs::metadata(dir)?;
    if meta.uid() != geteuid().as_raw() {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    if meta.mode() & 0o777 != 0o700 {
        std::fs::set_permissions(dir, Permissions::from_mode(0o700))?;
    }
    Ok(())
}

pub(crate) fn endpoint(home: &Path, key: &str) -> PathBuf {
    let path = home.join("run/service.sock");
    if path.as_os_str().len() <= MAX_SOCKET_PATH { path } else { short_dir(key).join("service.sock") }
}

/// Independent of `TMPDIR`, which can differ between the service and a client.
fn short_dir(key: &str) -> PathBuf {
    PathBuf::from(format!("/tmp/frameport-{}-{key}", geteuid().as_raw()))
}

/// Anyone can write to `/tmp`, so an existing entry must be a real directory
/// that belongs to this user.
fn create_short_dir(dir: &Path) -> io::Result<()> {
    match DirBuilder::new().mode(0o700).create(dir) {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
        _ => {}
    }
    if !std::fs::symlink_metadata(dir)?.is_dir() {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    create_private_dir(dir)
}

fn same_user(stream: &UnixStream) -> io::Result<bool> {
    Ok(stream.peer_cred()?.uid() == geteuid().as_raw())
}

pub(crate) async fn connect(endpoint: &Path) -> io::Result<ClientStream> {
    let stream = UnixStream::connect(endpoint).await?;
    if same_user(&stream)? { Ok(stream) } else { Err(io::ErrorKind::PermissionDenied.into()) }
}

pub(crate) struct Listener {
    inner: UnixListener,
    path: PathBuf,
    /// Set when the socket has a directory of its own outside the home.
    short_dir: Option<PathBuf>,
}

impl Listener {
    /// The caller holds the instance lock, so an existing socket is stale.
    pub fn bind(home: &Path, endpoint: PathBuf) -> io::Result<Self> {
        let short_dir = endpoint.parent().filter(|dir| !dir.starts_with(home)).map(Path::to_owned);
        if let Some(dir) = &short_dir {
            create_short_dir(dir)?;
        }
        match std::fs::symlink_metadata(&endpoint) {
            Ok(meta) if meta.file_type().is_socket() => std::fs::remove_file(&endpoint)?,
            Ok(_) => return Err(io::ErrorKind::AlreadyExists.into()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        // Its directory is already private when the socket appears.
        let listener = Self { inner: UnixListener::bind(&endpoint)?, path: endpoint, short_dir };
        std::fs::set_permissions(&listener.path, Permissions::from_mode(0o600))?;
        Ok(listener)
    }

    /// Cancel safe.
    pub async fn accept(&mut self) -> io::Result<ServerStream> {
        loop {
            let (stream, _) = self.inner.accept().await?;
            match same_user(&stream) {
                Ok(true) => return Ok(stream),
                Ok(false) => tracing::warn!("refused a local API client owned by another user"),
                // The client has already gone.
                Err(e) => tracing::debug!(kind = %e.kind(), "local API client has no credentials"),
            }
        }
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
        if let Some(dir) = &self.short_dir {
            let _ = std::fs::remove_dir(dir);
        }
    }
}

pub(crate) struct ServiceProcess(tokio::process::Child);

impl ServiceProcess {
    #[allow(unsafe_code)]
    pub fn spawn(executable: &Path, home: &Path) -> io::Result<Self> {
        let mut command = tokio::process::Command::new(executable);
        command
            .args(["service", "run"])
            .env(HOME_ENV, home)
            .current_dir(home)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        // A new session keeps terminal signals and hangups away from it.
        // SAFETY: `setsid` is async-signal-safe and the closure allocates nothing.
        unsafe { command.pre_exec(|| Ok(rustix::process::setsid().map(drop)?)) };
        command.spawn().map(Self)
    }

    pub fn has_exited(&mut self) -> io::Result<bool> {
        Ok(self.0.try_wait()?.is_some())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_planted_short_directory_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("target");
        std::fs::create_dir(&target).unwrap();
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert_eq!(create_short_dir(&link).unwrap_err().kind(), io::ErrorKind::PermissionDenied);

        let loose = tmp.path().join("loose");
        std::fs::create_dir(&loose).unwrap();
        std::fs::set_permissions(&loose, Permissions::from_mode(0o777)).unwrap();
        create_short_dir(&loose).unwrap();
        assert_eq!(std::fs::metadata(&loose).unwrap().mode() & 0o777, 0o700);
    }

    #[tokio::test]
    async fn only_sockets_are_replaced() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("s");
        std::fs::write(&path, "not a socket").unwrap();
        assert!(Listener::bind(tmp.path(), path.clone()).is_err());
        std::fs::remove_file(&path).unwrap();
        // Leaves the file behind, like a crash.
        drop(std::os::unix::net::UnixListener::bind(&path).unwrap());
        assert!(connect(&path).await.is_err());
        let listener = Listener::bind(tmp.path(), path.clone()).unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
        connect(&path).await.unwrap();
        drop(listener);
        assert!(!path.exists());
    }
}
