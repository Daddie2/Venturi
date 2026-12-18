//! Keeps the JSON-RPC stream on a private fd: whatever else writes to fd 1
//! (a plugin's printf, a stray println!) goes to stderr instead.

#[cfg(unix)]
pub use unix::{ProtocolOut, protect_stdout};

#[cfg(windows)]
pub use windows::{ProtocolOut, protect_stdout};

#[cfg(not(any(unix, windows)))]
pub use other::{ProtocolOut, protect_stdout};

#[cfg(unix)]
mod unix {
    use std::fs::File;
    use std::io;
    use std::os::fd::{FromRawFd, RawFd};

    pub type ProtocolOut = File;

    /// Moves the protocol onto a duplicate of `stdout` and points `stdout`
    /// at `stderr`. Must run before any plugin can load.
    pub(crate) fn divert_fd(stdout: RawFd, stderr: RawFd) -> io::Result<File> {
        // SAFETY: plain fd syscalls; the new fd is owned by the returned File.
        unsafe {
            let saved = libc::fcntl(stdout, libc::F_DUPFD_CLOEXEC, 3);
            if saved < 0 {
                return Err(io::Error::last_os_error());
            }
            let saved = File::from_raw_fd(saved);
            if libc::dup2(stderr, stdout) < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(saved)
        }
    }

    pub fn protect_stdout() -> io::Result<ProtocolOut> {
        divert_fd(libc::STDOUT_FILENO, libc::STDERR_FILENO)
    }
}

#[cfg(windows)]
mod windows {
    use std::fs::File;
    use std::io;
    use std::os::windows::io::AsHandle;

    use windows_sys::Win32::System::Console::{
        GetStdHandle, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE, SetStdHandle,
    };

    pub type ProtocolOut = File;

    /// Moves the protocol onto a duplicate of stdout and points stdout at
    /// stderr: the process handle (Rust, plugins with their own C runtime)
    /// and the shared C runtime's fd 1. Must run before any plugin can load.
    pub fn protect_stdout() -> io::Result<ProtocolOut> {
        let saved = io::stdout().as_handle().try_clone_to_owned()?;
        // SAFETY: plain handle and fd calls.
        unsafe {
            if SetStdHandle(STD_OUTPUT_HANDLE, GetStdHandle(STD_ERROR_HANDLE)) == 0 {
                return Err(io::Error::last_os_error());
            }
            // Fails without a C runtime stderr (a GUI process): nothing to divert then.
            libc::dup2(2, 1);
        }
        Ok(File::from(saved))
    }
}

#[cfg(not(any(unix, windows)))]
mod other {
    pub struct ProtocolOut;

    pub fn protect_stdout() -> std::io::Result<ProtocolOut> {
        Ok(ProtocolOut)
    }
}

#[cfg(all(test, unix))]
use unix::divert_fd;

#[cfg(all(test, any(unix, windows)))]
#[path = "tests/stdout_guard.rs"]
mod tests;
