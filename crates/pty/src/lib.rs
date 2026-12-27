//! Spawns programs on a pseudo terminal.

#[cfg(unix)]
pub mod adopt;
pub mod integration;

use anyhow::{Context, Result};
use mux_protocol::GridSize;
pub use portable_pty::{Child, ChildKiller, MasterPty};
use portable_pty::{CommandBuilder, PtyPair, PtySize, native_pty_system};
use std::{
    io::{Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};

/// Makes the macOS allocator give freed memory back. Set for the mux, and kept from the programs it
/// runs.
pub const SPACE_EFFICIENT_MALLOC: &str = "MallocSpaceEfficient";

pub struct Pty {
    pub master: Box<dyn MasterPty + Send>,
    pub reader: Box<dyn Read + Send>,
    /// Blocks until `reader` has something to read or has ended. Returns at once on Windows.
    pub wait_for_output: Box<dyn Fn() + Send>,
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
    /// One command line for the shell at `path`, or for the user's login shell.
    Script {
        path: Option<String>,
        script: String,
    },
}

/// What Windows runs unless the user chose a shell. `path` is the value of `PATH`.
#[cfg(any(windows, test))]
fn default_shell(path: &std::ffi::OsStr) -> &'static str {
    let is_there = |name: &&str| std::env::split_paths(path).any(|dir| dir.join(name).exists());
    let shells = ["pwsh.exe", "powershell.exe"];
    shells.into_iter().find(is_there).unwrap_or("cmd.exe")
}

/// Runs as a login shell, as apps started from the desktop lack much of the user's `PATH`.
pub fn script_argv(path: Option<String>, script: &str) -> Vec<String> {
    #[cfg(unix)]
    let path = path.unwrap_or_else(|| CommandBuilder::new_default_prog().get_shell());
    // cmd.exe has its own rules for quotes, so it would not get every command unchanged.
    #[cfg(windows)]
    let path = path
        .or_else(|| Some(default_shell(&std::env::var_os("PATH")?).into()))
        .filter(|path| integration::shell_name(path) != "cmd")
        .unwrap_or_else(|| "powershell.exe".into());
    let args: &[&str] = match &*integration::shell_name(&path) {
        "pwsh" | "powershell" if cfg!(windows) => &["-NoLogo", "-Command"],
        // These take `-l` only alone.
        "csh" | "tcsh" => &["-c"],
        _ => &["-l", "-c"],
    };
    let mut argv = vec![path];
    argv.extend(args.iter().map(|arg| arg.to_string()));
    argv.push(script.into());
    argv
}

fn script_command(path: Option<String>, script: &str) -> CommandBuilder {
    let argv = script_argv(path, script);
    let mut command = CommandBuilder::new(&argv[0]);
    command.args(&argv[1..]);
    if cfg!(unix) {
        command.env("SHELL", &argv[0]);
    }
    command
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
        Program::Script { path, script } => script_command(path, &script),
        Program::Shell { path, scripts: dir } => {
            scripts = dir;
            // Elsewhere, the default program follows it by itself.
            let chosen = env.iter().find(|(key, _)| cfg!(windows) && key == "SHELL");
            let path = chosen.map(|(_, path)| path.clone()).or(path);
            #[cfg(windows)]
            let path = path.or_else(|| Some(default_shell(&std::env::var_os("PATH")?).into()));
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
    // An AppImage sets these for itself. zsh would pass ARGV0 on as the name of every program.
    for key in ["APPDIR", "APPIMAGE", "ARGV0", "OWD"] {
        command.env_remove(key);
    }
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
        #[cfg(not(unix))]
        let shell = command
            .get_argv()
            .first()
            .map(|shell| shell.to_string_lossy().into_owned());
        if let Some(shell) = shell {
            integration::inject(&mut command, &shell, dir);
        }
    }

    let pair = open(pty_size(size)).context("could not open a pseudo terminal")?;
    let child = pair
        .slave
        .spawn_command(command)
        .context("could not start the program")?;
    Ok(Pty {
        wait_for_output: output_waiter(&*pair.master)?,
        reader: pair.master.try_clone_reader()?,
        writer: pair.master.take_writer()?,
        master: pair.master,
        child,
    })
}

#[cfg(unix)]
fn output_waiter(master: &dyn MasterPty) -> Result<Box<dyn Fn() + Send>> {
    use rustix::{
        event::{PollFd, PollFlags, poll},
        io::retry_on_intr,
    };
    let fd = master
        .as_raw_fd()
        .context("the terminal has no descriptor")?;
    // SAFETY: `master` keeps it open during this call.
    let fd = unsafe { std::os::fd::BorrowedFd::borrow_raw(fd) }.try_clone_to_owned()?;
    Ok(Box::new(move || {
        // After an error, the read that follows waits or fails itself.
        let _ = retry_on_intr(|| poll(&mut [PollFd::new(&fd, PollFlags::IN)], None));
    }))
}

#[cfg(not(unix))]
fn output_waiter(_: &dyn MasterPty) -> Result<Box<dyn Fn() + Send>> {
    Ok(Box::new(|| {}))
}

/// macOS now and then fails to open a pseudo terminal while other programs open theirs, so this
/// tries a few times.
fn open(size: PtySize) -> Result<PtyPair> {
    let system = native_pty_system();
    for _ in 0..4 {
        if let Ok(pair) = system.openpty(size) {
            return Ok(pair);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    system.openpty(size)
}

pub fn resize(master: &dyn MasterPty, size: GridSize) -> Result<()> {
    master.resize(pty_size(size))
}

/// Whether a program reads a line without showing it, as for a password. Shells and editors turn
/// the echo off too, but read single keys.
#[cfg(unix)]
pub fn reads_secret(master: &dyn MasterPty) -> bool {
    use rustix::termios::{LocalModes, tcgetattr};
    let Some(fd) = master.as_raw_fd() else {
        return false;
    };
    // SAFETY: the descriptor stays open as long as `master`.
    let fd = unsafe { std::os::fd::BorrowedFd::borrow_raw(fd) };
    tcgetattr(fd).is_ok_and(|modes| {
        let modes = modes.local_modes;
        modes.contains(LocalModes::ICANON) && !modes.contains(LocalModes::ECHO)
    })
}

/// Windows does not tell.
#[cfg(not(unix))]
pub fn reads_secret(_: &dyn MasterPty) -> bool {
    false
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

/// The name of the program that has the terminal, which the system cuts off after 15 or 16 bytes.
/// `None` where that is unknown, as when the first program of a pipeline has already ended.
pub fn foreground_name(master: &dyn MasterPty) -> Option<String> {
    process_name(foreground(master)?)
}

/// The arguments of the program that has the terminal, its name included. `None` where unknown.
pub fn foreground_args(master: &dyn MasterPty) -> Option<Vec<String>> {
    process_args(foreground(master)?)
}

#[cfg(target_os = "macos")]
fn process_args(pid: u32) -> Option<Vec<String>> {
    let mut query = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid.try_into().ok()?];
    let mut read = |buffer: *mut libc::c_void, size: &mut usize| {
        let len = query.len() as libc::c_uint;
        // SAFETY: the callers pass a buffer as large as the size says, or none to learn the size.
        let result = unsafe {
            libc::sysctl(
                query.as_mut_ptr(),
                len,
                buffer,
                size,
                std::ptr::null_mut(),
                0,
            )
        };
        result == 0
    };
    let mut size = 0;
    if !read(std::ptr::null_mut(), &mut size) {
        return None;
    }
    let mut buffer = vec![0_u8; size];
    if !read(buffer.as_mut_ptr().cast(), &mut size) {
        return None;
    }
    // The number of arguments, the path of the program, zeros, the arguments, the environment.
    let (count, rest) = buffer.get(..size)?.split_first_chunk()?;
    let count = usize::try_from(i32::from_ne_bytes(*count)).ok()?;
    let rest = &rest[rest.iter().position(|byte| *byte == 0)?..];
    let rest = &rest[rest.iter().position(|byte| *byte != 0)?..];
    let args = rest.split(|byte| *byte == 0).take(count);
    Some(
        args.map(|arg| String::from_utf8_lossy(arg).into())
            .collect(),
    )
}

#[cfg(target_os = "linux")]
fn process_args(pid: u32) -> Option<Vec<String>> {
    let args = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    let args = args.strip_suffix(b"\0")?.split(|byte| *byte == 0);
    Some(
        args.map(|arg| String::from_utf8_lossy(arg).into())
            .collect(),
    )
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn process_args(_: u32) -> Option<Vec<String>> {
    None
}

#[cfg(target_os = "macos")]
fn process_name(pid: u32) -> Option<String> {
    let pid = pid.try_into().ok()?;
    let size = size_of::<libc::proc_bsdshortinfo>() as libc::c_int;
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdshortinfo>::zeroed();
    // Unlike `proc_name`, this also works for programs of other users, such as sudo.
    // SAFETY: the buffer is as large as the size says.
    let read = unsafe {
        let buffer = info.as_mut_ptr().cast();
        libc::proc_pidinfo(pid, libc::PROC_PIDT_SHORTBSDINFO, 0, buffer, size)
    };
    if read != size {
        return None;
    }
    // SAFETY: the call filled all of it, and any bytes are valid in its integers.
    let info = unsafe { info.assume_init() };
    let name = info.pbsi_comm.iter().map(|byte| *byte as u8);
    let name: Vec<u8> = name.take_while(|byte| *byte != 0).collect();
    Some(String::from_utf8_lossy(&name).into_owned())
}

#[cfg(target_os = "linux")]
fn process_name(pid: u32) -> Option<String> {
    let name = std::fs::read_to_string(format!("/proc/{pid}/comm")).ok()?;
    Some(name.trim_end_matches('\n').into())
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn process_name(_: u32) -> Option<String> {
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

#[cfg(test)]
mod shell_tests {
    use super::*;

    #[test]
    fn windows_prefers_the_newest_powershell() {
        let dir = std::env::temp_dir().join(format!("nt-default-shell-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(default_shell(dir.as_os_str()), "cmd.exe");
        for name in ["powershell.exe", "pwsh.exe"] {
            std::fs::write(dir.join(name), "").unwrap();
            assert_eq!(default_shell(dir.as_os_str()), name);
        }
        std::fs::remove_dir_all(&dir).unwrap();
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
