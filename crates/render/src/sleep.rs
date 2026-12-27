//! Keeps the machine and its display awake while a guard is alive.

use std::io;

/// Dropping the guard allows sleep again. If Frameport dies without dropping
/// it, the system releases the request by itself.
pub struct SleepGuard {
    _request: platform::Request,
}

impl SleepGuard {
    pub fn acquire() -> io::Result<Self> {
        Ok(Self { _request: platform::Request::new()? })
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use std::{
        io,
        process::{Child, Command, Stdio},
    };

    /// `caffeinate` holds the power assertion. `-w` ends it with this process.
    pub struct Request(pub(super) Child);

    impl Request {
        pub fn new() -> io::Result<Self> {
            Command::new("/usr/bin/caffeinate")
                .args(["-d", "-i", "-w", &std::process::id().to_string()])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map(Self)
        }
    }

    impl Drop for Request {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod platform {
    use std::{
        io,
        os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    };
    use windows_sys::Win32::{
        Foundation::INVALID_HANDLE_VALUE,
        System::{
            Power::{
                PowerClearRequest, PowerCreateRequest, PowerRequestDisplayRequired,
                PowerRequestSystemRequired, PowerSetRequest,
            },
            SystemServices::POWER_REQUEST_CONTEXT_VERSION,
            Threading::{POWER_REQUEST_CONTEXT_SIMPLE_STRING, REASON_CONTEXT, REASON_CONTEXT_0},
        },
    };

    /// A power request belongs to a handle. `SetThreadExecutionState` belongs
    /// to a thread, which does not fit async code.
    pub struct Request(OwnedHandle);

    impl Request {
        pub fn new() -> io::Result<Self> {
            let mut reason: Vec<u16> = "Frameport is rendering".encode_utf16().chain([0]).collect();
            let context = REASON_CONTEXT {
                Version: POWER_REQUEST_CONTEXT_VERSION,
                Flags: POWER_REQUEST_CONTEXT_SIMPLE_STRING,
                Reason: REASON_CONTEXT_0 { SimpleReasonString: reason.as_mut_ptr() },
            };
            // SAFETY: `context` and the string it points to outlive the call,
            // which copies them.
            let handle = unsafe { PowerCreateRequest(&context) };
            if handle.is_null() || handle == INVALID_HANDLE_VALUE {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: the handle is valid and nothing else owns it.
            let request = Self(unsafe { OwnedHandle::from_raw_handle(handle) });
            for kind in [PowerRequestSystemRequired, PowerRequestDisplayRequired] {
                // SAFETY: the handle is open.
                if unsafe { PowerSetRequest(request.0.as_raw_handle(), kind) } == 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            Ok(request)
        }
    }

    impl Drop for Request {
        fn drop(&mut self) {
            for kind in [PowerRequestSystemRequired, PowerRequestDisplayRequired] {
                // SAFETY: the handle closes only after this returns.
                unsafe { PowerClearRequest(self.0.as_raw_handle(), kind) };
            }
        }
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
mod platform {
    use std::io;

    pub struct Request;

    impl Request {
        pub fn new() -> io::Result<Self> {
            Err(io::ErrorKind::Unsupported.into())
        }
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use rustix::process::{Pid, test_kill_process};

    #[test]
    fn dropping_the_guard_ends_therequest() {
        let guard = SleepGuard::acquire().unwrap();
        let pid = Pid::from_raw(guard._request.0.id() as i32).unwrap();
        assert!(test_kill_process(pid).is_ok());
        drop(guard);
        assert!(test_kill_process(pid).is_err());
    }
}
