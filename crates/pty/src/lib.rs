//! Spawns programs on a pseudo terminal.

pub mod integration;

use anyhow::{Context, Result};
use mux_protocol::GridSize;
pub use portable_pty::{Child, ChildKiller, MasterPty};
use portable_pty::{CommandBuilder, PtySize, native_pty_system};
use std::{
    io::{Read, Write},
    path::{Path, PathBuf},
};

/// Makes the macOS allocator give freed memory back. Set for the mux, and kept from the programs it
/// runs.
pub const SPACE_EFFICIENT_MALLOC: &str = "MallocSpaceEfficient";

pub struct Pty {
    pub master: Box<dyn MasterPty + Send>,
    pub reader: Box<dyn Read + Send>,
    pub writer: Box<dyn Write + Send>,
    pub child: Box<dyn Child + Send + Sync>,
}

pub enum Program<'a> {
    Command(Vec<String>),
    Shell {
        /// The full path, or `None` for the user's login shell.
        path: Option<String>,
        /// Where `integration::install` put the scripts, unless the shell should run without.
        scripts: Option<&'a Path>,
    },
}

pub fn spawn(
    program: Program,
    cwd: Option<PathBuf>,
    env: &[(String, String)],
    size: GridSize,
) -> Result<Pty> {
    let mut scripts = None;
    let mut command = match program {
        Program::Command(argv) => {
            anyhow::ensure!(!argv.is_empty(), "command is empty");
            CommandBuilder::from_argv(argv.into_iter().map(Into::into).collect())
        }
        Program::Shell { path, scripts: dir } => {
            scripts = dir;
            match path {
                Some(path) if cfg!(windows) => CommandBuilder::new(path),
                path => {
                    let mut command = CommandBuilder::new_default_prog();
                    // Decides which login shell runs, unless `env` has its own value.
                    if let Some(path) = path {
                        command.env("SHELL", path);
                    }
                    command
                }
            }
        }
    };
    if let Some(cwd) = cwd {
        command.cwd(cwd);
    }
    command.env_remove(SPACE_EFFICIENT_MALLOC);
    command.env("TERM", "xterm-256color");
    command.env("COLORTERM", "truecolor");
    command.env("TERM_PROGRAM", "null-term");
    command.env("TERM_PROGRAM_VERSION", env!("CARGO_PKG_VERSION"));
    // Apps started from Finder get no locale, which breaks non-ASCII input in shells.
    if cfg!(target_os = "macos")
        && ["LC_ALL", "LC_CTYPE", "LANG"]
            .iter()
            .all(|key| std::env::var_os(key).is_none())
    {
        command.env("LANG", "en_US.UTF-8");
    }
    for (key, value) in env {
        command.env(key, value);
    }
    if let Some(dir) = scripts {
        #[cfg(unix)]
        let shell = Some(command.get_shell());
        // Without a configured shell this is cmd.exe, which has no script.
        #[cfg(not(unix))]
        let shell = command
            .get_argv()
            .first()
            .map(|shell| shell.to_string_lossy().into_owned());
        if let Some(shell) = shell {
            integration::inject(&mut command, &shell, dir);
        }
    }

    let pair = native_pty_system()
        .openpty(pty_size(size))
        .context("could not open a pseudo terminal")?;
    let child = pair
        .slave
        .spawn_command(command)
        .context("could not start the program")?;
    Ok(Pty {
        reader: pair.master.try_clone_reader()?,
        writer: pair.master.take_writer()?,
        master: pair.master,
        child,
    })
}

pub fn resize(master: &dyn MasterPty, size: GridSize) -> Result<()> {
    master.resize(pty_size(size))
}

/// The process group that has the terminal. A shell takes it back when a command ends.
#[cfg(unix)]
pub fn foreground(master: &dyn MasterPty) -> Option<u32> {
    master.process_group_leader()?.try_into().ok()
}

// shortcut: unknown on Windows, so commands started from a shell there close without asking.
// Look for the shell's child processes when Windows support is finished (S3).
#[cfg(not(unix))]
pub fn foreground(_: &dyn MasterPty) -> Option<u32> {
    None
}

fn pty_size(size: GridSize) -> PtySize {
    PtySize {
        rows: size.rows,
        cols: size.cols,
        pixel_width: size.cols.saturating_mul(size.cell_px.0),
        pixel_height: size.rows.saturating_mul(size.cell_px.1),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn program_sees_the_terminal_size_and_environment() {
        let argv = ["/bin/sh", "-c", "stty size; echo $TERM $EXTRA"];
        let mut pty = spawn(
            Program::Command(argv.map(String::from).to_vec()),
            None,
            &[("EXTRA".into(), "yes".into())],
            GridSize {
                cols: 91,
                rows: 17,
                cell_px: (8, 16),
            },
        )
        .unwrap();
        let mut output = Vec::new();
        // Linux reports EIO instead of EOF once the program exits.
        let _ = pty.reader.read_to_end(&mut output);
        assert!(pty.child.wait().unwrap().success());
        let output = String::from_utf8(output).unwrap();
        assert!(output.contains("17 91"), "{output:?}");
        assert!(output.contains("xterm-256color yes"), "{output:?}");
    }
}
