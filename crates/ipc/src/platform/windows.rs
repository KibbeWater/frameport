//! Named pipe transport. Every handle, SID and descriptor here belongs to the
//! current user, so other accounts can neither connect nor pose as the service.
#![allow(unsafe_code)]

use crate::HOME_ENV;
use std::{
    ffi::{OsStr, OsString, c_void},
    io,
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Path, PathBuf},
    ptr::{null, null_mut},
    time::Duration,
};
use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions};
use windows_sys::Win32::{
    Foundation::{ERROR_PIPE_BUSY, HANDLE, LocalFree, WAIT_OBJECT_0, WAIT_TIMEOUT},
    Security::{
        Authorization::{
            ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo,
            SDDL_REVISION_1, SE_KERNEL_OBJECT,
        },
        EqualSid, GetTokenInformation, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
        SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER, TokenUser,
    },
    System::Threading::{
        CREATE_NO_WINDOW, CREATE_UNICODE_ENVIRONMENT, CreateProcessW, DETACHED_PROCESS, GetCurrentProcess,
        OpenProcessToken, PROCESS_INFORMATION, STARTUPINFOW, WaitForSingleObject,
    },
};

pub(crate) type ClientStream = NamedPipeClient;
pub(crate) type ServerStream = NamedPipeServer;

pub(crate) fn create_private_dir(dir: &Path) -> io::Result<()> {
    std::fs::create_dir_all(dir)
}

pub(crate) fn endpoint(_home: &Path, key: &str) -> PathBuf {
    PathBuf::from(format!(r"\\.\pipe\frameport-{key}"))
}

fn check(ok: i32) -> io::Result<()> {
    if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

fn wide(text: &OsStr) -> Vec<u16> {
    text.encode_wide().chain([0]).collect()
}

/// Memory that Win32 allocated with `LocalAlloc`.
struct Local(*mut c_void);

impl Drop for Local {
    fn drop(&mut self) {
        // SAFETY: the pointer came from an API that documents `LocalFree`.
        unsafe { LocalFree(self.0) };
    }
}

/// The current user's `TOKEN_USER`, followed by the SID it points to.
struct CurrentUser(Vec<u64>);

impl CurrentUser {
    fn get() -> io::Result<Self> {
        let mut token: HANDLE = null_mut();
        // SAFETY: `token` outlives the call and is owned once it succeeds.
        let token = unsafe {
            check(OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token))?;
            OwnedHandle::from_raw_handle(token)
        };
        let mut bytes = 0;
        // SAFETY: a null buffer of length zero asks for the needed size.
        unsafe { GetTokenInformation(token.as_raw_handle(), TokenUser, null_mut(), 0, &mut bytes) };
        if bytes == 0 {
            return Err(io::Error::last_os_error());
        }
        // `u64` elements give `TOKEN_USER` the alignment it needs.
        let mut buffer = vec![0u64; (bytes as usize).div_ceil(size_of::<u64>())];
        // SAFETY: the buffer holds at least `bytes` bytes.
        check(unsafe {
            GetTokenInformation(
                token.as_raw_handle(),
                TokenUser,
                buffer.as_mut_ptr().cast(),
                bytes,
                &mut bytes,
            )
        })?;
        Ok(Self(buffer))
    }

    fn sid(&self) -> PSID {
        // SAFETY: `get` filled the buffer with an aligned `TOKEN_USER`.
        unsafe { (*self.0.as_ptr().cast::<TOKEN_USER>()).User.Sid }
    }

    fn sid_string(&self) -> io::Result<String> {
        let mut text: *mut u16 = null_mut();
        // SAFETY: the SID is valid for as long as `self`.
        check(unsafe { ConvertSidToStringSidW(self.sid(), &mut text) })?;
        let owned = Local(text.cast());
        // SAFETY: the API returned a terminated string that `owned` keeps alive.
        let units = unsafe {
            let len = (0..).take_while(|i| *text.add(*i) != 0).count();
            std::slice::from_raw_parts(owned.0.cast::<u16>(), len)
        };
        Ok(OsString::from_wide(units).to_string_lossy().into_owned())
    }
}

/// Full access for the current user and an empty entry for everyone else.
fn user_only_descriptor() -> io::Result<Local> {
    let sid = CurrentUser::get()?.sid_string()?;
    // The explicit owner matters for administrators, whose objects otherwise
    // belong to the Administrators group. Clients check it.
    let sddl = wide(OsStr::new(&format!("O:{sid}D:P(A;;GA;;;{sid})")));
    let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
    // SAFETY: `sddl` is terminated and `descriptor` receives a `LocalAlloc` block.
    check(unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            null_mut(),
        )
    })?;
    Ok(Local(descriptor))
}

/// Stops another account that claimed the name first from posing as the service.
fn owned_by_current_user(pipe: &NamedPipeClient) -> io::Result<bool> {
    let user = CurrentUser::get()?;
    let mut owner: PSID = null_mut();
    let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
    // SAFETY: the handle is open for reading, which includes `READ_CONTROL`.
    let status = unsafe {
        GetSecurityInfo(
            pipe.as_raw_handle(),
            SE_KERNEL_OBJECT,
            OWNER_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            null_mut(),
            null_mut(),
            &mut descriptor,
        )
    };
    if status != 0 {
        return Err(io::Error::from_raw_os_error(status as i32));
    }
    let _descriptor = Local(descriptor);
    // SAFETY: `owner` points into `_descriptor` and the user SID into `user`.
    Ok(!owner.is_null() && unsafe { EqualSid(owner, user.sid()) } != 0)
}

pub(crate) async fn connect(endpoint: &Path) -> io::Result<ClientStream> {
    let mut attempts = 0;
    let pipe = loop {
        match ClientOptions::new().open(endpoint) {
            Ok(pipe) => break pipe,
            // Every instance is taken until the server creates the next one.
            Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) && attempts < 100 => {
                attempts += 1;
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            Err(e) => return Err(e),
        }
    };
    if owned_by_current_user(&pipe)? { Ok(pipe) } else { Err(io::ErrorKind::PermissionDenied.into()) }
}

pub(crate) struct Listener {
    name: PathBuf,
    /// Waiting for a client. One instance always exists, so the name is never free.
    next: NamedPipeServer,
}

impl Listener {
    pub fn bind(_home: &Path, endpoint: PathBuf) -> io::Result<Self> {
        let next = create_instance(&endpoint, true)?;
        Ok(Self { name: endpoint, next })
    }

    /// Cancel safe.
    pub async fn accept(&mut self) -> io::Result<ServerStream> {
        if let Err(e) = self.next.connect().await {
            // The client left before it was accepted. Make the instance usable again.
            let _ = self.next.disconnect();
            return Err(e);
        }
        let next = create_instance(&self.name, false)?;
        Ok(std::mem::replace(&mut self.next, next))
    }
}

fn create_instance(name: &Path, first: bool) -> io::Result<NamedPipeServer> {
    let descriptor = user_only_descriptor()?;
    let mut attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor.0,
        bInheritHandle: 0,
    };
    // SAFETY: `attributes` and its descriptor are valid for the whole call.
    unsafe {
        ServerOptions::new()
            .first_pipe_instance(first)
            .reject_remote_clients(true)
            .create_with_security_attributes_raw(name, (&raw mut attributes).cast())
    }
}

pub(crate) struct ServiceProcess(OwnedHandle);

impl ServiceProcess {
    /// Calls `CreateProcessW` directly. `std::process::Command` either passes
    /// on every inheritable handle, which keeps a caller's output pipe open for
    /// the life of the service, or hands over standard handles that are not
    /// valid in the child.
    pub fn spawn(executable: &Path, home: &Path) -> io::Result<Self> {
        let application = wide(executable.as_os_str());
        // Quotes cannot occur in a Windows path, so this needs no escaping.
        let mut arguments = OsString::from("\"");
        arguments.push(executable);
        arguments.push("\" service run");
        let mut command_line = wide(&arguments);
        let environment = environment_block(home);
        let directory = wide(home.as_os_str());

        // SAFETY: all-zero is a valid value for both plain C structures.
        let (mut startup, mut process): (STARTUPINFOW, PROCESS_INFORMATION) =
            unsafe { (std::mem::zeroed(), std::mem::zeroed()) };
        startup.cb = size_of::<STARTUPINFOW>() as u32;
        // SAFETY: every string is terminated and outlives the call. The command
        // line is writable, as `CreateProcessW` requires.
        check(unsafe {
            CreateProcessW(
                application.as_ptr(),
                command_line.as_mut_ptr(),
                null(),
                null(),
                0,
                DETACHED_PROCESS | CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT,
                environment.as_ptr().cast(),
                directory.as_ptr(),
                &startup,
                &mut process,
            )
        })?;
        // SAFETY: the call succeeded, so both handles are open and ours.
        unsafe {
            drop(OwnedHandle::from_raw_handle(process.hThread));
            Ok(Self(OwnedHandle::from_raw_handle(process.hProcess)))
        }
    }

    pub fn has_exited(&mut self) -> io::Result<bool> {
        // SAFETY: the handle is open for as long as `self`.
        match unsafe { WaitForSingleObject(self.0.as_raw_handle(), 0) } {
            WAIT_OBJECT_0 => Ok(true),
            WAIT_TIMEOUT => Ok(false),
            _ => Err(io::Error::last_os_error()),
        }
    }
}

/// This process's environment with `FRAMEPORT_HOME` set, in the sorted,
/// double-terminated form that Windows expects.
fn environment_block(home: &Path) -> Vec<u16> {
    let mut variables: Vec<(OsString, OsString)> =
        std::env::vars_os().filter(|(name, _)| !name.eq_ignore_ascii_case(HOME_ENV)).collect();
    variables.push((HOME_ENV.into(), home.into()));
    variables.sort_by_cached_key(|(name, _)| name.to_ascii_uppercase());
    let mut block = Vec::new();
    for (name, value) in variables {
        block.extend(name.encode_wide().chain([u16::from(b'=')]).chain(value.encode_wide()).chain([0]));
    }
    block.push(0);
    block
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_owner_can_connect_and_a_second_first_instance_is_refused() {
        let name = endpoint(Path::new(""), &format!("test-{}", std::process::id()));
        assert_eq!(connect(&name).await.unwrap_err().kind(), io::ErrorKind::NotFound);
        let mut listener = Listener::bind(Path::new(""), name.clone()).unwrap();
        assert!(Listener::bind(Path::new(""), name.clone()).is_err());
        let (server, client) = tokio::join!(listener.accept(), connect(&name));
        server.unwrap();
        client.unwrap();
        connect(&name).await.unwrap();
    }

    #[test]
    fn the_environment_carries_the_home() {
        let block = String::from_utf16(&environment_block(Path::new(r"C:\data"))).unwrap();
        assert!(block.contains("FRAMEPORT_HOME=C:\\data\0"));
        assert!(block.ends_with("\0\0"));
    }
}
