#[cfg(unix)]
use super::divert_fd;
#[cfg(unix)]
use std::fs::File;
#[cfg(unix)]
use std::io::Read;
use std::io::Write;
#[cfg(unix)]
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

#[cfg(unix)]
fn pipe() -> (File, File) {
    let mut fds = [0; 2];
    assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
    assert_eq!(
        unsafe { libc::fcntl(fds[0], libc::F_SETFL, libc::O_NONBLOCK) },
        0
    );
    unsafe { (File::from_raw_fd(fds[0]), File::from_raw_fd(fds[1])) }
}

#[cfg(unix)]
fn read_available(mut reader: File) -> Vec<u8> {
    let mut buf = [0; 64];
    let n = reader.read(&mut buf).unwrap_or(0);
    buf[..n].to_vec()
}

#[cfg(unix)]
#[test]
fn stray_stdout_writes_go_to_stderr_and_the_saved_fd_reaches_the_protocol() {
    let (protocol_rx, stdout_tx) = pipe();
    let (stderr_rx, stderr_tx) = pipe();
    let stdout_fd: OwnedFd = stdout_tx.into();
    let stderr_fd: OwnedFd = stderr_tx.into();

    let mut saved = divert_fd(stdout_fd.as_raw_fd(), stderr_fd.as_raw_fd()).unwrap();

    let mut stray = File::from(stdout_fd);
    stray.write_all(b"plugin noise").unwrap();
    saved.write_all(b"{\"jsonrpc\"}").unwrap();

    assert_eq!(read_available(stderr_rx), b"plugin noise");
    assert_eq!(read_available(protocol_rx), b"{\"jsonrpc\"}");
}

#[cfg(unix)]
#[test]
fn the_saved_fd_is_close_on_exec() {
    let (_rx, stdout_tx) = pipe();
    let (_rx2, stderr_tx) = pipe();
    let saved = divert_fd(stdout_tx.as_raw_fd(), stderr_tx.as_raw_fd()).unwrap();
    let flags = unsafe { libc::fcntl(saved.as_raw_fd(), libc::F_GETFD) };
    assert_ne!(flags & libc::FD_CLOEXEC, 0);
}

// Std handles belong to the whole process: the test runs in a child of its own.
#[cfg(windows)]
#[test]
fn stray_stdout_writes_go_to_stderr_and_the_protocol_keeps_stdout() {
    const CHILD: &str = "VV_STDOUT_GUARD_CHILD";
    const PROTOCOL: &[u8] = b"{\"jsonrpc\"}";
    if std::env::var_os(CHILD).is_some() {
        let mut protocol = super::protect_stdout().unwrap();
        std::io::stdout().write_all(b"plugin noise\n").unwrap();
        protocol.write_all(PROTOCOL).unwrap();
        std::process::exit(0);
    }
    let name =
        "stdout_guard::tests::stray_stdout_writes_go_to_stderr_and_the_protocol_keeps_stdout";
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name, "--test-threads=1"])
        .env(CHILD, "1")
        .output()
        .unwrap();
    let (stdout, stderr) = (
        String::from_utf8_lossy(&child.stdout),
        String::from_utf8_lossy(&child.stderr),
    );
    assert!(
        child.status.success(),
        "{:?}\n{stdout}\n{stderr}",
        child.status
    );
    // Before the test runs, the harness prints its header on stdout.
    assert!(child.stdout.ends_with(PROTOCOL), "{stdout}");
    assert!(!stdout.contains("plugin noise"), "{stdout}");
    assert!(stderr.contains("plugin noise"), "{stderr}");
}
