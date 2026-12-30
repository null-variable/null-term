//! Keeps the layout, directories and output of the panes in files, so that the next mux can open
//! them again after this one was cut off, for example by a restart of the computer.

use crate::{
    Mux, Run,
    old::{self, OldTab},
    pane::Pane,
};
use anyhow::{Result, ensure};
use mux_protocol::{FORWARD_HOST, FrameVersion, GridSize, PaneId, Tab, WindowState};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs::{self, DirBuilder, OpenOptions},
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use term::Terminal;

/// Raise with any change to what is saved, that of a terminal included.
const FORMAT: u16 = 7;
/// That of null-term 0.1.0, which differs only in the tabs.
const OLD_FORMAT: u16 = 6;
/// How much a sudden end can lose at most.
const SAVE_INTERVAL: Duration = Duration::from_secs(30);
const LAYOUT: &str = "layout";

pub struct Sessions {
    dir: PathBuf,
    /// What the files of the panes have.
    saved: HashMap<PaneId, FrameVersion>,
    /// Set once the mux ends, after which nothing is to be left behind.
    has_ended: bool,
}

#[derive(Serialize, Deserialize)]
struct Layout<T = Tab> {
    next_id: u64,
    tabs: Vec<T>,
    windows: Vec<WindowState>,
    panes: Vec<SavedPane>,
}

#[derive(Serialize, Deserialize)]
struct SavedPane {
    id: PaneId,
    cwd: Option<PathBuf>,
    size: GridSize,
    /// Whether what it shows comes from another machine.
    is_remote: bool,
}

impl Sessions {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            saved: HashMap::new(),
            has_ended: false,
        }
    }

    pub fn clear(&mut self) {
        self.saved.clear();
        match fs::remove_dir_all(&self.dir) {
            Err(error) if error.kind() != ErrorKind::NotFound => {
                eprintln!("could not remove the saved sessions: {error}");
            }
            _ => {}
        }
    }

    pub fn end(&mut self) {
        self.has_ended = true;
        self.clear();
    }

    fn pane_file(&self, pane: PaneId) -> PathBuf {
        self.dir.join(format!("{pane}.pane"))
    }

    fn save(&mut self, layout: &Layout, panes: &[Arc<Pane>], with_output: bool) -> Result<()> {
        let mut builder = DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.create(&self.dir)?;
        for pane in panes.iter().filter(|_| with_output) {
            let (bytes, version) = {
                let mut term = pane.term.lock();
                if self.saved.get(&pane.id) == Some(&term.version()) {
                    continue;
                }
                (term.save(), term.version())
            };
            write(&self.pane_file(pane.id), &bytes)?;
            self.saved.insert(pane.id, version);
        }
        // Last, so that the files of its panes are there.
        let bytes = postcard::to_stdvec(&(FORMAT, layout))?;
        write(&self.dir.join(LAYOUT), &bytes)?;

        self.saved
            .retain(|id, _| with_output && panes.iter().any(|pane| pane.id == *id));
        for file in fs::read_dir(&self.dir)? {
            let path = file?.path();
            let is_kept = path.file_name().is_some_and(|name| name == LAYOUT)
                || self.saved.keys().any(|id| self.pane_file(*id) == path);
            if !is_kept {
                fs::remove_file(path)?;
            }
        }
        Ok(())
    }

    fn load(&self) -> Result<Option<Layout>> {
        let bytes = match fs::read(self.dir.join(LAYOUT)) {
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            bytes => bytes?,
        };
        let (format, rest) = postcard::take_from_bytes::<u16>(&bytes)?;
        if format == OLD_FORMAT {
            let layout: Layout<OldTab> = postcard::from_bytes(rest)?;
            return Ok(Some(Layout {
                next_id: layout.next_id,
                tabs: old::renew(layout.tabs),
                windows: layout.windows,
                panes: layout.panes,
            }));
        }
        ensure!(format == FORMAT, "they have format {format}");
        Ok(Some(postcard::from_bytes(rest)?))
    }

    /// An empty terminal if the output was not saved.
    fn terminal(&self, pane: &SavedPane) -> Terminal {
        let Ok(bytes) = fs::read(self.pane_file(pane.id)) else {
            return Terminal::new(pane.size);
        };
        let mut term = Terminal::reopen(&bytes).unwrap_or_else(|error| {
            eprintln!("could not read the output of pane {}: {error}", pane.id);
            Terminal::new(pane.size)
        });
        if pane.is_remote {
            term.advance(b"\x1b[2mThe remote session has ended. This is a local shell.\x1b[0m\r\n");
        }
        term
    }
}

/// Replaces the file at once, so that a sudden end leaves the old or the new one.
fn write(path: &Path, bytes: &[u8]) -> Result<()> {
    let new = path.with_extension("new");
    let mut options = OpenOptions::new();
    options.create(true).truncate(true).write(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(&new)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    Ok(fs::rename(&new, path)?)
}

fn without(tabs: Vec<Tab>, pane: PaneId) -> Vec<Tab> {
    let without = |tab: Tab| {
        let layout = tab.layout.without(pane)?;
        Some(Tab { layout, ..tab })
    };
    tabs.into_iter().filter_map(without).collect()
}

impl Mux {
    /// Saves the sessions now and then, and whenever the first GUI comes or the last one leaves,
    /// until the mux ends.
    pub(crate) fn keep_saving(&self) {
        let mut state = self.state.lock().unwrap();
        while !state.stopping {
            let had_gui = state.has_gui();
            (state, _) = self
                .changed
                .wait_timeout_while(state, SAVE_INTERVAL, |state| {
                    !state.stopping && state.has_gui() == had_gui
                })
                .unwrap();
            drop(state);
            if let Err(error) = self.save_sessions() {
                eprintln!("could not save the sessions: {error:#}");
            }
            state = self.state.lock().unwrap();
        }
    }

    fn save_sessions(&self) -> Result<()> {
        // Held until the end, so that nothing is written after the files were removed.
        let mut sessions = self.sessions.lock().unwrap();
        let (mut layout, panes, with_output) = {
            let state = self.state.lock().unwrap();
            if sessions.has_ended || state.stopping || !state.settings.keep_alive {
                return Ok(());
            }
            let layout = Layout {
                next_id: state.next_id,
                tabs: state.tabs.clone(),
                windows: state.windows.clone(),
                panes: Vec::new(),
            };
            let panes: Vec<_> = state.panes.values().cloned().collect();
            (layout, panes, state.settings.restore_scrollback)
        };
        // Neither a program that has ended nor a forwarded port leaves anything to go on with.
        let (panes, others): (Vec<_>, Vec<_>) = panes.into_iter().partition(|pane| {
            let host = pane.host.as_deref();
            pane.ended.borrow().is_none()
                && !host.is_some_and(|host| host.starts_with(FORWARD_HOST))
        });
        for pane in others {
            layout.tabs = without(layout.tabs, pane.id);
        }
        if panes.is_empty() {
            sessions.clear();
            return Ok(());
        }
        layout.panes = panes
            .iter()
            .map(|pane| SavedPane {
                id: pane.id,
                cwd: pane.cwd.lock().unwrap().clone(),
                size: pane.term.lock().size(),
                is_remote: pane.is_remote(),
            })
            .collect();
        sessions.save(&layout, &panes, with_output)
    }

    /// Opens the saved panes again, all with a new shell. Do not hold the state lock.
    pub(crate) fn restore_sessions(self: &Arc<Self>, sessions: &Sessions) {
        let layout = match sessions.load() {
            Ok(Some(layout)) => layout,
            Ok(None) => return,
            Err(error) => {
                eprintln!("could not read the saved sessions: {error:#}");
                return;
            }
        };
        let mut tabs = layout.tabs;
        let mut opened = Vec::new();
        for saved in layout.panes {
            // It may be gone, or on a disk that is.
            let cwd = saved.cwd.clone().filter(|cwd| cwd.is_dir());
            match self.launch(
                saved.id,
                Run::Shell,
                cwd.clone(),
                None,
                Vec::new(),
                saved.size,
            ) {
                Ok((origin, pty)) => {
                    let token = origin.token.clone();
                    let (pane, start) = Pane::new(origin, sessions.terminal(&saved), pty, None);
                    *pane.cwd.lock().unwrap() = cwd;
                    opened.push((pane, start, token));
                }
                Err(error) => {
                    eprintln!("could not open pane {} again: {error}", saved.id);
                    tabs = without(tabs, saved.id);
                }
            }
        }
        let mut state = self.state.lock().unwrap();
        state.next_id = state.next_id.max(layout.next_id);
        state.tabs = tabs;
        state.windows = layout.windows;
        let mut starts = Vec::new();
        for (pane, start, token) in opened {
            state.keep_pane(pane);
            state.starting.retain(|other| *other != token);
            starts.push(start);
        }
        state.announce_layout();
        drop(state);
        self.changed.notify_all();
        for start in starts {
            start(self);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sessions_of_the_first_release_are_read() {
        let dir = std::env::temp_dir().join(format!("nt-old-sessions-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let sessions = Sessions::new(dir.clone());
        let layout = Layout {
            next_id: 6,
            tabs: vec![old::tab()],
            windows: Vec::new(),
            panes: Vec::new(),
        };
        let bytes = postcard::to_stdvec(&(OLD_FORMAT, layout)).unwrap();
        fs::write(dir.join(LAYOUT), bytes).unwrap();
        let layout = sessions.load().unwrap().unwrap();
        assert_eq!(layout.next_id, 6);
        assert_eq!(layout.tabs, old::renew(vec![old::tab()]));
        fs::remove_dir_all(&dir).unwrap();
    }
}
