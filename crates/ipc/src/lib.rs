//! Local sockets between the mux and its clients: Unix domain sockets, or named pipes on Windows.

mod client;

pub use client::Client;
/// `&Stream` reads and writes, so a reader and a writer thread can share one in an `Arc`.
pub use interprocess::local_socket::Stream;
use interprocess::local_socket::{
    GenericFilePath, Listener as SocketListener, ListenerOptions, Name, prelude::*,
};
#[cfg(unix)]
use rustix::io::{FdFlags, fcntl_setfd};
#[cfg(unix)]
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::{
    fs::{self, File, TryLockError},
    io,
    path::{Path, PathBuf},
};

pub const SOCKET_ENV: &str = "NULL_TERM_SOCKET";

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

    /// Sets whether the listener stays open across `exec`, for `adopt` to take the result.
    #[cfg(unix)]
    pub fn keep_open(&self, keep: bool) -> io::Result<[RawFd; 2]> {
        let SocketListener::UdSocket(socket) = &self.socket;
        let flags = if keep {
            FdFlags::empty()
        } else {
            FdFlags::CLOEXEC
        };
        let fds = [socket.as_fd(), self._lock.as_fd()];
        for fd in fds {
            fcntl_setfd(fd, flags)?;
        }
        Ok(fds.map(|fd| fd.as_raw_fd()))
    }

    /// Takes over what `keep_open` left open. Unlike with `bind`, dropping it leaves the socket
    /// file behind, which the next `bind` removes.
    ///
    /// # Safety
    ///
    /// `fds` must come from `keep_open` before an `exec`, and be used only once.
    #[cfg(unix)]
    pub unsafe fn adopt(fds: [RawFd; 2]) -> io::Result<Self> {
        // SAFETY: the caller guarantees that they are open and have no other owner.
        let [socket, lock] = fds.map(|fd| unsafe { OwnedFd::from_raw_fd(fd) });
        let listener = Self {
            socket: SocketListener::UdSocket(socket.into()),
            _lock: lock.into(),
        };
        listener.keep_open(false)?;
        Ok(listener)
    }

    pub fn accept(&self) -> io::Result<Stream> {
        self.socket.accept()
    }
}

fn connect(path: &Path) -> io::Result<Stream> {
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
