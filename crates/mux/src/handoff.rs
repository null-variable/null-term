//! Replaces the program of the mux while its sessions go on.
//!
//! The process stays the same, so that it stays the parent of the programs in the panes. It leaves
//! their terminals open and its state in a file for the new program.

use crate::{
    Mux, Settings, State,
    pane::{Pane, SavedPane},
    run_mux,
};
use anyhow::{Context, Result, ensure};
use ipc::Listener;
use mux_protocol::{PaneId, Tab, WindowState};
use rustix::io::{FdFlags, fcntl_setfd};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{Read, Seek, Write},
    os::{
        fd::{AsRawFd, FromRawFd, RawFd},
        unix::{fs::OpenOptionsExt, process::CommandExt},
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

/// The arguments that make a program call `can_resume` with its input, and `resume` with the
/// descriptor that follows. Its `main` has to know them.
const CAN_RESUME: [&str; 2] = ["mux", "--can-resume"];
const RESUME: [&str; 2] = ["mux", "--resume"];

/// Raise with any change to what is saved, that of a terminal included.
const FORMAT: u16 = 1;
/// How long programs may take to read their input, and the parsers to catch up.
const HOLD_LIMIT: Duration = Duration::from_secs(2);
const CHECK_LIMIT: Duration = Duration::from_secs(10);

#[derive(Serialize, Deserialize)]
struct Saved {
    socket: PathBuf,
    listener: [RawFd; 2],
    next_id: u64,
    tabs: Vec<Tab>,
    windows: Vec<WindowState>,
    fallback: Option<Vec<String>>,
    settings: Settings,
    panes: Vec<SavedPane>,
}

impl Mux {
    /// Goes on as `program`, and so returns only if that fails. Nothing has changed then.
    pub(crate) fn hand_off(&self, program: &Path) -> anyhow::Error {
        let panes: Vec<_> = {
            let state = self.state.lock().unwrap();
            state.panes.values().cloned().collect()
        };
        let deadline = Instant::now() + HOLD_LIMIT;
        let held: BTreeMap<_, _> = panes
            .iter()
            .take_while(|pane| pane.hold(self, deadline))
            .map(|pane| (pane.id, pane))
            .collect();
        let error = if held.len() == panes.len() {
            let error = self.replace(program, &held);
            let _ = self.listener.keep_open(false);
            error
        } else {
            anyhow::anyhow!("a program does not read its input")
        };
        for pane in held.values() {
            pane.release();
        }
        error
    }

    fn replace(&self, program: &Path, held: &BTreeMap<PaneId, &Arc<Pane>>) -> anyhow::Error {
        // Kept until the end, so that nothing changes what is saved.
        let state = self.state.lock().unwrap();
        let prepare = || {
            let file = self.save(&state, held)?;
            check(program, &file)?;
            (&file).rewind()?;
            fcntl_setfd(&file, FdFlags::empty())?;
            anyhow::Ok(file)
        };
        match prepare() {
            Ok(file) => Command::new(program)
                .args(RESUME)
                .arg(file.as_raw_fd().to_string())
                .exec()
                .into(),
            Err(error) => error,
        }
    }

    fn save(&self, state: &State, held: &BTreeMap<PaneId, &Arc<Pane>>) -> Result<File> {
        ensure!(
            state.panes.keys().all(|pane| held.contains_key(pane)),
            "a pane has just opened"
        );
        let panes = state.panes.values().map(|pane| pane.save());
        let saved = Saved {
            socket: self.socket.clone(),
            listener: self.listener.keep_open(true)?,
            next_id: state.next_id,
            tabs: state.tabs.clone(),
            windows: state.windows.clone(),
            fallback: state.fallback.clone(),
            settings: state.settings.clone(),
            panes: panes.collect::<Result<_>>()?,
        };
        let path = self.socket.with_extension("state");
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&path)
            .context("could not write the state")?;
        // It has what the terminals show, so nobody else gets to open it.
        fs::remove_file(&path)?;
        file.write_all(&postcard::to_stdvec(&(FORMAT, saved))?)
            .context("could not write the state")?;
        Ok(file)
    }
}

/// Has `program` try to read the state, as there is no way back after the `exec`.
fn check(program: &Path, mut file: &File) -> Result<()> {
    file.rewind()?;
    let mut child = Command::new(program)
        .args(CAN_RESUME)
        .stdin(file.try_clone()?)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("the new version does not start")?;
    let deadline = Instant::now() + CHECK_LIMIT;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            anyhow::bail!("the new version takes too long to read the state");
        }
        thread::sleep(Duration::from_millis(5));
    };
    ensure!(
        status.success(),
        "the new version cannot read the state: {status}"
    );
    Ok(())
}

fn read(mut input: impl Read) -> Result<Saved> {
    let mut bytes = Vec::new();
    input.read_to_end(&mut bytes)?;
    let (format, rest) = postcard::take_from_bytes::<u16>(&bytes)?;
    ensure!(format == FORMAT, "the state has format {format}");
    Ok(postcard::from_bytes(rest)?)
}

/// Fails unless `resume` would be able to go on with this state.
pub fn can_resume(input: impl Read) -> Result<()> {
    read(input)?.panes.iter().try_for_each(SavedPane::check)
}

/// Goes on with the sessions of the mux that this process was before `exec`, like `serve`.
///
/// # Safety
///
/// `state` must be the descriptor that `RESUME` came with, and this be called only once.
pub unsafe fn resume(state: RawFd, grace: Duration) -> Result<()> {
    // SAFETY: the old mux left it open for this call.
    let saved = read(unsafe { File::from_raw_fd(state) })?;
    // SAFETY: as above.
    let listener = unsafe { Listener::adopt(saved.listener) }?;
    let mut state = State {
        next_id: saved.next_id,
        tabs: saved.tabs,
        windows: saved.windows,
        fallback: saved.fallback,
        settings: saved.settings,
        ..State::default()
    };
    let mut starts = Vec::new();
    for pane in saved.panes {
        let id = pane.id;
        // SAFETY: as above.
        match unsafe { Pane::restore(pane) } {
            Ok((pane, start)) => {
                state.panes.insert(id, pane);
                starts.push(start);
            }
            Err(error) => {
                eprintln!("could not go on with pane {id}: {error:#}");
                state.tabs = state.tabs_without(id);
            }
        }
    }
    run_mux(listener, saved.socket, state, grace, |mux| {
        for start in starts {
            start(mux);
        }
    });
    Ok(())
}
