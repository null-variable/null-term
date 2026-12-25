//! Keeps a record of what agents did and who allowed it, one JSON object per line.

use jiff::{SignedDuration, Timestamp};
use mux_protocol::{PaneId, Subject};
use serde_json::{Value, json};
use std::{
    fs::{self, OpenOptions},
    io::{self, ErrorKind, Write},
    path::{Path, PathBuf},
    sync::Mutex,
};

const KEPT: SignedDuration = SignedDuration::from_hours(30 * 24);
const PRUNE_INTERVAL: SignedDuration = SignedDuration::from_hours(24);

pub struct Log {
    path: PathBuf,
    /// When old entries were last removed.
    pruned: Mutex<Option<Timestamp>>,
}

impl Log {
    pub fn new(path: PathBuf) -> Self {
        let pruned = Mutex::default();
        Self { path, pruned }
    }

    /// `detail` must have no secrets.
    pub fn record(
        &self,
        tool: &'static str,
        from: Subject,
        pane: Option<PaneId>,
        detail: String,
    ) -> Record<'_> {
        Record {
            log: self,
            tool,
            from,
            pane,
            detail,
            decision: "deny",
            source: "cancelled",
        }
    }

    fn write(&self, now: Timestamp, entry: &Value) -> io::Result<()> {
        let mut pruned = self.pruned.lock().unwrap();
        if pruned.is_none_or(|last| now.duration_since(last) >= PRUNE_INTERVAL) {
            prune(&self.path, now)?;
            *pruned = Some(now);
        }
        append(&self.path, &format!("{entry}\n"))
    }
}

/// Is written when dropped, so that calls which are cancelled leave an entry too.
pub struct Record<'a> {
    log: &'a Log,
    tool: &'static str,
    from: Subject,
    /// The pane it is about, if there is one.
    pane: Option<PaneId>,
    detail: String,
    decision: &'static str,
    source: &'static str,
}

impl Record<'_> {
    pub fn end(mut self, decision: &'static str, source: &'static str) {
        self.decision = decision;
        self.source = source;
    }
}

impl Drop for Record<'_> {
    fn drop(&mut self) {
        let now = Timestamp::now();
        let from = match &self.from {
            Subject::Pane(pane) => json!(pane),
            Subject::Client(name) => json!(name),
            Subject::Chat(chat) => json!({ "chat": chat }),
        };
        let entry = json!({
            "time": now.to_string(),
            "from": from,
            "tool": self.tool,
            "pane": self.pane,
            "detail": self.detail,
            "decision": self.decision,
            "source": self.source,
        });
        if let Err(error) = self.log.write(now, &entry) {
            eprintln!("could not write the audit log: {error}");
        }
    }
}

fn append(path: &Path, text: &str) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)?.write_all(text.as_bytes())
}

fn prune(path: &Path, now: Timestamp) -> io::Result<()> {
    let old = match fs::read(path) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        old => old?,
    };
    let old = String::from_utf8_lossy(&old);
    let is_kept = |line: &&str| {
        let entry: Option<Value> = serde_json::from_str(line).ok();
        let time = entry.and_then(|entry| entry["time"].as_str()?.parse::<Timestamp>().ok());
        time.is_some_and(|time| now.duration_since(time) < KEPT)
    };
    let kept: String = old
        .lines()
        .filter(is_kept)
        .map(|line| format!("{line}\n"))
        .collect();
    if kept == old {
        return Ok(());
    }
    let new = path.with_extension("new");
    match fs::remove_file(&new) {
        Err(error) if error.kind() != ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    append(&new, &kept)?;
    fs::rename(new, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_entries_are_removed() {
        let name = format!("nt-audit-{}.log", std::process::id());
        let path = std::env::temp_dir().join(name);
        let _ = fs::remove_file(&path);
        let now: Timestamp = "2026-12-24T00:00:00Z".parse().unwrap();
        let entry = |time: &str| json!({ "time": time });
        let (old, recent) = (entry("2026-11-23T23:59:59Z"), entry("2026-11-25T00:00:00Z"));
        append(&path, &format!("{old}\ncut off\n{recent}\n")).unwrap();

        let log = Log::new(path.clone());
        let new = entry("2026-12-24T00:00:00Z");
        log.write(now, &new).unwrap();
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            format!("{recent}\n{new}\n")
        );
        // Goes on while the mux runs.
        log.write(now + SignedDuration::from_hours(48), &new)
            .unwrap();
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            format!("{new}\n{new}\n")
        );
        fs::remove_file(path).unwrap();
    }
}
