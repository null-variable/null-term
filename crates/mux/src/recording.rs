//! Keeps what a pane shows in a file: asciicast v2, with a marker where a shell command ended.
//! What the user types is only in there as far as programs show it.

mod export;

pub use export::export_recording;

use crate::{Mux, io_error, pane::Pane};
use jiff::{SignedDuration, Timestamp};
use mux_protocol::{Event, GridSize, MuxError, RecordingSettings};
use serde_json::{Value, json};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, ErrorKind, Write},
    path::{Path, PathBuf},
};

const EXTENSION: &str = "cast";

fn dir(socket: &Path) -> PathBuf {
    socket.with_extension("recordings")
}

/// The recordings of the mux at `socket` and when they ended, the latest first.
pub fn recordings(socket: &Path) -> io::Result<Vec<(Timestamp, PathBuf)>> {
    let files = list(&dir(socket))?.into_iter().rev();
    Ok(files.map(|(time, _, path)| (time, path)).collect())
}

/// Whether a pane that goes from one folder to another enters one that is recorded.
pub fn enters(settings: &RecordingSettings, from: Option<&Path>, to: &Path) -> bool {
    let options = glob::MatchOptions {
        require_literal_separator: true,
        ..glob::MatchOptions::new()
    };
    let contains = |pattern: &glob::Pattern, folder: &Path| {
        let mut all = folder.ancestors();
        all.any(|folder| pattern.matches_path_with(folder, options))
    };
    let patterns = settings.folders.iter();
    patterns
        .filter_map(|pattern| glob::Pattern::new(pattern).ok())
        .any(|pattern| contains(&pattern, to) && !from.is_some_and(|from| contains(&pattern, from)))
}

impl Mux {
    /// Runs `change` with the recording of a pane, if there is one, and ends that if it fails. What
    /// changes the terminal has to happen in here, for the recording to have it exactly once.
    pub fn record<T>(
        &self,
        pane: &Pane,
        change: impl FnOnce(Option<&mut Recording>) -> (T, io::Result<()>),
    ) -> T {
        let mut recording = pane.recording.lock().unwrap();
        let (result, recorded) = change(recording.as_mut());
        if let Err(error) = recorded {
            *recording = None;
            drop(recording);
            eprintln!("the recording of pane {} ended: {error}", pane.id);
            self.recording_changed(pane);
        }
        result
    }

    /// Starts a recording if the settings want one.
    pub fn record_unasked(&self, pane: &Pane, is_wanted: impl FnOnce(&RecordingSettings) -> bool) {
        if !is_wanted(&self.state.lock().unwrap().settings.recording) {
            return;
        }
        if let Err(error) = self.start_recording(pane) {
            eprintln!("could not record pane {}: {error}", pane.id);
        }
    }

    pub fn start_recording(&self, pane: &Pane) -> Result<(), MuxError> {
        let dir = dir(&self.socket);
        let (panes, kept, max_bytes) = {
            let state = self.state.lock().unwrap();
            let settings = &state.settings.recording;
            let kept = SignedDuration::from_hours(i64::from(settings.keep_days) * 24);
            let max_bytes = u64::from(settings.max_megabytes) * 1024 * 1024;
            let panes: Vec<_> = state.panes.values().cloned().collect();
            (panes, kept, max_bytes)
        };
        let active: Vec<_> = panes
            .iter()
            .filter_map(|pane| pane.recording_file())
            .collect();
        if let Err(error) = prune(&dir, Timestamp::now(), kept, max_bytes, &active) {
            eprintln!("could not remove old recordings: {error}");
        }
        {
            let mut recording = pane.recording.lock().unwrap();
            if recording.is_some() {
                return Ok(());
            }
            let (size, screen) = {
                let mut term = pane.term.lock();
                (term.size(), term.redraw())
            };
            let name = pane.id.to_string();
            *recording =
                Some(Recording::start(&dir, &name, size, &screen, max_bytes).map_err(io_error)?);
        }
        self.recording_changed(pane);
        Ok(())
    }

    pub fn stop_recording(&self, pane: &Pane) {
        let stopped = pane.recording.lock().unwrap().take();
        if stopped.is_some() {
            self.recording_changed(pane);
        }
    }

    fn recording_changed(&self, pane: &Pane) {
        let file = pane.recording_file();
        let pane = pane.id;
        self.broadcast(Event::RecordingChanged { pane, file });
    }
}

impl Pane {
    pub fn recording_file(&self) -> Option<PathBuf> {
        let recording = self.recording.lock().unwrap();
        recording.as_ref().map(|recording| recording.path.clone())
    }
}

pub struct Recording {
    file: File,
    path: PathBuf,
    size: u64,
    max_bytes: u64,
    started: Timestamp,
    /// The time of the last entry in seconds. A clock that is set back must not turn it back.
    last: f64,
    /// The start of a character whose end has yet to arrive.
    partial: Vec<u8>,
}

/// What the mux that replaces this one needs to go on with a recording.
#[cfg(unix)]
#[derive(serde::Serialize, serde::Deserialize)]
pub struct SavedRecording {
    path: PathBuf,
    max_bytes: u64,
    started_ms: i64,
    last: f64,
    partial: Vec<u8>,
}

impl Recording {
    /// `screen` is what the pane shows already, as output that would draw it.
    pub fn start(
        dir: &Path,
        name: &str,
        size: GridSize,
        screen: &str,
        max_bytes: u64,
    ) -> io::Result<Self> {
        create_dir(dir)?;
        let started = Timestamp::now();
        let time = started.strftime("%Y%m%d-%H%M%S-%3f");
        let path = dir.join(format!("{time}-{name}.{EXTENSION}"));
        let mut options = OpenOptions::new();
        options.create_new(true).append(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut recording = Self {
            file: options.open(&path)?,
            path,
            size: 0,
            max_bytes,
            started,
            last: 0.0,
            partial: Vec::new(),
        };
        recording.write(&json!({
            "version": 2,
            "width": size.cols,
            "height": size.rows,
            "timestamp": started.as_second(),
            "env": { "TERM": "xterm-256color" },
        }))?;
        if !screen.is_empty() {
            recording.entry("o", screen)?;
        }
        Ok(recording)
    }

    pub fn output(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.partial.extend_from_slice(bytes);
        let whole = match std::str::from_utf8(&self.partial) {
            // Only the end can still become a character.
            Err(error) if error.error_len().is_none() => error.valid_up_to(),
            Err(_) => {
                let from = self.partial.len().saturating_sub(3);
                let cut = (from..self.partial.len()).find(|&at| {
                    let end = std::str::from_utf8(&self.partial[at..]);
                    end.is_err_and(|error| error.valid_up_to() == 0 && error.error_len().is_none())
                });
                cut.unwrap_or(self.partial.len())
            }
            Ok(text) => text.len(),
        };
        let rest = self.partial.split_off(whole);
        let whole = std::mem::replace(&mut self.partial, rest);
        if whole.is_empty() {
            return Ok(());
        }
        self.entry("o", &String::from_utf8_lossy(&whole))
    }

    pub fn resize(&mut self, size: GridSize) -> io::Result<()> {
        self.entry("r", &format!("{}x{}", size.cols, size.rows))
    }

    /// `command` is empty if the shell does not tell.
    pub fn command_ended(&mut self, command: &str) -> io::Result<()> {
        self.entry("m", command)
    }

    fn entry(&mut self, kind: &str, data: &str) -> io::Result<()> {
        let elapsed = Timestamp::now().duration_since(self.started);
        self.last = self.last.max(elapsed.as_secs_f64());
        self.write(&json!([self.last, kind, data]))
    }

    /// Nothing is held back, so a mux that is replaced or killed loses no entry.
    fn write(&mut self, entry: &Value) -> io::Result<()> {
        let line = format!("{entry}\n");
        self.size += line.len() as u64;
        if self.size > self.max_bytes {
            return Err(io::Error::other("it is too large"));
        }
        self.file.write_all(line.as_bytes())
    }

    #[cfg(unix)]
    pub fn save(&self) -> SavedRecording {
        SavedRecording {
            path: self.path.clone(),
            max_bytes: self.max_bytes,
            started_ms: self.started.as_millisecond(),
            last: self.last,
            partial: self.partial.clone(),
        }
    }

    #[cfg(unix)]
    pub fn restore(saved: SavedRecording) -> io::Result<Self> {
        let file = OpenOptions::new().append(true).open(&saved.path)?;
        let started = Timestamp::from_millisecond(saved.started_ms).map_err(io::Error::other)?;
        Ok(Self {
            size: file.metadata()?.len(),
            file,
            path: saved.path,
            max_bytes: saved.max_bytes,
            started,
            last: saved.last,
            partial: saved.partial,
        })
    }
}

fn create_dir(dir: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(dir)
}

/// The time of the last entry, the size and the path of each recording, the oldest first.
fn list(dir: &Path) -> io::Result<Vec<(Timestamp, u64, PathBuf)>> {
    let entries = match fs::read_dir(dir) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        entries => entries?,
    };
    let mut files = Vec::new();
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        if path
            .extension()
            .is_some_and(|extension| extension == EXTENSION)
        {
            let data = entry.metadata()?;
            if let Ok(time) = Timestamp::try_from(data.modified()?) {
                files.push((time, data.len(), path));
            }
        }
    }
    files.sort();
    Ok(files)
}

/// Removes recordings that are older than `kept`, then the oldest ones until the rest fits into
/// `max_bytes`. Those in `active` stay.
pub fn prune(
    dir: &Path,
    now: Timestamp,
    kept: SignedDuration,
    max_bytes: u64,
    active: &[PathBuf],
) -> io::Result<()> {
    let files = list(dir)?;
    let mut total: u64 = files.iter().map(|(_, size, _)| size).sum();
    for (time, size, path) in files {
        let is_old = now.duration_since(time) >= kept;
        if (is_old || total > max_bytes) && !active.contains(&path) {
            fs::remove_file(path)?;
            total -= size;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIZE: GridSize = GridSize {
        cols: 80,
        rows: 24,
        cell_px: (8, 16),
    };

    fn empty_dir(name: &str) -> PathBuf {
        let name = format!("nt-recording-{name}-{}", std::process::id());
        let dir = std::env::temp_dir().join(name);
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn lines(path: &Path) -> Vec<Value> {
        let text = fs::read_to_string(path).unwrap();
        let parse = |line| serde_json::from_str(line).unwrap();
        text.lines().map(parse).collect()
    }

    #[test]
    fn entries_follow_the_asciicast_format() {
        let dir = empty_dir("format");
        let mut recording = Recording::start(&dir, "1", SIZE, "$ ", 1024).unwrap();
        let text = "한\u{1b}[0m".as_bytes();
        recording.output(&text[..2]).unwrap();
        recording.output(&text[2..]).unwrap();
        recording.output(b"a\xffb\xed").unwrap();
        recording.output(b"\x95\x9c").unwrap();
        let size = GridSize { cols: 100, ..SIZE };
        recording.resize(size).unwrap();
        recording.command_ended("make").unwrap();

        let lines = lines(&recording.path);
        assert_eq!(lines[0]["version"], 2);
        assert_eq!(lines[0]["width"], 80);
        assert_eq!(lines[0]["height"], 24);
        let entries: Vec<_> = lines[1..]
            .iter()
            .map(|entry| (entry[1].as_str().unwrap(), entry[2].as_str().unwrap()))
            .collect();
        let expected = [
            ("o", "$ "),
            ("o", "한\u{1b}[0m"),
            ("o", "a\u{fffd}b"),
            ("o", "한"),
            ("r", "100x24"),
            ("m", "make"),
        ];
        assert_eq!(entries, expected);
        let times: Vec<_> = lines[1..].iter().map(|entry| entry[0].as_f64()).collect();
        assert!(times.is_sorted());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn old_and_large_recordings_are_removed() {
        let dir = empty_dir("prune");
        let paths = ["a", "b", "c"].map(|name| {
            let recording = Recording::start(&dir, name, SIZE, "", 1024).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(20));
            recording.path
        });
        let other = dir.join("notes.txt");
        fs::write(&other, "x").unwrap();
        let left = || paths.each_ref().map(|path| path.exists());
        let day = SignedDuration::from_hours(24);
        let now = Timestamp::now();

        prune(&dir, now, day, u64::MAX, &[]).unwrap();
        assert_eq!(left(), [true; 3]);
        let listed: Vec<_> = list(&dir).unwrap().into_iter().map(|file| file.2).collect();
        assert_eq!(listed, paths);
        let size = fs::metadata(&paths[0]).unwrap().len();
        prune(&dir, now, day, 2 * size, &paths[..1]).unwrap();
        assert_eq!(left(), [true, false, true], "the first one is active");
        prune(&dir, now + day + day, day, u64::MAX, &paths[..1]).unwrap();
        assert_eq!(left(), [true, false, false]);
        assert!(other.exists());
        fs::remove_dir_all(dir).unwrap();
    }
}
