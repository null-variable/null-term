//! Files on other computers, over SFTP or FTP.
//!
//! For SFTP, the `ssh` of the system makes the connection, so the user's settings, keys, agent,
//! jump hosts and known hosts all count the same as in a terminal.

mod ftp;

pub use ftp::FtpLogin;

use anyhow::{Context, Result, anyhow, bail, ensure};
use futures::{StreamExt, stream};
use russh_sftp::client::{Config, SftpSession, fs::Metadata};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    fs,
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    process::{Child, Command},
    time::timeout,
};
use tokio_util::sync::CancellationToken;

/// How long the user may take to answer what `ssh` asks.
const CONNECT_LIMIT: u64 = 120;
const REPLY_LIMIT: u64 = 30;
const COPY_BUFFER: usize = 256 * 1024;
/// Links whose targets are looked up at the same time.
const LOOKUPS: usize = 32;
const KEPT_ERROR_BYTES: usize = 4096;
/// Read and write for the owner only, until the file is complete.
const PRIVATE: u32 = 0o600;

/// A connection to a host. Dropping it ends the connection.
pub enum Remote {
    Sftp(Box<Sftp>),
    Ftp(Box<ftp::Ftp>),
}

pub struct Sftp {
    sftp: SftpSession,
    _ssh: Child,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Listing {
    /// The full path of the directory.
    pub path: String,
    /// Directories first.
    pub files: Vec<RemoteFile>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RemoteFile {
    pub name: String,
    /// Of what a link leads to.
    pub is_dir: bool,
    pub is_link: bool,
    pub size: u64,
    /// In seconds since 1970.
    pub modified: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Outcome {
    Done,
    /// There is a file with that name, and it was not to be replaced.
    Exists,
    Cancelled,
}

impl Remote {
    /// Runs `argv`, which has to speak SFTP on its standard input and output.
    pub async fn connect(argv: &[String], env: &[(String, String)]) -> Result<Self> {
        Ok(Self::Sftp(Box::new(Sftp::connect(argv, env).await?)))
    }

    pub async fn connect_ftp(login: FtpLogin) -> Result<Self> {
        Ok(Self::Ftp(Box::new(ftp::Ftp::connect(login).await?)))
    }

    /// Lists a directory. Paths that are not absolute start at the home directory.
    pub async fn list(&self, path: &str) -> Result<Listing> {
        let mut listing = match self {
            Self::Sftp(sftp) => sftp.list(path).await?,
            Self::Ftp(ftp) => ftp.list(path).await?,
        };
        listing
            .files
            .sort_by_cached_key(|file| (!file.is_dir, file.name.to_lowercase()));
        Ok(listing)
    }

    pub async fn create_dir(&self, path: &str) -> Result<()> {
        match self {
            Self::Sftp(sftp) => sftp.create_dir(path).await,
            Self::Ftp(ftp) => ftp.create_dir(path).await,
        }
    }

    /// Fails if there is something at `to`.
    pub async fn rename(&self, from: &str, to: &str) -> Result<()> {
        match self {
            Self::Sftp(sftp) => sftp.rename(from, to).await,
            Self::Ftp(ftp) => ftp.rename(from, to).await,
        }
    }

    /// Removes a file, a link or an empty directory.
    pub async fn remove(&self, path: &str) -> Result<()> {
        match self {
            Self::Sftp(sftp) => sftp.remove(path).await,
            Self::Ftp(ftp) => ftp.remove(path).await,
        }
    }

    /// Copies a file to this computer. `progress` gets the bytes so far and those in total. The
    /// file only appears at `to` once it is complete.
    pub async fn download(
        &self,
        from: &str,
        to: &Path,
        replace: bool,
        cancel: &CancellationToken,
        progress: impl Fn(u64, u64) + Send + Sync,
    ) -> Result<Outcome> {
        match self {
            Self::Sftp(sftp) => sftp.download(from, to, replace, cancel, progress).await,
            Self::Ftp(ftp) => ftp.download(from, to, replace, cancel, progress).await,
        }
    }

    /// Copies a file to the host. The other rules are those of `download`.
    pub async fn upload(
        &self,
        from: &Path,
        to: &str,
        replace: bool,
        cancel: &CancellationToken,
        progress: impl Fn(u64, u64) + Send + Sync,
    ) -> Result<Outcome> {
        match self {
            Self::Sftp(sftp) => sftp.upload(from, to, replace, cancel, progress).await,
            Self::Ftp(ftp) => ftp.upload(from, to, replace, cancel, progress).await,
        }
    }
}

impl Sftp {
    async fn connect(argv: &[String], env: &[(String, String)]) -> Result<Self> {
        let (program, args) = argv.split_first().context("no program to connect with")?;
        let mut command = Command::new(program);
        command
            .args(args)
            .envs(env.iter().map(|(name, value)| (name, value)))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        let mut ssh = command
            .spawn()
            .with_context(|| format!("could not run {program}"))?;
        let input = ssh.stdin.take().context("no input")?;
        let output = ssh.stdout.take().context("no output")?;
        let errors = ssh.stderr.take().context("no error output")?;
        let said = Arc::new(Mutex::new(Vec::new()));
        // Read to the end, as `ssh` would wait once the pipe is full.
        let listening = tokio::spawn(keep_end(errors, said.clone()));

        let config = Config {
            request_timeout_secs: CONNECT_LIMIT,
            ..Config::default()
        };
        let start = SftpSession::new_with_config(tokio::io::join(output, input), config);
        let started = tokio::select! {
            started = start => started.map_err(anyhow::Error::from),
            _ = ssh.wait() => Err(anyhow!("the connection ended")),
        };
        match started {
            Ok(sftp) => {
                sftp.set_timeout(REPLY_LIMIT);
                Ok(Self { sftp, _ssh: ssh })
            }
            Err(error) => {
                let _ = ssh.start_kill();
                // Programs that `ssh` started can keep the pipe open.
                let _ = timeout(Duration::from_secs(1), listening).await;
                let said = String::from_utf8_lossy(&said.lock().unwrap()).into_owned();
                let reason = said.lines().map(str::trim).rfind(|line| !line.is_empty());
                Err(reason.map_or(error, |reason| anyhow!("{reason}")))
            }
        }
    }

    async fn list(&self, path: &str) -> Result<Listing> {
        let path = self.sftp.canonicalize(from_home(path)).await?;
        let entries = self.sftp.read_dir(path.as_str()).await?;
        let lookups = entries
            // A name that leads elsewhere can only come from a hostile server.
            .filter(|entry| is_plain_name(&entry.file_name()))
            .map(|entry| async move {
                let own = entry.metadata();
                let is_link = own.is_symlink();
                // A link that leads nowhere is shown as itself.
                let data = match is_link {
                    true => self.sftp.metadata(entry.path()).await.unwrap_or(own),
                    false => own,
                };
                RemoteFile {
                    name: entry.file_name(),
                    is_dir: data.is_dir(),
                    is_link,
                    size: data.size.unwrap_or(0),
                    modified: data.mtime,
                }
            });
        let files = stream::iter(lookups).buffered(LOOKUPS).collect().await;
        Ok(Listing { path, files })
    }

    async fn create_dir(&self, path: &str) -> Result<()> {
        Ok(self.sftp.create_dir(path).await?)
    }

    async fn rename(&self, from: &str, to: &str) -> Result<()> {
        // Not every server refuses by itself.
        ensure!(!self.is_there(to).await?, "{to} already exists");
        Ok(self.sftp.rename(from, to).await?)
    }

    async fn remove(&self, path: &str) -> Result<()> {
        // A link to a directory is not one itself.
        if self.sftp.symlink_metadata(path).await?.is_dir() {
            return Ok(self.sftp.remove_dir(path).await?);
        }
        Ok(self.sftp.remove_file(path).await?)
    }

    async fn download(
        &self,
        from: &str,
        to: &Path,
        replace: bool,
        cancel: &CancellationToken,
        progress: impl Fn(u64, u64) + Send + Sync,
    ) -> Result<Outcome> {
        let data = self.sftp.metadata(from).await?;
        ensure!(!data.is_dir(), "{from} is a directory");
        let total = data.size.unwrap_or(0);
        if !replace && fs::symlink_metadata(to).await.is_ok() {
            return Ok(Outcome::Exists);
        }
        let part = local_part(to)?;
        let copy = async {
            let mut source = self.sftp.open(from).await?;
            let mut target = create_part(&part).await?;
            let Some(copied) = copy(&mut source, &mut target, cancel, |done| {
                progress(done, total);
            })
            .await?
            else {
                return Ok(Outcome::Cancelled);
            };
            ensure!(copied >= total, "the host sent only a part of the file");
            keep_part(&part, target, to, data.permissions.unwrap_or(PRIVATE)).await?;
            Ok(Outcome::Done)
        };
        let result = copy.await;
        if !matches!(result, Ok(Outcome::Done)) {
            let _ = fs::remove_file(&part).await;
        }
        result
    }

    async fn upload(
        &self,
        from: &Path,
        to: &str,
        replace: bool,
        cancel: &CancellationToken,
        progress: impl Fn(u64, u64) + Send + Sync,
    ) -> Result<Outcome> {
        let mut source = fs::File::open(from).await?;
        let data = source.metadata().await?;
        ensure!(data.is_file(), "{} is not a file", from.display());
        let total = data.len();
        let exists = self.is_there(to).await?;
        if exists && !replace {
            return Ok(Outcome::Exists);
        }
        // What a link leads to is replaced, and not the link.
        let to = match exists {
            true => self.sftp.canonicalize(to).await?,
            false => to.to_owned(),
        };
        let old = match exists {
            true => Some(self.sftp.metadata(to.as_str()).await?),
            false => None,
        };
        ensure!(
            !old.as_ref().is_some_and(Metadata::is_dir),
            "{to} is a directory"
        );
        let part = remote_part(&to)?;
        let copy = async {
            let _ = self.sftp.remove_file(part.as_str()).await;
            let mut target = self.sftp.create(part.as_str()).await?;
            let mode = |mode| Metadata {
                permissions: Some(mode),
                ..Metadata::empty()
            };
            let usual = target.metadata().await?.permissions;
            target.set_metadata(mode(PRIVATE)).await?;
            let Some(copied) = copy(&mut source, &mut target, cancel, |done| {
                progress(done, total);
            })
            .await?
            else {
                return Ok(Outcome::Cancelled);
            };
            target.sync_all().await?;
            let wanted = old.as_ref().map_or(usual, |old| old.permissions);
            if let Some(wanted) = wanted {
                target.set_metadata(mode(wanted & 0o777)).await?;
            }
            let written = target.metadata().await?.size;
            ensure!(
                written.is_none_or(|written| written == copied),
                "the host kept only a part of the file"
            );
            target.close().await?;
            if !exists {
                self.rename(&part, &to).await?;
            } else if !self.sftp.posix_rename(part.as_str(), to.as_str()).await? {
                // The server cannot do it in one step.
                self.sftp.remove_file(to.as_str()).await?;
                self.sftp.rename(part.as_str(), to.as_str()).await?;
            }
            Ok(Outcome::Done)
        };
        let result = copy.await;
        if !matches!(result, Ok(Outcome::Done))
            && self.is_there(&to).await.unwrap_or(!exists) == exists
        {
            let _ = self.sftp.remove_file(part.as_str()).await;
        }
        result
    }

    /// Also for a link that leads nowhere.
    async fn is_there(&self, path: &str) -> Result<bool> {
        use russh_sftp::{client::error::Error, protocol::StatusCode};
        match self.sftp.symlink_metadata(path).await {
            Ok(_) => Ok(true),
            Err(Error::Status(status)) if status.status_code == StatusCode::NoSuchFile => Ok(false),
            Err(error) => Err(error.into()),
        }
    }
}

/// Connections start in the home directory, but do not know `~`.
fn from_home(path: &str) -> &str {
    let path = match path.strip_prefix("~/") {
        Some(rest) => rest.trim_start_matches('/'),
        None if path == "~" => "",
        None => path,
    };
    if path.is_empty() { "." } else { path }
}

fn is_plain_name(name: &str) -> bool {
    let is_separator = |char| matches!(char, '/' | '\0') || cfg!(windows) && char == '\\';
    !matches!(name, "" | "." | "..") && !name.contains(is_separator)
}

/// Next to the file, so that it can take its place in one step.
fn local_part(to: &Path) -> Result<PathBuf> {
    let name = to.file_name().context("the file needs a name")?;
    let name = format!(".{}.null-term-part", name.to_string_lossy());
    Ok(to.with_file_name(name))
}

async fn create_part(part: &Path) -> Result<fs::File> {
    let _ = fs::remove_file(part).await;
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(PRIVATE);
    Ok(options.open(part).await?)
}

/// Puts the complete file in its place. `mode` is for one that was not there before.
#[cfg_attr(not(unix), allow(unused_variables))]
async fn keep_part(part: &Path, file: fs::File, to: &Path, mode: u32) -> Result<()> {
    file.sync_all().await?;
    drop(file);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = match fs::metadata(to).await {
            Ok(old) => old.permissions().mode() & 0o777,
            // Never more than the user's own files usually get.
            Err(_) => mode & 0o755,
        };
        fs::set_permissions(part, std::fs::Permissions::from_mode(mode)).await?;
    }
    Ok(fs::rename(part, to).await?)
}

fn remote_part(to: &str) -> Result<String> {
    let (dir, name) = to.rsplit_once('/').context("the path is not absolute")?;
    if !is_plain_name(name) {
        bail!("the file needs a name");
    }
    Ok(format!("{dir}/.{name}.null-term-part"))
}

/// Returns how much it copied, or `None` if that was cancelled.
async fn copy(
    from: &mut (impl AsyncRead + Unpin),
    to: &mut (impl AsyncWrite + Unpin),
    cancel: &CancellationToken,
    progress: impl Fn(u64),
) -> Result<Option<u64>> {
    let mut buffer = vec![0; COPY_BUFFER];
    let mut done = 0;
    let copying = async {
        loop {
            let count = from.read(&mut buffer).await?;
            if count == 0 {
                to.flush().await?;
                return Ok(done);
            }
            to.write_all(&buffer[..count]).await?;
            done += count as u64;
            progress(done);
        }
    };
    tokio::select! {
        biased;
        () = cancel.cancelled() => Ok(None),
        copied = copying => copied.map(Some),
    }
}

async fn keep_end(mut from: impl AsyncRead + Unpin, kept: Arc<Mutex<Vec<u8>>>) {
    let mut buffer = [0; 1024];
    while let Ok(count @ 1..) = from.read(&mut buffer).await {
        let mut kept = kept.lock().unwrap();
        kept.extend_from_slice(&buffer[..count]);
        let extra = kept.len().saturating_sub(KEPT_ERROR_BYTES);
        kept.drain(..extra);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_from_the_host_stay_in_their_directory() {
        for name in ["", ".", "..", "../x", "/etc/passwd", "a/b", "a\0b"] {
            assert!(!is_plain_name(name), "{name:?}");
        }
        for name in ["a", ".env", "..a", "한글 파일"] {
            assert!(is_plain_name(name), "{name:?}");
        }
    }

    #[test]
    fn paths_start_at_the_home_directory() {
        let paths = ["", "~", "~/", "~/a/b", "/srv", "~other"].map(from_home);
        assert_eq!(paths, [".", ".", ".", "a/b", "/srv", "~other"]);
    }
}
