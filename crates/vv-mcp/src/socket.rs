//! Attach mode: the editor serves MCP on a local socket (a named pipe on
//! Windows), and `vv-app mcp --attach` pipes a client's stdio to it. Only the
//! user can open the socket; there is no network port.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::McpHandle;

#[cfg(windows)]
mod pipe;

/// Where the editors put their sockets, one per process.
#[cfg(not(windows))]
pub fn socket_dir() -> PathBuf {
    match std::env::var_os("XDG_RUNTIME_DIR").filter(|d| !d.is_empty()) {
        Some(runtime) => PathBuf::from(runtime).join("venturi"),
        None => std::env::temp_dir().join(format!(
            "venturi-{}",
            std::env::var("USER").unwrap_or_default()
        )),
    }
}

/// Pipes share one namespace per machine: `pipe::connect` tells this user's apart.
#[cfg(windows)]
pub fn socket_dir() -> PathBuf {
    PathBuf::from(r"\\.\pipe\")
}

#[cfg(unix)]
const AFFIXES: (&str, &str) = ("mcp-", ".sock");
#[cfg(windows)]
const AFFIXES: (&str, &str) = ("venturi-mcp-", "");

#[cfg(any(unix, windows))]
fn socket_name(pid: u32) -> String {
    format!("{}{pid}{}", AFFIXES.0, AFFIXES.1)
}

#[cfg(any(unix, windows))]
fn pid_of(path: &Path) -> Option<u32> {
    path.file_name()?
        .to_str()?
        .strip_prefix(AFFIXES.0)?
        .strip_suffix(AFFIXES.1)?
        .parse()
        .ok()
}

/// The sockets in `dir` with an editor behind them, by pid. The others are
/// left over by crashed editors and get removed.
#[cfg(any(unix, windows))]
pub fn live_sockets(dir: &Path) -> Vec<(u32, PathBuf)> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut live: Vec<(u32, PathBuf)> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter_map(|path| Some((pid_of(&path)?, path)))
        .filter(|(_, path)| {
            let alive = connect(path).is_ok();
            #[cfg(unix)]
            if !alive {
                let _ = std::fs::remove_file(path);
            }
            alive
        })
        .collect();
    live.sort();
    live
}

#[cfg(unix)]
type Listener = tokio::net::UnixListener;
#[cfg(windows)]
type Listener = pipe::Listener;

#[cfg(unix)]
fn listen(path: &Path) -> std::io::Result<Listener> {
    let _ = std::fs::remove_file(path);
    let listener = tokio::net::UnixListener::bind(path)?;
    restrict(path, 0o600)?;
    Ok(listener)
}

#[cfg(windows)]
fn listen(path: &Path) -> std::io::Result<Listener> {
    pipe::listen(path)
}

#[cfg(unix)]
async fn next_client(listener: &mut Listener) -> std::io::Result<tokio::net::UnixStream> {
    listener.accept().await.map(|(stream, _)| stream)
}

#[cfg(windows)]
async fn next_client(
    listener: &mut Listener,
) -> std::io::Result<tokio::net::windows::named_pipe::NamedPipeServer> {
    listener.accept().await
}

#[cfg(unix)]
type Connection = std::os::unix::net::UnixStream;
#[cfg(windows)]
type Connection = std::fs::File;

#[cfg(unix)]
fn connect(path: &Path) -> std::io::Result<Connection> {
    Connection::connect(path)
}

#[cfg(windows)]
fn connect(path: &Path) -> std::io::Result<Connection> {
    pipe::connect(path)
}

/// The client closed its input: let the editor see the end of the session.
#[cfg(unix)]
fn end_input(connection: &Connection) {
    let _ = connection.shutdown(std::net::Shutdown::Write);
}

/// A pipe has no half-close, and the client is gone: ending the process closes it.
#[cfg(windows)]
fn end_input(_: &Connection) {
    std::process::exit(0);
}

/// MCP served on a socket until dropped; every connection is a client
/// session feeding the same `McpHandle`.
pub struct SocketServer {
    path: PathBuf,
    clients: Arc<AtomicUsize>,
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl SocketServer {
    /// Serves on `socket_dir()`, named after this process.
    #[cfg(any(unix, windows))]
    pub fn start(handle: McpHandle) -> std::io::Result<Self> {
        let dir = socket_dir();
        #[cfg(unix)]
        {
            std::fs::create_dir_all(&dir)?;
            restrict(&dir, 0o700)?;
            live_sockets(&dir);
        }
        Self::start_at(handle, dir.join(socket_name(std::process::id())))
    }

    #[cfg(any(unix, windows))]
    pub fn start_at(handle: McpHandle, path: PathBuf) -> std::io::Result<Self> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let listener = {
            let _context = runtime.enter();
            listen(&path)?
        };
        let clients = Arc::new(AtomicUsize::new(0));
        let (shutdown, stop) = tokio::sync::oneshot::channel();
        let thread = std::thread::spawn({
            let clients = clients.clone();
            move || runtime.block_on(accept(listener, handle, clients, stop))
        });
        Ok(Self {
            path,
            clients,
            shutdown: Some(shutdown),
            thread: Some(thread),
        })
    }

    #[cfg(not(any(unix, windows)))]
    pub fn start(_handle: McpHandle) -> std::io::Result<Self> {
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "attaching to the editor is not supported on this system yet",
        ))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// MCP clients connected right now.
    pub fn clients(&self) -> usize {
        self.clients.load(Ordering::Relaxed)
    }
}

impl Drop for SocketServer {
    fn drop(&mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        #[cfg(unix)]
        let _ = std::fs::remove_file(&self.path);
    }
}

#[cfg(unix)]
fn restrict(path: &Path, mode: u32) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
}

#[cfg(any(unix, windows))]
async fn accept(
    mut listener: Listener,
    handle: McpHandle,
    clients: Arc<AtomicUsize>,
    mut stop: tokio::sync::oneshot::Receiver<()>,
) {
    use rmcp::ServiceExt;
    loop {
        let stream = tokio::select! {
            _ = &mut stop => return,
            accepted = next_client(&mut listener) => match accepted {
                Ok(stream) => stream,
                Err(_) => continue,
            },
        };
        let server = crate::VenturiServer::new(handle.clone());
        let (clients, handle) = (clients.clone(), handle.clone());
        clients.fetch_add(1, Ordering::Relaxed);
        handle.notify();
        tokio::spawn(async move {
            if let Ok(service) = server.serve(stream).await {
                let _ = service.waiting().await;
            }
            clients.fetch_sub(1, Ordering::Relaxed);
            handle.notify();
        });
    }
}

/// `vv-app mcp --attach [--pid N]`: connects stdin/stdout to the socket of
/// a running editor, until either side closes.
#[cfg(any(unix, windows))]
pub fn bridge_stdio(pid: Option<u32>) -> std::io::Result<()> {
    use std::io::{Error, ErrorKind};
    let live = live_sockets(&socket_dir());
    let path = match (pid, live.as_slice()) {
        (Some(pid), _) => live
            .iter()
            .find(|(p, _)| *p == pid)
            .map(|(_, path)| path.clone())
            .ok_or_else(|| {
                Error::new(
                    ErrorKind::NotFound,
                    format!("no Venturi window with pid {pid} is serving MCP"),
                )
            })?,
        (None, [(_, path)]) => path.clone(),
        (None, []) => {
            return Err(Error::new(
                ErrorKind::NotFound,
                "no Venturi window is serving MCP: enable it in Settings > Integrations, \
                 or start Venturi with --mcp",
            ));
        }
        (None, several) => {
            let pids: Vec<String> = several.iter().map(|(pid, _)| pid.to_string()).collect();
            return Err(Error::new(
                ErrorKind::InvalidInput,
                format!(
                    "several Venturi windows serve MCP (pids {}): choose one with --pid",
                    pids.join(", ")
                ),
            ));
        }
    };
    let connection = connect(&path)?;
    let mut to_socket = connection.try_clone()?;
    std::thread::spawn(move || {
        let _ = pump(&mut std::io::stdin().lock(), &mut to_socket);
        end_input(&to_socket);
    });
    let mut from_socket = connection;
    pump(&mut from_socket, &mut std::io::stdout().lock())
}

/// Forwards each read as soon as it arrives. Not `io::copy`: between two
/// file descriptors it may use `splice`, which held the replies back when
/// stdout was a pipe to `podman exec`.
#[cfg(any(unix, windows))]
fn pump(from: &mut impl std::io::Read, to: &mut impl std::io::Write) -> std::io::Result<()> {
    let mut buffer = [0u8; 64 * 1024];
    loop {
        match from.read(&mut buffer) {
            Ok(0) => return Ok(()),
            Ok(n) => {
                to.write_all(&buffer[..n])?;
                to.flush()?;
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
}

#[cfg(not(any(unix, windows)))]
pub fn bridge_stdio(_pid: Option<u32>) -> std::io::Result<()> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "attaching to the editor is not supported on this system yet",
    ))
}

#[cfg(all(test, any(unix, windows)))]
#[path = "tests/socket.rs"]
mod tests;
