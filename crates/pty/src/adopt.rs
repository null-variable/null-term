//! Goes on with a program that this process started before it replaced itself by `exec`.
//!
//! The process stays the parent of the program that way, and so learns its exit code. Descriptors
//! sent to another process would not allow that.

use crate::{Pty, output_waiter};
use anyhow::{Context, Result};
use portable_pty::{Child, ChildKiller, ExitStatus, MasterPty, PtySize};
use rustix::{
    io::{FdFlags, fcntl_setfd, retry_on_intr},
    process::{Pid, Signal, WaitOptions, kill_process, waitpid},
    termios::{Winsize, tcgetpgrp, tcgetwinsize, tcsetwinsize},
};
use std::{
    fs::File,
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd},
        unix::process::ExitStatusExt,
    },
    path::PathBuf,
};

/// Sets whether the terminal stays open across `exec`, and returns its descriptor.
pub fn keep_open(master: &dyn MasterPty, keep: bool) -> Result<RawFd> {
    let fd = master
        .as_raw_fd()
        .context("the terminal has no descriptor")?;
    // SAFETY: `master` keeps it open during this call.
    let borrowed = unsafe { BorrowedFd::borrow_raw(fd) };
    let flags = if keep {
        FdFlags::empty()
    } else {
        FdFlags::CLOEXEC
    };
    fcntl_setfd(borrowed, flags)?;
    Ok(fd)
}

/// Takes over the terminal and the child process that the program before `exec` had.
///
/// # Safety
///
/// `fd` must be open, and nothing else may own it.
pub unsafe fn adopt(fd: RawFd, pid: u32) -> Result<Pty> {
    // SAFETY: the caller promises it.
    let master = Master(unsafe { OwnedFd::from_raw_fd(fd) });
    // Programs started from now on must not inherit it.
    keep_open(&master, false)?;
    let pid = pid.try_into().ok().and_then(Pid::from_raw);
    let pid = pid.context("not a process id")?;
    Ok(Pty {
        wait_for_output: output_waiter(&master)?,
        reader: master.try_clone_reader()?,
        writer: master.take_writer()?,
        master: Box::new(master),
        child: Box::new(Adopted(pid)),
    })
}

struct Master(OwnedFd);

impl MasterPty for Master {
    fn resize(&self, size: PtySize) -> Result<()> {
        let size = Winsize {
            ws_row: size.rows,
            ws_col: size.cols,
            ws_xpixel: size.pixel_width,
            ws_ypixel: size.pixel_height,
        };
        Ok(tcsetwinsize(&self.0, size)?)
    }

    fn get_size(&self) -> Result<PtySize> {
        let size = tcgetwinsize(&self.0)?;
        Ok(PtySize {
            rows: size.ws_row,
            cols: size.ws_col,
            pixel_width: size.ws_xpixel,
            pixel_height: size.ws_ypixel,
        })
    }

    fn try_clone_reader(&self) -> Result<Box<dyn Read + Send>> {
        Ok(Box::new(File::from(self.0.try_clone()?)))
    }

    fn take_writer(&self) -> Result<Box<dyn Write + Send>> {
        Ok(Box::new(File::from(self.0.try_clone()?)))
    }

    fn process_group_leader(&self) -> Option<i32> {
        Some(tcgetpgrp(&self.0).ok()?.as_raw_nonzero().get())
    }

    fn as_raw_fd(&self) -> Option<RawFd> {
        Some(self.0.as_raw_fd())
    }

    fn tty_name(&self) -> Option<PathBuf> {
        None
    }
}

#[derive(Debug)]
struct Adopted(Pid);

impl Adopted {
    fn wait_with(&self, options: WaitOptions) -> io::Result<Option<ExitStatus>> {
        let waited = retry_on_intr(|| waitpid(Some(self.0), options))?;
        Ok(waited.map(|(_, status)| std::process::ExitStatus::from_raw(status.as_raw()).into()))
    }
}

impl Child for Adopted {
    fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        self.wait_with(WaitOptions::NOHANG)
    }

    fn wait(&mut self) -> io::Result<ExitStatus> {
        let status = self.wait_with(WaitOptions::empty())?;
        status.ok_or_else(|| io::ErrorKind::WouldBlock.into())
    }

    fn process_id(&self) -> Option<u32> {
        self.0.as_raw_nonzero().get().try_into().ok()
    }
}

impl ChildKiller for Adopted {
    /// Hangs up, as for the programs that `spawn` starts.
    fn kill(&mut self) -> io::Result<()> {
        Ok(kill_process(self.0, Signal::HUP)?)
    }

    fn clone_killer(&self) -> Box<dyn ChildKiller + Send + Sync> {
        Box::new(Self(self.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Program, foreground, resize, spawn};
    use mux_protocol::GridSize;
    use std::os::fd::IntoRawFd;

    const SIZE: GridSize = GridSize {
        cols: 80,
        rows: 24,
        cell_px: (8, 16),
    };

    /// Drops everything that came from `spawn`, except for a copy of the descriptor.
    fn respawn(script: &str) -> Pty {
        let argv = ["/bin/sh", "-c", script].map(String::from).to_vec();
        let mut pty = spawn(Program::Command(argv), None, &[], SIZE).unwrap();
        // Waits for the script, as dropping the writer sends an end of file to the program.
        let mut ready = [0; 5];
        pty.reader.read_exact(&mut ready).unwrap();
        assert_eq!(&ready, b"ready");
        let fd = keep_open(&*pty.master, true).unwrap();
        // SAFETY: `pty.master` keeps it open.
        let copy = unsafe { BorrowedFd::borrow_raw(fd) }.try_clone_to_owned();
        let pid = pty.child.process_id().unwrap();
        // As with `exec`, the writer does not get to say goodbye.
        std::mem::forget(pty.writer);
        // SAFETY: the copy belongs to nothing else.
        unsafe { adopt(copy.unwrap().into_raw_fd(), pid) }.unwrap()
    }

    #[test]
    fn an_adopted_program_goes_on() {
        let mut pty = respawn("printf ready; read line; echo got $line; stty size; exit 7");
        assert_eq!(foreground(&*pty.master), pty.child.process_id());
        let size = GridSize {
            cols: 91,
            rows: 17,
            ..SIZE
        };
        resize(&*pty.master, size).unwrap();
        assert_eq!(pty.master.get_size().unwrap().cols, 91);
        assert!(pty.child.try_wait().unwrap().is_none());
        pty.writer.write_all(b"hello\n").unwrap();
        let mut output = Vec::new();
        // Linux reports EIO instead of EOF once the program exits.
        let _ = pty.reader.read_to_end(&mut output);
        let output = String::from_utf8(output).unwrap();
        assert!(output.contains("got hello"), "{output:?}");
        assert!(output.contains("17 91"), "{output:?}");
        assert_eq!(pty.child.wait().unwrap().exit_code(), 7);
    }

    #[test]
    fn an_adopted_program_can_be_ended() {
        let mut pty = respawn("printf ready; read line");
        pty.child.clone_killer().kill().unwrap();
        assert!(!pty.child.wait().unwrap().success());
    }
}
