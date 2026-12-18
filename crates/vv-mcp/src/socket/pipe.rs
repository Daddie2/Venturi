//! Named pipes for attach mode. Their namespace is shared by every user of
//! the machine, so the server lets only its own user open the pipe, and a
//! client talks only to a pipe that its own user serves.
use std::fs::File;
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::ptr::null_mut;

use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};
use windows_sys::Win32::Foundation::{HANDLE, LocalFree};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{
    EqualSid, GetTokenInformation, PSECURITY_DESCRIPTOR, PSID, SECURITY_ATTRIBUTES, TOKEN_QUERY,
    TOKEN_USER, TokenUser,
};
use windows_sys::Win32::System::Pipes::GetNamedPipeServerProcessId;
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
};

/// Keeps one instance waiting for the next client.
pub(super) struct Listener {
    path: PathBuf,
    next: NamedPipeServer,
}

pub(super) fn listen(path: &Path) -> io::Result<Listener> {
    Ok(Listener {
        path: path.to_owned(),
        // First instance: fails if someone already took the name.
        next: server(path, true)?,
    })
}

impl Listener {
    pub(super) async fn accept(&mut self) -> io::Result<NamedPipeServer> {
        let connected = self.next.connect().await;
        // A failed instance is replaced too: it cannot be connected again.
        let following = server(&self.path, false)?;
        let client = std::mem::replace(&mut self.next, following);
        connected.map(|()| client)
    }
}

fn server(path: &Path, first: bool) -> io::Result<NamedPipeServer> {
    let descriptor = UserOnly::new()?;
    let mut attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor.0,
        bInheritHandle: 0,
    };
    // SAFETY: valid attributes, read only during the call. Remote clients are
    // rejected by default.
    unsafe {
        ServerOptions::new()
            .first_pipe_instance(first)
            .create_with_security_attributes_raw(path, (&raw mut attributes).cast())
    }
}

/// Opens the pipe, refusing one served by another user.
pub(super) fn connect(path: &Path) -> io::Result<File> {
    let pipe = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)?;
    let mut pid = 0;
    // SAFETY: a live pipe handle and a local out-parameter.
    if unsafe { GetNamedPipeServerProcessId(pipe.as_raw_handle(), &mut pid) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a plain query; a non-null result is a handle we own.
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if process.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: just opened above.
    let process = unsafe { OwnedHandle::from_raw_handle(process) };
    if !UserSid::of(process.as_raw_handle())?.same_as(&UserSid::current()?) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "the pipe is served by another user",
        ));
    }
    Ok(pipe)
}

/// A security descriptor that grants this user, and nobody else, full access.
struct UserOnly(PSECURITY_DESCRIPTOR);

impl UserOnly {
    fn new() -> io::Result<Self> {
        let sddl: Vec<u16> = format!("D:P(A;;GA;;;{})", UserSid::current()?.string()?)
            .encode_utf16()
            .chain([0])
            .collect();
        let mut descriptor = null_mut();
        // SAFETY: a NUL-terminated SDDL string and a local out-parameter.
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(descriptor))
    }
}

impl Drop for UserOnly {
    fn drop(&mut self) {
        // SAFETY: allocated by ConvertStringSecurityDescriptorToSecurityDescriptorW.
        unsafe { LocalFree(self.0) };
    }
}

/// The user a process runs as: its TOKEN_USER, in u64s for the pointer alignment.
struct UserSid(Vec<u64>);

impl UserSid {
    fn current() -> io::Result<Self> {
        // SAFETY: a pseudo-handle, always valid.
        Self::of(unsafe { GetCurrentProcess() })
    }

    fn of(process: HANDLE) -> io::Result<Self> {
        let mut token = null_mut();
        // SAFETY: a live process handle and a local out-parameter.
        if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: just opened above.
        let token = unsafe { OwnedHandle::from_raw_handle(token) };
        let mut len = 0;
        // SAFETY: a size query: fails, filling in `len`.
        unsafe { GetTokenInformation(token.as_raw_handle(), TokenUser, null_mut(), 0, &mut len) };
        let mut buffer = vec![0u64; (len as usize).div_ceil(size_of::<u64>())];
        // SAFETY: a buffer of at least `len` bytes.
        let ok = unsafe {
            GetTokenInformation(
                token.as_raw_handle(),
                TokenUser,
                buffer.as_mut_ptr().cast(),
                len,
                &mut len,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(buffer))
    }

    fn sid(&self) -> PSID {
        // SAFETY: the buffer holds a TOKEN_USER, aligned, whose SID points into it.
        unsafe { (*self.0.as_ptr().cast::<TOKEN_USER>()).User.Sid }
    }

    fn same_as(&self, other: &Self) -> bool {
        // SAFETY: two valid SIDs.
        unsafe { EqualSid(self.sid(), other.sid()) != 0 }
    }

    fn string(&self) -> io::Result<String> {
        let mut text = null_mut();
        // SAFETY: a valid SID and a local out-parameter.
        if unsafe { ConvertSidToStringSidW(self.sid(), &mut text) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: a NUL-terminated string the call allocated, freed once read.
        unsafe {
            let len = (0..).take_while(|&i| *text.add(i) != 0).count();
            let sid = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
            LocalFree(text.cast());
            Ok(sid)
        }
    }
}
