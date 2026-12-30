//! Files over FTP, which is encrypted unless the user chose otherwise.

use crate::{
    CONNECT_LIMIT, Control, End, Kept, LOOKUPS, Listing, Outcome, Part, REPLY_LIMIT, RemoteFile,
    Source, copy, from_home, is_newer, is_plain_name, keep_part, local_part, local_source,
    local_time, open_part, remote_part,
};
use anyhow::{Context, Result, anyhow, ensure};
use rustls_platform_verifier::BuilderVerifierExt;
use std::{
    io::{ErrorKind, SeekFrom},
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, UNIX_EPOCH},
};
use suppaftp::{
    FtpError, FtpResult, Mode, Status,
    list::ListParser,
    tokio::{AsyncRustlsConnector, AsyncRustlsFtpStream},
    types::FileType,
};
use tokio::{fs, io::AsyncSeekExt, net::TcpStream, time::timeout};
use tokio_rustls::{
    TlsConnector,
    rustls::{ClientConfig, crypto::aws_lc_rs},
};

/// The server does not tell the permissions of a file.
const USUAL: u32 = 0o644;

pub struct FtpLogin {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password: String,
    /// Without it, everybody on the way can read the password and the files.
    pub tls: bool,
}

/// Each connection does one thing at a time, so there are as many as things to do.
pub struct Ftp {
    login: FtpLogin,
    /// Shared, as servers may want the data to continue the session of the commands.
    tls: Option<Arc<ClientConfig>>,
    home: String,
    /// Those that failed do not come back here.
    idle: Mutex<Vec<AsyncRustlsFtpStream>>,
}

enum Found {
    File { size: u64 },
    Dir,
}

impl Ftp {
    pub(crate) async fn connect(login: FtpLogin) -> Result<Self> {
        let tls = login.tls.then(tls_config).transpose()?;
        let mut ftp = Self {
            login,
            tls,
            home: String::new(),
            idle: Mutex::default(),
        };
        let mut connection = ftp.log_in().await?;
        ftp.home = reply(connection.pwd()).await.map_err(told)?;
        ftp.give(connection);
        Ok(ftp)
    }

    async fn log_in(&self) -> Result<AsyncRustlsFtpStream> {
        let login = async {
            let FtpLogin { host, port, .. } = &self.login;
            let stream = TcpStream::connect((host.as_str(), *port)).await?;
            let is_ipv6 = stream.peer_addr()?.is_ipv6();
            let mut ftp = AsyncRustlsFtpStream::connect_with_stream(stream)
                .await
                .map_err(told)?;
            if let Some(tls) = &self.tls {
                let connector = AsyncRustlsConnector::from(TlsConnector::from(tls.clone()));
                ftp = (ftp.into_secure(connector, host).await)
                    .map_err(told)
                    .context("no encrypted connection")?;
            }
            if is_ipv6 {
                ftp.set_mode(Mode::ExtendedPassive);
            }
            // The data comes from the same host, whatever address it tells.
            ftp.set_passive_nat_workaround(true);
            let FtpLogin { user, password, .. } = &self.login;
            ftp.login(user, password).await.map_err(told)?;
            ftp.transfer_type(FileType::Binary).await.map_err(told)?;
            Ok(ftp)
        };
        timeout(Duration::from_secs(REPLY_LIMIT), login)
            .await
            .context("the host did not answer")?
    }

    async fn take(&self) -> Result<AsyncRustlsFtpStream> {
        loop {
            let Some(mut ftp) = self.idle.lock().unwrap().pop() else {
                return self.log_in().await;
            };
            // Servers end connections that were idle for some minutes.
            if reply(ftp.noop()).await.is_ok() {
                return Ok(ftp);
            }
        }
    }

    fn give(&self, ftp: AsyncRustlsFtpStream) {
        self.idle.lock().unwrap().push(ftp);
    }

    pub(crate) async fn list(&self, path: &str) -> Result<Listing> {
        let path = match from_home(path) {
            "." => self.home.clone(),
            path if path.starts_with('/') => path.to_owned(),
            path => join(&self.home, path),
        };
        let mut ftp = self.take().await?;
        reply(ftp.cwd(&path)).await.map_err(told)?;
        let path = reply(ftp.pwd()).await.map_err(told)?;
        let mut files = entries(&mut ftp).await.map_err(told)?;
        let links = files.iter_mut().filter(|file| file.is_link);
        // One after the other, so not for all of very many.
        for link in links.take(LOOKUPS) {
            let entered = reply(ftp.cwd(join(&path, &link.name))).await;
            link.is_dir = is_accepted(entered).map_err(told)?;
        }
        self.give(ftp);
        Ok(Listing { path, files })
    }

    pub(crate) async fn create_dir(&self, path: &str) -> Result<()> {
        let mut ftp = self.take().await?;
        reply(ftp.mkdir(path)).await.map_err(told)?;
        self.give(ftp);
        Ok(())
    }

    pub(crate) async fn set_mode(&self, path: &str, mode: u32) -> Result<()> {
        let mut ftp = self.take().await?;
        let change = format!("CHMOD {mode:03o} {path}");
        reply(ftp.site(change)).await.map_err(told)?;
        self.give(ftp);
        Ok(())
    }

    pub(crate) async fn rename(&self, from: &str, to: &str) -> Result<()> {
        let mut ftp = self.take().await?;
        // Many servers replace what is there.
        let found = find(&mut ftp, to).await.map_err(told)?;
        ensure!(found.is_none(), "{to} already exists");
        reply(ftp.rename(from, to)).await.map_err(told)?;
        self.give(ftp);
        Ok(())
    }

    pub(crate) async fn remove(&self, path: &str) -> Result<()> {
        let mut ftp = self.take().await?;
        // First as a file, as a link to a directory is not one itself.
        if let Err(error) = reply(ftp.rm(path)).await {
            if !is_accepted(reply(ftp.cwd(path)).await).map_err(told)? {
                return Err(told(error));
            }
            // Some servers keep the directory that a connection is in.
            reply(ftp.cwd("/")).await.map_err(told)?;
            reply(ftp.rmdir(path)).await.map_err(told)?;
        }
        self.give(ftp);
        Ok(())
    }

    pub(crate) async fn download(
        &self,
        from: &str,
        to: &Path,
        replace: bool,
        control: &Control,
        progress: impl Fn(u64, u64) + Send + Sync,
    ) -> Result<Outcome> {
        let mut ftp = self.take().await?;
        if !replace && fs::symlink_metadata(to).await.is_ok() {
            let time = remote_time(&mut ftp, from).await.map_err(told)?;
            self.give(ftp);
            let is_newer = is_newer(time, local_time(to).await);
            return Ok(Outcome::Exists { is_newer });
        }
        let total = match find(&mut ftp, from).await.map_err(told)? {
            Some(Found::File { size }) => size,
            Some(Found::Dir) => return Err(anyhow!("{from} is a directory")),
            None => return Err(anyhow!("{from} is not there")),
        };
        let part = local_part(to)?;
        // Without the time, a copy that was paused starts over.
        let time = match reply(ftp.mdtm(from)).await {
            Ok(time) => Some(time.to_string()),
            Err(FtpError::UnexpectedResponse(_) | FtpError::BadResponse) => None,
            Err(error) => return Err(told(error)),
        };
        let stamp = Source {
            size: total,
            modified: time,
        };
        let kept = control.kept(&Part::Here(part.clone()), &stamp);
        let copy = async {
            let (mut target, start) = open_part(&part, kept).await?;
            reply(ftp.resume_transfer(start as usize))
                .await
                .map_err(told)?;
            let mut source = reply(ftp.retr_as_stream(from)).await.map_err(told)?;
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
            reply(source.finish()).await.map_err(told)?;
            ensure!(copied >= total, "the host sent only a part of the file");
            keep_part(&part, target, to, USUAL).await?;
            Ok(Outcome::Done)
        };
        let result = copy.await;
        if matches!(result, Ok(Outcome::Done)) {
            self.give(ftp);
        } else if !matches!(result, Ok(Outcome::Paused(_))) {
            let _ = fs::remove_file(&part).await;
        }
        result
    }

    pub(crate) async fn upload(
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
        let part = remote_part(to)?;
        let mut ftp = self.take().await?;
        let found = find(&mut ftp, to).await.map_err(told)?;
        let exists = found.is_some();
        if exists && !replace {
            let time = remote_time(&mut ftp, to).await.map_err(told)?;
            self.give(ftp);
            let is_newer = is_newer(local_time(from).await, time);
            return Ok(Outcome::Exists { is_newer });
        }
        ensure!(!matches!(found, Some(Found::Dir)), "{to} is a directory");
        let mode = match exists {
            true => mode(&mut ftp, to).await,
            false => None,
        };
        let stamp = local_source(&data);
        let mut start = 0;
        if let Some(kept) = control.kept(&Part::There(part.clone()), &stamp) {
            // Not every server can tell.
            let there = reply(ftp.size(&part)).await;
            if there.is_ok_and(|there| there as u64 == kept.done) {
                start = kept.done;
            }
        }
        source.seek(SeekFrom::Start(start)).await?;
        // Whether the old file may be gone, so that the part is all there is.
        let mut is_only_copy = false;
        let copy = async {
            let target = match start {
                0 => reply(ftp.put_with_stream(&part)).await,
                _ => reply(ftp.append_with_stream(&part)).await,
            };
            let mut target = target.map_err(told)?;
            let end = copy(&mut source, &mut target, start, control, |done| {
                progress(done, total);
            });
            let end = end.await?;
            if matches!(end, End::Cancelled) {
                return Ok(Outcome::Cancelled);
            }
            reply(target.finish()).await.map_err(told)?;
            let copied = match end {
                End::Paused(done) => {
                    return Ok(Outcome::Paused(Kept {
                        part: Part::There(part.clone()),
                        source: stamp.clone(),
                        done,
                        usual: None,
                    }));
                }
                End::Copied(copied) => copied,
                End::Cancelled => return Ok(Outcome::Cancelled),
            };
            // Not every server can tell.
            if let Ok(written) = reply(ftp.size(&part)).await {
                ensure!(
                    written as u64 == copied,
                    "the host kept only a part of the file"
                );
            }
            if let Some(mode) = mode {
                let _ = reply(ftp.site(format!("CHMOD {mode} {part}"))).await;
            }
            // Not with MDTM, as listings of servers without MLST have less exact times.
            if let Ok(line) = reply(ftp.mlst(Some(&part))).await
                && let Some(time) = fact(&line, "modify").and_then(mlsd_time)
            {
                let _ = control.written.set(time);
            }
            match reply(ftp.rename(part.as_str(), to)).await {
                Err(FtpError::UnexpectedResponse(_)) if exists => {
                    // The server cannot do it in one step.
                    reply(ftp.rm(to)).await.map_err(told)?;
                    is_only_copy = true;
                    reply(ftp.rename(part.as_str(), to)).await.map_err(told)?;
                }
                renamed => renamed.map_err(told)?,
            }
            Ok(Outcome::Done)
        };
        let result = copy.await;
        if matches!(result, Ok(Outcome::Done | Outcome::Paused(_))) {
            self.give(ftp);
        } else if !is_only_copy {
            let _ = reply(ftp.rm(&part)).await;
        }
        result
    }
}

/// Trusts the certificates that the system does.
fn tls_config() -> Result<Arc<ClientConfig>> {
    let config = ClientConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()?
        .with_platform_verifier()?
        .with_no_client_auth();
    Ok(Arc::new(config))
}

async fn reply<T>(answer: impl Future<Output = FtpResult<T>>) -> FtpResult<T> {
    limited(REPLY_LIMIT, answer).await
}

async fn limited<T>(seconds: u64, answer: impl Future<Output = FtpResult<T>>) -> FtpResult<T> {
    match timeout(Duration::from_secs(seconds), answer).await {
        Ok(answer) => answer,
        Err(_) => {
            let error = std::io::Error::new(ErrorKind::TimedOut, "the host did not answer");
            Err(FtpError::ConnectionError(error))
        }
    }
}

/// In the words of the server, if it said something.
fn told(error: FtpError) -> anyhow::Error {
    match error {
        FtpError::UnexpectedResponse(response) => {
            anyhow!("{}", String::from_utf8_lossy(&response.body).trim())
        }
        FtpError::ConnectionError(error) => error.into(),
        error => error.into(),
    }
}

/// Whether the server did it. Fails if there was no answer.
fn is_accepted(answer: FtpResult<()>) -> FtpResult<bool> {
    match answer {
        Ok(()) => Ok(true),
        Err(FtpError::UnexpectedResponse(_)) => Ok(false),
        Err(error) => Err(error),
    }
}

/// `None` if there is nothing.
async fn find(ftp: &mut AsyncRustlsFtpStream, path: &str) -> FtpResult<Option<Found>> {
    let refused = match reply(ftp.size(path)).await {
        Ok(size) => return Ok(Some(Found::File { size: size as u64 })),
        Err(FtpError::UnexpectedResponse(response)) => response.status,
        Err(error) => return Err(error),
    };
    if is_accepted(reply(ftp.cwd(path)).await)? {
        return Ok(Some(Found::Dir));
    }
    if refused == Status::FileUnavailable {
        return Ok(None);
    }
    // The server cannot tell sizes one by one.
    let (dir, name) = path.rsplit_once('/').unwrap_or(("", path));
    reply(ftp.cwd(if dir.is_empty() { "/" } else { dir })).await?;
    let files = entries(ftp).await?;
    let file = files.into_iter().find(|file| file.name == name);
    Ok(file.map(|file| Found::File { size: file.size }))
}

/// When the file changed, from servers that tell it.
async fn remote_time(ftp: &mut AsyncRustlsFtpStream, path: &str) -> FtpResult<Option<u32>> {
    match reply(ftp.mdtm(path)).await {
        Ok(time) => Ok(mlsd_time(&time.strftime("%Y%m%d%H%M%S").to_string())),
        Err(FtpError::UnexpectedResponse(_) | FtpError::BadResponse) => Ok(None),
        Err(error) => Err(error),
    }
}

/// The permissions of a file, like `0644`, from servers that tell them.
async fn mode(ftp: &mut AsyncRustlsFtpStream, path: &str) -> Option<String> {
    let line = reply(ftp.mlst(Some(path))).await.ok()?;
    let mode = fact(&line, "unix.mode")?;
    let is_mode = matches!(mode.len(), 3 | 4) && mode.bytes().all(|byte| byte.is_ascii_digit());
    is_mode.then(|| mode.to_owned())
}

/// What is in the current directory.
async fn entries(ftp: &mut AsyncRustlsFtpStream) -> FtpResult<Vec<RemoteFile>> {
    let mut files: Vec<_> = match limited(CONNECT_LIMIT, ftp.mlsd(None)).await {
        Ok(lines) => lines.iter().filter_map(|line| from_mlsd(line)).collect(),
        Err(FtpError::UnexpectedResponse(response)) if is_unknown(response.status) => {
            let lines = limited(CONNECT_LIMIT, ftp.list(None)).await?;
            lines.iter().filter_map(|line| from_list(line)).collect()
        }
        Err(error) => return Err(error),
    };
    // A name that leads elsewhere can only come from a hostile server.
    files.retain(|file| is_plain_name(&file.name));
    Ok(files)
}

fn is_unknown(status: Status) -> bool {
    matches!(
        status,
        Status::BadCommand
            | Status::BadArguments
            | Status::NotImplemented
            | Status::NotImplementedParameter
    )
}

/// Reads a line like `type=file;size=5;modify=20260102030405; name`.
fn from_mlsd(line: &str) -> Option<RemoteFile> {
    let (facts, name) = line.split_once(' ')?;
    let kind = fact(facts, "type").unwrap_or_default().to_lowercase();
    // The directory itself and the one above.
    if matches!(kind.as_str(), "cdir" | "pdir") {
        return None;
    }
    let modified = fact(facts, "modify").and_then(mlsd_time);
    Some(RemoteFile {
        name: name.into(),
        is_dir: kind == "dir",
        // Like `OS.unix=slink:/target` or `OS.unix=symlink`.
        is_link: kind == "link" || kind.starts_with("os.unix=s") && kind.contains("link"),
        size: fact(facts, "size").map_or(0, |size| size.parse().unwrap_or(0)),
        modified,
        mode: fact(facts, "unix.mode").and_then(|mode| u32::from_str_radix(mode, 8).ok()),
    })
}

/// Reads a time like `20260102030405`.
fn mlsd_time(time: &str) -> Option<u32> {
    let file = ListParser::parse_mlsd(&format!("modify={time}; name")).ok()?;
    seconds(&file)
}

fn fact<'a>(facts: &'a str, name: &str) -> Option<&'a str> {
    let facts = facts.split(' ').next()?.split(';');
    let mut facts = facts.filter_map(|fact| fact.split_once('='));
    let (_, value) = facts.find(|(key, _)| key.eq_ignore_ascii_case(name))?;
    Some(value)
}

/// Reads a line like those of `ls -l`, or of `dir` on Windows.
fn from_list(line: &str) -> Option<RemoteFile> {
    let file = ListParser::parse_posix(line).or_else(|_| ListParser::parse_dos(line));
    let file = file.ok()?;
    Some(RemoteFile {
        name: file.name().into(),
        is_dir: file.is_directory(),
        is_link: file.is_symlink(),
        size: file.size() as u64,
        modified: seconds(&file),
        mode: None,
    })
}

fn seconds(file: &suppaftp::list::File) -> Option<u32> {
    let time = file.modified().duration_since(UNIX_EPOCH).ok()?.as_secs();
    u32::try_from(time).ok().filter(|time| *time > 0)
}

fn join(dir: &str, name: &str) -> String {
    format!("{}/{name}", dir.trim_end_matches('/'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listings_of_different_servers_are_understood() {
        let file = |line: &str| {
            let file = from_mlsd(line).or_else(|| from_list(line)).unwrap();
            (file.name, file.is_dir, file.is_link, file.size)
        };
        let plain = |name: &str, size| (name.to_owned(), false, false, size);
        let line = "type=file;size=5;modify=20260102030405;UNIX.mode=0644; a; b.txt";
        assert_eq!(file(line), plain("a; b.txt", 5));
        assert_eq!(from_mlsd(line).unwrap().modified, Some(1_767_323_045));
        assert_eq!(fact(line, "unix.mode"), Some("0644"));
        assert_eq!(from_mlsd(line).unwrap().mode, Some(0o644));
        assert_eq!(file("Type=dir; src"), ("src".into(), true, false, 0));
        for kind in ["OS.unix=slink:/srv", "OS.unix=symlink", "link"] {
            let line = format!("type={kind}; to");
            assert_eq!(file(&line), ("to".into(), false, true, 0));
        }
        for line in ["type=cdir; /srv", "type=pdir; .."] {
            assert_eq!(from_mlsd(line), None);
        }

        let line = "-rw-r--r-- 1 me staff 1234 Nov 5 2020 my file.txt";
        assert_eq!(from_list(line).map(|file| file.size), Some(1234));
        assert_eq!(from_list(line).unwrap().name, "my file.txt");
        let link = from_list("lrwxrwxrwx 1 me staff 4 Nov 5 2020 to -> /srv").unwrap();
        assert_eq!((link.name.as_str(), link.is_link), ("to", true));
        let dir = from_list("10-19-20  03:19PM  <DIR>  pub").unwrap();
        assert_eq!((dir.name.as_str(), dir.is_dir), ("pub", true));
        assert_eq!(from_list("total 12"), None);
    }
}
