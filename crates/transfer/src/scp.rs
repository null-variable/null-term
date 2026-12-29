//! Single files, for hosts without an SFTP server. Talks to the `scp` of the host.

use crate::{
    CONNECT_LIMIT, Control, End, Kept, Outcome, PRIVATE, Part, Program, Source, copy, keep_part,
    local_part, local_source, open_part, reason, remote_part,
};
use anyhow::{Context, Result, anyhow, bail, ensure};
use std::{io, path::Path, time::Duration};
use tokio::{
    fs,
    io::{AsyncRead, AsyncReadExt, AsyncSeekExt, AsyncWriteExt},
    time::timeout,
};

/// In bytes. Longer lines do not come from `scp`.
const MAX_LINE: usize = 8 * 1024;

/// Each command makes a connection of its own.
pub struct Scp {
    /// Runs the command that is added at its end on the host.
    argv: Vec<String>,
    env: Vec<(String, String)>,
}

impl Scp {
    pub(crate) async fn connect(argv: &[String], env: &[(String, String)]) -> Result<Self> {
        let scp = Self {
            argv: argv.to_vec(),
            env: env.to_vec(),
        };
        let looking = scp.run("command -v scp >/dev/null || exit 1");
        let limit = Duration::from_secs(CONNECT_LIMIT);
        let has_scp = timeout(limit, looking).await.context("no answer")??;
        ensure!(has_scp, "the host has neither SFTP nor scp");
        Ok(scp)
    }

    fn start(&self, script: &str) -> Result<Program> {
        let mut argv = self.argv.clone();
        // The shell of the user may be of another kind.
        argv.push(format!("sh -c {}", quote(script)));
        Program::start(&argv, &self.env)
    }

    /// Whether the script ended with 0 rather than 1. Anything else is an error.
    async fn run(&self, script: &str) -> Result<bool> {
        let mut program = self.start(script)?;
        match program.child.wait().await?.code() {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => Err(explain(program, anyhow!("the command failed on the host")).await),
        }
    }

    pub(crate) async fn remove(&self, path: &str) -> Result<()> {
        let is_gone = self.run(&format!("rm -f {}", quote(path))).await?;
        ensure!(is_gone, "could not remove {path}");
        Ok(())
    }

    /// `scp` cannot begin in the middle of a file, so `tail` sends the rest after a pause.
    pub(crate) async fn download(
        &self,
        from: &str,
        to: &Path,
        replace: bool,
        control: &Control,
        progress: impl Fn(u64, u64) + Send + Sync,
    ) -> Result<Outcome> {
        if !replace && fs::symlink_metadata(to).await.is_ok() {
            return Ok(Outcome::Exists { is_newer: false });
        }
        let part = local_part(to)?;
        let mut program = self.start(&format!("scp -p -f {}", quote(from)))?;
        let copying = async {
            program.input.write_all(&[0]).await?;
            let mut header = line(&mut program.output).await?;
            let modified = parse_time(&header);
            if modified.is_some() {
                program.input.write_all(&[0]).await?;
                header = line(&mut program.output).await?;
            }
            let (mode, total) = parse_header(&header).context("not an answer of scp")?;
            let stamp = Source {
                size: total,
                modified,
            };
            let kept = control.kept(&Part::Here(part.clone()), &stamp);
            let (mut target, start) = open_part(&part, kept).await?;
            if start > 0 {
                let script = format!("tail -c +{} {}", start + 1, quote(from));
                program = self.start(&script)?;
            } else {
                program.input.write_all(&[0]).await?;
            }
            let mut source = (&mut program.output).take(total.saturating_sub(start));
            let end = copy(&mut source, &mut target, start, control, |done| {
                progress(done, total);
            });
            match end.await? {
                End::Copied(copied) if copied == total => {}
                End::Copied(_) => return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into()),
                End::Cancelled => return Ok(Outcome::Cancelled),
                End::Paused(done) => {
                    return Ok(paused(Part::Here(part.clone()), stamp, done));
                }
            }
            if start == 0 {
                answer(&mut program.output).await?;
            }
            keep_part(&part, target, to, mode).await?;
            Ok(Outcome::Done)
        };
        let result = tokio::select! {
            () = control.cancel.cancelled() => Ok(Outcome::Cancelled),
            result = copying => result,
        };
        if !matches!(result, Ok(Outcome::Done | Outcome::Paused(_))) {
            let _ = fs::remove_file(&part).await;
        }
        match result {
            Err(error) if is_end(&error) => Err(explain(program, error).await),
            result => result,
        }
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
        let part = remote_part(to)?;
        let (there, new) = (quote(to), quote(&part));
        // Until it returns, nothing on the host has changed.
        let look = async {
            let is_dir = self.run(&format!("test -d {there}")).await?;
            ensure!(!is_dir, "{to} is a directory");
            let exists = format!("test -e {there} || test -L {there}");
            self.run(&exists).await
        };
        let exists = tokio::select! {
            () = control.cancel.cancelled() => return Ok(Outcome::Cancelled),
            exists = look => exists?,
        };
        if exists && !replace {
            return Ok(Outcome::Exists { is_newer: false });
        }
        let stamp = local_source(&data);
        let sending = async {
            let mut start = 0;
            if let Some(kept) = control.kept(&Part::There(part.clone()), &stamp) {
                // Without an answer, it starts over.
                let there = self.size(&new).await.ok();
                start = there.filter(|there| *there == kept.done).unwrap_or(0);
            }
            if start == 0 {
                self.remove(&part).await?;
            }
            source.seek(io::SeekFrom::Start(start)).await?;
            self.send(&mut source, start, data.len(), &new, control, progress)
                .await
        };
        let sent = tokio::select! {
            () = control.cancel.cancelled() => Ok(End::Cancelled),
            sent = sending => sent,
        };
        let result = match sent {
            Ok(End::Copied(_)) => self.put(&there, &new, exists).await,
            Ok(End::Cancelled) => Ok(Outcome::Cancelled),
            Ok(End::Paused(done)) => Ok(paused(Part::There(part.clone()), stamp, done)),
            Err(error) => Err(error),
        };
        if !matches!(result, Ok(Outcome::Done | Outcome::Paused(_))) {
            let _ = self.remove(&part).await;
        }
        result
    }

    /// Of a plain file. `path` is quoted.
    async fn size(&self, path: &str) -> Result<u64> {
        let script = format!("test -f {path} && ! test -L {path} && wc -c < {path}");
        let mut program = self.start(&script)?;
        let mut size = String::new();
        (&mut program.output)
            .take(MAX_LINE as u64)
            .read_to_string(&mut size)
            .await?;
        match size.trim().parse() {
            Ok(size) => Ok(size),
            Err(_) => Err(explain(program, anyhow!("the host does not tell the size")).await),
        }
    }

    /// `source` has to be at `start` already, and `to` is quoted.
    async fn send(
        &self,
        source: &mut fs::File,
        start: u64,
        total: u64,
        to: &str,
        control: &Control,
        progress: impl Fn(u64, u64) + Send + Sync,
    ) -> Result<End> {
        // `scp` cannot go on with a file.
        let is_scp = start == 0;
        let mut program = self.start(&match is_scp {
            true => format!("scp -t {to}"),
            false => format!("cat >> {to}"),
        })?;
        let sending = async {
            if is_scp {
                answer(&mut program.output).await?;
                let header = format!("C{PRIVATE:04o} {total} file\n");
                program.input.write_all(header.as_bytes()).await?;
                answer(&mut program.output).await?;
            }
            let mut source = source.take(total.saturating_sub(start));
            let end = copy(&mut source, &mut program.input, start, control, |done| {
                progress(done, total);
            });
            let end = end.await?;
            if let End::Copied(copied) = end {
                ensure!(copied == total, "the file became shorter meanwhile");
                if is_scp {
                    program.input.write_all(&[0]).await?;
                    answer(&mut program.output).await?;
                }
            }
            Ok(end)
        };
        let end = match sending.await {
            Err(error) if is_end(&error) => return Err(explain(program, error).await),
            result => result?,
        };
        if matches!(end, End::Cancelled) || is_scp && matches!(end, End::Copied(_)) {
            return Ok(end);
        }
        // What is on the way still arrives, and only the host knows how much of it was written.
        drop(program.input);
        let status = program.child.wait().await?;
        // `scp` complains about the missing rest.
        if !is_scp && !status.success() {
            let error = anyhow!("could not write the file");
            let (child, said) = (&mut program.child, &program.said);
            return Err(reason(child, said, program.listening, error).await);
        }
        let there = self.size(to).await?;
        if let End::Copied(copied) = end {
            ensure!(there == copied, "the file did not arrive whole");
            return Ok(end);
        }
        Ok(End::Paused(there))
    }

    /// Puts the complete file in its place. Both are quoted.
    async fn put(&self, to: &str, new: &str, exists: bool) -> Result<Outcome> {
        let script = if exists {
            // Keeps the permissions, and a link.
            format!("cat {new} > {to} && rm -f {new}")
        } else {
            // With the permissions that new files usually get.
            format!(
                "test ! -e {to} && chmod \"$(printf %o $((0666 & ~0$(umask))))\" {new} && mv {new} {to}"
            )
        };
        ensure!(self.run(&script).await?, "could not write the file");
        Ok(Outcome::Done)
    }
}

fn paused(part: Part, source: Source, done: u64) -> Outcome {
    Outcome::Paused(Kept {
        part,
        source,
        done,
        usual: None,
    })
}

async fn explain(mut program: Program, error: anyhow::Error) -> anyhow::Error {
    reason(&mut program.child, &program.said, program.listening, error).await
}

/// Whether the program ended too early, which it explains elsewhere.
fn is_end(error: &anyhow::Error) -> bool {
    let error = error.downcast_ref::<io::Error>().map(io::Error::kind);
    matches!(
        error,
        Some(io::ErrorKind::UnexpectedEof | io::ErrorKind::BrokenPipe)
    )
}

/// Waits until `scp` agrees.
async fn answer(from: &mut (impl AsyncRead + Unpin)) -> Result<()> {
    match from.read_u8().await? {
        0 => Ok(()),
        first => bail!("{}", rest(first, from).await?),
    }
}

/// Fails with what `scp` says if that is about a problem.
async fn line(from: &mut (impl AsyncRead + Unpin)) -> Result<String> {
    let first = from.read_u8().await?;
    let line = rest(first, from).await?;
    ensure!(!matches!(first, 1 | 2), "{line}");
    Ok(line)
}

async fn rest(first: u8, from: &mut (impl AsyncRead + Unpin)) -> Result<String> {
    let mut line = Vec::new();
    let mut next = first;
    while next != b'\n' {
        ensure!(line.len() < MAX_LINE, "not an answer of scp");
        line.push(next);
        next = from.read_u8().await?;
    }
    let line = String::from_utf8_lossy(&line);
    Ok(line.trim_matches(|char: char| char.is_control()).to_owned())
}

/// When the file changed, from a line like `T1700000000 0 1700000000 0`.
fn parse_time(line: &str) -> Option<String> {
    let time = line.strip_prefix('T')?.split(' ').next()?;
    Some(time.to_owned())
}

/// The permissions and the size, from a line like `C0644 12 name`.
fn parse_header(line: &str) -> Option<(u32, u64)> {
    let mut parts = line.strip_prefix('C')?.splitn(3, ' ');
    let mode = u32::from_str_radix(parts.next()?, 8).ok()?;
    Some((mode, parts.next()?.parse().ok()?))
}

fn quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}
