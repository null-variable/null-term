//! Files on other computers, over SFTP, FTP or SCP.
//!
//! For SFTP, the `ssh` of the system makes the connection, so the user's settings, keys, agent,
//! jump hosts and known hosts all count the same as in a terminal.

mod ftp;
mod scp;

pub use ftp::FtpLogin;

use anyhow::{Context, Result, anyhow, bail, ensure};
use futures::{StreamExt, stream};
use russh_sftp::{
    client::{Config, SftpSession, fs::Metadata},
    protocol::OpenFlags,
};
use std::{
    io::SeekFrom,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, UNIX_EPOCH},
};
use tokio::{
    fs,
    io::{AsyncRead, AsyncReadExt, AsyncSeekExt, AsyncWrite, AsyncWriteExt},
    process::{Child, ChildStdin, ChildStdout, Command},
    task::JoinHandle,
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
/// How a shell ends when there is no such program.
const NOT_FOUND: i32 = 127;
/// Read and write for the owner only, until the file is complete.
const PRIVATE: u32 = 0o600;

/// A connection to a host. Dropping it ends the connection.
pub enum Remote {
    Sftp(Box<Sftp>),
    Ftp(Box<ftp::Ftp>),
    /// Only copies files.
    Scp(scp::Scp),
}

/// A program that talks over its standard input and output. Dropping it ends it.
struct Program {
    child: Child,
    input: ChildStdin,
    output: ChildStdout,
    said: Arc<Mutex<Vec<u8>>>,
    listening: JoinHandle<()>,
}

impl Program {
    fn start(argv: &[String], env: &[(String, String)]) -> Result<Self> {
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
        let mut child = command
            .spawn()
            .with_context(|| format!("could not run {program}"))?;
        let input = child.stdin.take().context("no input")?;
        let output = child.stdout.take().context("no output")?;
        let errors = child.stderr.take().context("no error output")?;
        let said = Arc::new(Mutex::new(Vec::new()));
        // Read to the end, as `ssh` would wait once the pipe is full.
        let listening = tokio::spawn(keep_end(errors, said.clone()));
        Ok(Self {
            child,
            input,
            output,
            said,
            listening,
        })
    }
}

/// The last thing the program said, or else `error`.
async fn reason(
    child: &mut Child,
    said: &Mutex<Vec<u8>>,
    listening: JoinHandle<()>,
    error: anyhow::Error,
) -> anyhow::Error {
    let _ = child.start_kill();
    // Programs that `ssh` started can keep the pipe open.
    let _ = timeout(Duration::from_secs(1), listening).await;
    let said = String::from_utf8_lossy(&said.lock().unwrap()).into_owned();
    let reason = said.lines().map(str::trim).rfind(|line| !line.is_empty());
    reason.map_or(error, |reason| anyhow!("{reason}"))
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
    /// The permissions, like `0o644`, if the host tells them.
    pub mode: Option<u32>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    Done,
    /// There is a file with that name, and it was not to be replaced.
    Exists {
        /// Whether the file to copy is known to have changed after the one that is there.
        is_newer: bool,
    },
    Cancelled,
    /// To go on, copy again with this in `Control::resume`.
    Paused(Kept),
}

/// How a copy begins and ends early.
#[derive(Default)]
pub struct Control {
    pub cancel: CancellationToken,
    pub pause: CancellationToken,
    /// The copy starts over if this no longer fits.
    pub resume: Option<Kept>,
    /// Set by an upload to when the host says the new file changed, as in a listing.
    pub written: OnceLock<u32>,
}

/// What a paused copy left behind.
#[derive(Debug, Clone, PartialEq)]
pub struct Kept {
    part: Part,
    source: Source,
    done: u64,
    /// The permissions that new files get on the host, if it tells.
    usual: Option<u32>,
}

#[derive(Debug, Clone, PartialEq)]
enum Part {
    Here(PathBuf),
    There(String),
}

/// Tells whether a file is still the same.
#[derive(Debug, Clone, PartialEq)]
struct Source {
    size: u64,
    modified: Option<String>,
}

impl Kept {
    /// How much was copied.
    pub fn done(&self) -> u64 {
        self.done
    }
}

impl Control {
    fn kept(&self, part: &Part, source: &Source) -> Option<&Kept> {
        let kept = self.resume.as_ref()?;
        let fits = kept.part == *part && kept.source == *source && source.modified.is_some();
        fits.then_some(kept)
    }
}

enum End {
    /// With the size of the whole file.
    Copied(u64),
    Paused(u64),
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

    /// For hosts without SFTP. `argv` has to run the command that is added at its end on the host.
    pub async fn connect_scp(argv: &[String], env: &[(String, String)]) -> Result<Self> {
        Ok(Self::Scp(scp::Scp::connect(argv, env).await?))
    }

    /// Lists a directory. Paths that are not absolute start at the home directory.
    pub async fn list(&self, path: &str) -> Result<Listing> {
        let mut listing = match self {
            Self::Sftp(sftp) => sftp.list(path).await?,
            Self::Ftp(ftp) => ftp.list(path).await?,
            Self::Scp(_) => bail!("scp can only copy files"),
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
            Self::Scp(_) => bail!("scp can only copy files"),
        }
    }

    /// Fails if there is something at `to`.
    pub async fn rename(&self, from: &str, to: &str) -> Result<()> {
        match self {
            Self::Sftp(sftp) => sftp.rename(from, to).await,
            Self::Ftp(ftp) => ftp.rename(from, to).await,
            Self::Scp(_) => bail!("scp can only copy files"),
        }
    }

    /// Removes a file, a link or an empty directory.
    pub async fn remove(&self, path: &str) -> Result<()> {
        match self {
            Self::Sftp(sftp) => sftp.remove(path).await,
            Self::Ftp(ftp) => ftp.remove(path).await,
            Self::Scp(scp) => scp.remove(path).await,
        }
    }

    /// Changes the permissions, of a link those of what it leads to.
    pub async fn set_mode(&self, path: &str, mode: u32) -> Result<()> {
        match self {
            Self::Sftp(sftp) => sftp.set_mode(path, mode).await,
            Self::Ftp(ftp) => ftp.set_mode(path, mode).await,
            Self::Scp(_) => bail!("scp can only copy files"),
        }
    }

    /// Removes what a paused copy left behind.
    pub async fn discard(&self, kept: &Kept) -> Result<()> {
        match &kept.part {
            Part::Here(part) => Ok(fs::remove_file(part).await?),
            Part::There(part) => self.remove(part).await,
        }
    }

    /// Copies a file to this computer. `progress` gets the bytes so far and those in total. The
    /// file only appears at `to` once it is complete.
    pub async fn download(
        &self,
        from: &str,
        to: &Path,
        replace: bool,
        control: &Control,
        progress: impl Fn(u64, u64) + Send + Sync,
    ) -> Result<Outcome> {
        match self {
            Self::Sftp(sftp) => sftp.download(from, to, replace, control, progress).await,
            Self::Ftp(ftp) => ftp.download(from, to, replace, control, progress).await,
            Self::Scp(scp) => scp.download(from, to, replace, control, progress).await,
        }
    }

    /// Copies a file to the host. The other rules are those of `download`.
    pub async fn upload(
        &self,
        from: &Path,
        to: &str,
        replace: bool,
        control: &Control,
        progress: impl Fn(u64, u64) + Send + Sync,
    ) -> Result<Outcome> {
        match self {
            Self::Sftp(sftp) => sftp.upload(from, to, replace, control, progress).await,
            Self::Ftp(ftp) => ftp.upload(from, to, replace, control, progress).await,
            Self::Scp(scp) => scp.upload(from, to, replace, control, progress).await,
        }
    }
}

impl Sftp {
    async fn connect(argv: &[String], env: &[(String, String)]) -> Result<Self> {
        let Program {
            child: mut ssh,
            input,
            output,
            said,
            listening,
        } = Program::start(argv, env)?;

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
                // Its output can end a little before `ssh` itself.
                let status = timeout(Duration::from_secs(1), ssh.wait()).await;
                if let Ok(Ok(status)) = status
                    && status.code() == Some(NOT_FOUND)
                {
                    // The host does not say so by itself.
                    bail!("the host has no sftp-server");
                }
                Err(reason(&mut ssh, &said, listening, error).await)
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
                    mode: data.permissions.map(|mode| mode & 0o7777),
                }
            });
        let files = stream::iter(lookups).buffered(LOOKUPS).collect().await;
        Ok(Listing { path, files })
    }

    async fn create_dir(&self, path: &str) -> Result<()> {
        Ok(self.sftp.create_dir(path).await?)
    }

    async fn set_mode(&self, path: &str, mode: u32) -> Result<()> {
        let data = Metadata {
            permissions: Some(mode),
            ..Metadata::empty()
        };
        Ok(self.sftp.set_metadata(path, data).await?)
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
        control: &Control,
        progress: impl Fn(u64, u64) + Send + Sync,
    ) -> Result<Outcome> {
        let data = self.sftp.metadata(from).await?;
        ensure!(!data.is_dir(), "{from} is a directory");
        let total = data.size.unwrap_or(0);
        if !replace && fs::symlink_metadata(to).await.is_ok() {
            let is_newer = is_newer(data.mtime, local_time(to).await);
            return Ok(Outcome::Exists { is_newer });
        }
        let part = local_part(to)?;
        let stamp = Source {
            size: total,
            modified: data.mtime.map(|time| time.to_string()),
        };
        let kept = control.kept(&Part::Here(part.clone()), &stamp);
        let copy = async {
            let mut source = self.sftp.open(from).await?;
            let (mut target, start) = open_part(&part, kept).await?;
            source.seek(SeekFrom::Start(start)).await?;
            let end = copy(&mut source, &mut target, start, control, |done| {
                progress(done, total);
            });
            let copied = match end.await? {
                End::Copied(copied) => copied,
                End::Cancelled => return Ok(Outcome::Cancelled),
                End::Paused(done) => {
                    return Ok(Outcome::Paused(Kept {
                        part: Part::Here(part.clone()),
                        source: stamp.clone(),
                        done,
                        usual: None,
                    }));
                }
            };
            ensure!(copied >= total, "the host sent only a part of the file");
            keep_part(&part, target, to, data.permissions.unwrap_or(PRIVATE)).await?;
            Ok(Outcome::Done)
        };
        let result = copy.await;
        if !matches!(result, Ok(Outcome::Done | Outcome::Paused(_))) {
            let _ = fs::remove_file(&part).await;
        }
        result
    }

    async fn upload(
        &self,
        from: &Path,
        to: &str,
        replace: bool,
        control: &Control,
        progress: impl Fn(u64, u64) + Send + Sync,
    ) -> Result<Outcome> {
        let mut source = fs::File::open(from).await?;
        let data = source.metadata().await?;
        ensure!(data.is_file(), "{} is not a file", from.display());
        let total = data.len();
        let exists = self.is_there(to).await?;
        if exists && !replace {
            // Fails for a link that leads nowhere.
            let there = self.sftp.metadata(to).await.ok();
            let there = there.and_then(|there| there.mtime);
            let is_newer = is_newer(local_time(from).await, there);
            return Ok(Outcome::Exists { is_newer });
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
        let stamp = local_source(&data);
        let mut kept = control.kept(&Part::There(part.clone()), &stamp);
        if let Some(Kept { done, .. }) = kept {
            let there = self.sftp.symlink_metadata(part.as_str()).await;
            let fits = there.is_ok_and(|there| there.is_regular() && there.size == Some(*done));
            kept = kept.filter(|_| fits);
        }
        let copy = async {
            let mode = |mode| Metadata {
                permissions: Some(mode),
                ..Metadata::empty()
            };
            let (mut target, start, usual) = if let Some(kept) = kept {
                let target = self.sftp.open_with_flags(part.as_str(), OpenFlags::WRITE);
                (target.await?, kept.done, kept.usual)
            } else {
                let _ = self.sftp.remove_file(part.as_str()).await;
                let target = self.sftp.create(part.as_str()).await?;
                let usual = target.metadata().await?.permissions;
                target.set_metadata(mode(PRIVATE)).await?;
                (target, 0, usual)
            };
            source.seek(SeekFrom::Start(start)).await?;
            target.seek(SeekFrom::Start(start)).await?;
            let end = copy(&mut source, &mut target, start, control, |done| {
                progress(done, total);
            });
            let copied = match end.await? {
                End::Copied(copied) => copied,
                End::Cancelled => return Ok(Outcome::Cancelled),
                End::Paused(done) => {
                    target.close().await?;
                    return Ok(Outcome::Paused(Kept {
                        part: Part::There(part.clone()),
                        source: stamp.clone(),
                        done,
                        usual,
                    }));
                }
            };
            target.sync_all().await?;
            let wanted = old.as_ref().map_or(usual, |old| old.permissions);
            if let Some(wanted) = wanted {
                target.set_metadata(mode(wanted & 0o777)).await?;
            }
            let written = target.metadata().await?;
            ensure!(
                written.size.is_none_or(|size| size == copied),
                "the host kept only a part of the file"
            );
            if let Some(time) = written.mtime {
                let _ = control.written.set(time);
            }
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
        if !matches!(result, Ok(Outcome::Done | Outcome::Paused(_)))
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

/// Returns how much of the file is already in it, too.
async fn open_part(part: &Path, kept: Option<&Kept>) -> Result<(fs::File, u64)> {
    if let Some(Kept { done, .. }) = kept {
        let data = fs::symlink_metadata(part).await;
        if data.is_ok_and(|data| data.is_file() && data.len() == *done) {
            let file = fs::OpenOptions::new().append(true).open(part).await?;
            return Ok((file, *done));
        }
    }
    Ok((create_part(part).await?, 0))
}

fn local_source(data: &std::fs::Metadata) -> Source {
    let time = data.modified().ok();
    let time = time.and_then(|time| time.duration_since(UNIX_EPOCH).ok());
    Source {
        size: data.len(),
        modified: time.map(|time| time.as_nanos().to_string()),
    }
}

/// When the file changed, in seconds since 1970 as hosts tell it.
async fn local_time(file: &Path) -> Option<u32> {
    let time = fs::metadata(file).await.ok()?.modified().ok()?;
    let time = time.duration_since(UNIX_EPOCH).ok()?;
    time.as_secs().try_into().ok()
}

fn is_newer(from: Option<u32>, to: Option<u32>) -> bool {
    from.zip(to).is_some_and(|(from, to)| from > to)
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

/// Both have to be at `done` already. After a pause, `to` has everything that was read.
async fn copy(
    from: &mut (impl AsyncRead + Unpin),
    to: &mut (impl AsyncWrite + Unpin),
    mut done: u64,
    control: &Control,
    progress: impl Fn(u64),
) -> Result<End> {
    let mut buffer = vec![0; COPY_BUFFER];
    let copying = async {
        loop {
            let count = tokio::select! {
                biased;
                () = control.pause.cancelled() => {
                    to.flush().await?;
                    return Ok(End::Paused(done));
                }
                count = from.read(&mut buffer) => count?,
            };
            if count == 0 {
                to.flush().await?;
                return Ok(End::Copied(done));
            }
            to.write_all(&buffer[..count]).await?;
            done += count as u64;
            progress(done);
        }
    };
    tokio::select! {
        biased;
        () = control.cancel.cancelled() => Ok(End::Cancelled),
        end = copying => end,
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
