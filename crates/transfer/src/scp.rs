//! Single files, for hosts without an SFTP server. Talks to the `scp` of the host.

use crate::{
    CONNECT_LIMIT, Control, End, Kept, Outcome, PRIVATE, Part, Program, Source, copy, create_part,
    keep_part, local_part, local_source, reason, remote_part,
};
use anyhow::{Context, Result, anyhow, bail, ensure};
use std::{io, path::Path, time::Duration};
use tokio::{
    fs,
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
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

    // shortcut: a paused copy starts over, as `scp` cannot begin in the middle of a file.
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
        let mut program = self.start(&format!("scp -f {}", quote(from)))?;
        let copying = async {
            program.input.write_all(&[0]).await?;
            let header = line(&mut program.output).await?;
            let (mode, total) = parse_header(&header).context("not an answer of scp")?;
            let mut target = create_part(&part).await?;
            program.input.write_all(&[0]).await?;
            let mut source = (&mut program.output).take(total);
            let end = copy(&mut source, &mut target, 0, control, |done| {
                progress(done, total);
            });
            match end.await? {
                End::Copied(copied) if copied == total => {}
                End::Copied(_) => return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into()),
                End::Cancelled => return Ok(Outcome::Cancelled),
                End::Paused(_) => {
                    let source = Source {
                        size: total,
                        modified: None,
                    };
                    return Ok(paused(Part::Here(part.clone()), source));
                }
            }
            answer(&mut program.output).await?;
            keep_part(&part, target, to, mode).await?;
            Ok(Outcome::Done)
        };
        let result = tokio::select! {
            () = control.cancel.cancelled() => Ok(Outcome::Cancelled),
            result = copying => result,
        };
        if !matches!(result, Ok(Outcome::Done)) {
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
        let sending = async {
            self.remove(&part).await?;
            self.send(&mut source, data.len(), &new, control, progress)
                .await
        };
        let sent = tokio::select! {
            () = control.cancel.cancelled() => Ok(End::Cancelled),
            sent = sending => sent,
        };
        let result = match sent {
            Ok(End::Copied(_)) => self.put(&there, &new, exists).await,
            Ok(End::Cancelled) => Ok(Outcome::Cancelled),
            Ok(End::Paused(_)) => Ok(paused(Part::There(part.clone()), local_source(&data))),
            Err(error) => Err(error),
        };
        if !matches!(result, Ok(Outcome::Done)) {
            let _ = self.remove(&part).await;
        }
        result
    }

    /// `to` is quoted.
    async fn send(
        &self,
        source: &mut fs::File,
        total: u64,
        to: &str,
        control: &Control,
        progress: impl Fn(u64, u64) + Send + Sync,
    ) -> Result<End> {
        let mut program = self.start(&format!("scp -t {to}"))?;
        let sending = async {
            answer(&mut program.output).await?;
            let header = format!("C{PRIVATE:04o} {total} file\n");
            program.input.write_all(header.as_bytes()).await?;
            answer(&mut program.output).await?;
            let mut source = source.take(total);
            let end = copy(&mut source, &mut program.input, 0, control, |done| {
                progress(done, total);
            });
            let end = end.await?;
            if let End::Copied(copied) = end {
                ensure!(copied == total, "the file became shorter meanwhile");
                program.input.write_all(&[0]).await?;
                answer(&mut program.output).await?;
            }
            Ok(end)
        };
        match sending.await {
            Err(error) if is_end(&error) => Err(explain(program, error).await),
            result => result,
        }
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

fn paused(part: Part, source: Source) -> Outcome {
    Outcome::Paused(Kept {
        part,
        source,
        done: 0,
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

/// The permissions and the size, from a line like `C0644 12 name`.
fn parse_header(line: &str) -> Option<(u32, u64)> {
    let mut parts = line.strip_prefix('C')?.splitn(3, ' ');
    let mode = u32::from_str_radix(parts.next()?, 8).ok()?;
    Some((mode, parts.next()?.parse().ok()?))
}

fn quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}
