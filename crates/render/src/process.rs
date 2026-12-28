//! Runs a child process whose whole tree can be stopped.

use std::{io, path::PathBuf, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, BufReader},
    process::Command,
    sync::watch,
};

/// Longest log line kept in one piece.
const MAX_LOG_LINE: u64 = 64 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaunchSpec {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub working_dir: PathBuf,
}

/// A running child. Dropping it kills the tree.
pub struct ProcessTree {
    tree: tree::Tree,
    id: Option<u32>,
    exit: watch::Receiver<Option<String>>,
}

impl ProcessTree {
    /// `on_line` receives every line of stdout and stderr.
    pub fn spawn<F, Fut>(spec: &LaunchSpec, on_line: F) -> io::Result<Self>
    where
        F: Fn(String) -> Fut + Clone + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let mut command = Command::new(&spec.program);
        command
            .args(&spec.args)
            .current_dir(&spec.working_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        for name in ["JAVA_TOOL_OPTIONS", "_JAVA_OPTIONS", "JDK_JAVA_OPTIONS", "CLASSPATH"] {
            // These would change the reproducible launch from outside.
            command.env_remove(name);
        }
        tree::configure(&mut command);
        let mut child = command.spawn()?;
        let tree = tree::Tree::adopt(&child)?;
        let id = child.id();
        if let Some(out) = child.stdout.take() {
            tokio::spawn(read_lines(out, on_line.clone()));
        }
        if let Some(err) = child.stderr.take() {
            tokio::spawn(read_lines(err, on_line));
        }
        let (tx, exit) = watch::channel(None);
        let leftovers = tree.clone();
        tokio::spawn(async move {
            let status = match child.wait().await {
                Ok(status) => status.to_string(),
                Err(e) => e.kind().to_string(),
            };
            leftovers.kill();
            let _ = tx.send(Some(status));
        });
        Ok(Self { tree, id, exit })
    }

    pub fn id(&self) -> Option<u32> {
        self.id
    }

    pub fn is_running(&self) -> bool {
        self.exit.borrow().is_none()
    }

    /// Waits for the exit and returns its description, such as `exit status: 1`.
    pub async fn exited(&self) -> String {
        let mut exit = self.exit.clone();
        match exit.wait_for(Option::is_some).await {
            Ok(status) => status.clone().unwrap_or_default(),
            Err(_) => "unknown exit status".into(),
        }
    }

    /// Gives the process `grace` to leave on its own, then kills the tree.
    pub async fn stop(&self, grace: Duration) {
        if tokio::time::timeout(grace, self.exited()).await.is_err() {
            self.tree.kill();
            // A process stuck in the kernel must not block the queue as well.
            let _ = tokio::time::timeout(Duration::from_secs(5), self.exited()).await;
        }
    }
}

impl Drop for ProcessTree {
    fn drop(&mut self) {
        if self.is_running() {
            self.tree.kill();
        }
    }
}

async fn read_lines<F, Fut>(stream: impl AsyncRead + Unpin, on_line: F)
where
    F: Fn(String) -> Fut,
    Fut: Future<Output = ()>,
{
    let mut reader = BufReader::new(stream);
    let mut line = Vec::new();
    loop {
        line.clear();
        match (&mut reader).take(MAX_LOG_LINE).read_until(b'\n', &mut line).await {
            Ok(0) | Err(_) => return,
            Ok(_) => on_line(String::from_utf8_lossy(&line).trim_end().to_owned()).await,
        }
    }
}

#[cfg(unix)]
mod tree {
    use rustix::process::{Pid, Signal, kill_process_group};
    use std::io;
    use tokio::process::{Child, Command};

    #[derive(Clone)]
    pub struct Tree(Pid);

    pub fn configure(command: &mut Command) {
        command.process_group(0);
    }

    impl Tree {
        pub fn adopt(child: &Child) -> io::Result<Self> {
            child
                .id()
                .and_then(|id| Pid::from_raw(id as i32))
                .map(Self)
                .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
        }

        pub fn kill(&self) {
            // An empty group is the goal, so "no such process" is fine.
            let _ = kill_process_group(self.0, Signal::KILL);
        }
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod tree {
    use std::{
        io,
        os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
        sync::Arc,
    };
    use tokio::process::{Child, Command};
    use windows_sys::Win32::System::{
        JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation, SetInformationJobObject,
            TerminateJobObject,
        },
        Threading::{
            CREATE_NO_WINDOW, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            PROCESS_POWER_THROTTLING_EXECUTION_SPEED, PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION,
            PROCESS_POWER_THROTTLING_STATE, ProcessPowerThrottling, SetProcessInformation,
        },
    };

    /// The system kills the job's processes when its last handle closes, so
    /// the game also dies if Frameport is terminated.
    #[derive(Clone)]
    pub struct Tree(Arc<OwnedHandle>);

    pub fn configure(command: &mut Command) {
        command.creation_flags(CREATE_NO_WINDOW);
    }

    /// Windows may save power on a program without a visible window. Older
    /// versions do not know the request, and a render works without it.
    fn full_speed(process: std::os::windows::io::RawHandle) {
        let state = PROCESS_POWER_THROTTLING_STATE {
            Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED
                | PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION,
            StateMask: 0,
        };
        // SAFETY: the pointer and size describe `state`, the structure this
        // information class expects. The handle is open.
        let ok = unsafe {
            SetProcessInformation(
                process,
                ProcessPowerThrottling,
                (&raw const state).cast(),
                size_of_val(&state) as u32,
            ) != 0
        };
        if !ok {
            tracing::debug!("the game may run slower: {}", io::Error::last_os_error());
        }
    }

    impl Tree {
        pub fn adopt(child: &Child) -> io::Result<Self> {
            let process = child.raw_handle().ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
            // SAFETY: both pointers may be null. The result is checked and then
            // owned by the `OwnedHandle`.
            let job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
            if job.is_null() {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: `job` is a valid handle that nothing else owns.
            let job = unsafe { OwnedHandle::from_raw_handle(job) };
            let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            // SAFETY: the pointer and size describe `limits`, the structure this
            // information class expects. Both handles are open.
            let ok = unsafe {
                SetInformationJobObject(
                    job.as_raw_handle(),
                    JobObjectExtendedLimitInformation,
                    (&raw const limits).cast(),
                    size_of_val(&limits) as u32,
                ) != 0
                    && AssignProcessToJobObject(job.as_raw_handle(), process) != 0
            };
            if !ok {
                return Err(io::Error::last_os_error());
            }
            full_speed(process);
            Ok(Self(Arc::new(job)))
        }

        pub fn kill(&self) {
            // SAFETY: the job handle stays open for as long as `self`.
            unsafe { TerminateJobObject(self.0.as_raw_handle(), 1) };
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn shell(script: &str) -> LaunchSpec {
        LaunchSpec {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), script.into()],
            working_dir: std::env::temp_dir(),
        }
    }

    #[tokio::test]
    async fn kills_grandchildren() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let process = ProcessTree::spawn(&shell("sleep 60 & echo $!; wait"), move |line| {
            let _ = tx.send(line);
            async {}
        })
        .unwrap();
        let grandchild: i32 = rx.recv().await.unwrap().parse().unwrap();
        let grandchild = rustix::process::Pid::from_raw(grandchild).unwrap();
        assert!(rustix::process::test_kill_process(grandchild).is_ok());
        process.stop(Duration::from_millis(10)).await;
        assert!(!process.is_running());
        for _ in 0..200 {
            if rustix::process::test_kill_process(grandchild).is_err() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the grandchild survived");
    }

    #[tokio::test]
    async fn reports_the_exit_status() {
        let process = ProcessTree::spawn(&shell("exit 3"), |_| async {}).unwrap();
        assert!(process.exited().await.contains('3'));
    }
}
