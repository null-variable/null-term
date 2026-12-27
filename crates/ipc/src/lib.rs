//! Local sockets between the mux and its clients: Unix domain sockets, or named pipes on Windows.

mod client;
mod mcp;

pub use client::Client;
/// `&Stream` reads and writes, so a reader and a writer thread can share one in an `Arc`.
pub use interprocess::local_socket::Stream;
use interprocess::local_socket::{
    GenericFilePath, Listener as SocketListener, ListenerOptions, Name, prelude::*,
};
pub use mcp::open_mcp;
#[cfg(unix)]
use std::os::fd::OwnedFd;
use std::{
    fs::{self, File, TryLockError},
    io,
    path::{Path, PathBuf},
};

pub const SOCKET_ENV: &str = "NULL_TERM_SOCKET";
/// The pane that a program runs in, and what proves it to the mux.
pub const PANE_ENV: &str = "NULL_TERM_PANE_ID";
pub const TOKEN_ENV: &str = "NULL_TERM_PANE_TOKEN";

/// `NULL_TERM_SOCKET`, or `mux.sock` in the per-user state directory.
pub fn socket_path() -> io::Result<PathBuf> {
    if let Some(path) = std::env::var_os(SOCKET_ENV) {
        return Ok(path.into());
    }
    let dir = if cfg!(windows) {
        std::env::var_os("LOCALAPPDATA").map(|dir| PathBuf::from(dir).join("null-term"))
    } else {
        std::env::home_dir().map(|home| home.join(".local/state/null-term"))
    };
    dir.map(|dir| dir.join("mux.sock"))
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no home directory"))
}

pub struct Listener {
    socket: SocketListener,
    /// Held for the life of the listener so that only one mux owns the path.
    _lock: File,
}

impl Listener {
    /// Fails with `AddrInUse` when another process is listening on `path`.
    pub fn bind(path: &Path) -> io::Result<Self> {
        if let Some(dir) = path.parent() {
            create_private_dir(dir)?;
        }
        let lock = File::create(path.with_extension("lock"))?;
        lock.try_lock().map_err(|error| match error {
            TryLockError::WouldBlock => io::ErrorKind::AddrInUse.into(),
            TryLockError::Error(error) => error,
        })?;
        Self::listen(path, lock)
    }

    fn listen(path: &Path, lock: File) -> io::Result<Self> {
        // With the lock held, a leftover socket file can only belong to a dead mux.
        #[cfg(unix)]
        if let Err(error) = fs::remove_file(path)
            && error.kind() != io::ErrorKind::NotFound
        {
            return Err(error);
        }
        let socket = ListenerOptions::new().name(name(path)?).create_sync()?;
        #[cfg(unix)]
        fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
        Ok(Self {
            socket,
            _lock: lock,
        })
    }

    /// Another descriptor of the lock, for `rebind`.
    #[cfg(unix)]
    pub fn lock(&self) -> io::Result<OwnedFd> {
        Ok(self._lock.try_clone()?.into())
    }

    /// Works like `bind`, with the lock that this process had before an `exec`.
    /// The socket is a new one, as macOS disconnects sockets that are only in the queue of another
    /// socket whose sender has closed.
    #[cfg(unix)]
    pub fn rebind(path: &Path, lock: OwnedFd) -> io::Result<Self> {
        Self::listen(path, lock.into())
    }

    pub fn accept(&self) -> io::Result<Stream> {
        self.socket.accept()
    }
}

pub fn connect(path: &Path) -> io::Result<Stream> {
    Stream::connect(name(path)?)
}

fn name(path: &Path) -> io::Result<Name<'static>> {
    let path = if cfg!(windows) {
        let flat = path.to_string_lossy().replace(['\\', '/', ':'], "-");
        PathBuf::from(format!(r"\\.\pipe\{flat}"))
    } else {
        path.to_path_buf()
    };
    path.to_fs_name::<GenericFilePath>()
}

fn create_private_dir(dir: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(dir)
}
