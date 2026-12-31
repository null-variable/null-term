//! The agents outside of null-term that the user lets in, each with a token of its own.

use crate::{
    Mux, io_error, mcp, new_token,
    permission::{Wanted, source_name},
};
use jiff::{SignedDuration, Timestamp};
use mux_protocol::{Decision, McpPolicies, MuxError, PairedClient, Policy, Response, Subject};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, OpenOptions},
    io::{self, ErrorKind, Write},
    path::{Path, PathBuf},
    sync::Mutex,
};

const MAX_NAME_CHARS: usize = 40;
const LIFETIME: SignedDuration = SignedDuration::from_hours(90 * 24);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pair {
    pub name: String,
    /// The token itself is only in the keychain of the user. It is random and long enough that a
    /// plain hash does not give it away.
    hash: String,
    /// In seconds since 1970, as is `used`.
    created: i64,
    pub used: Option<i64>,
}

impl Pair {
    fn is_valid(&self, now: Timestamp) -> bool {
        now.as_second() - self.created < LIFETIME.as_secs()
    }
}

pub struct Pairs {
    path: PathBuf,
    /// Held while the file is read and written.
    lock: Mutex<()>,
}

impl Pairs {
    pub fn new(path: PathBuf) -> Self {
        let lock = Mutex::default();
        Self { path, lock }
    }

    /// Those that have not expired.
    pub fn list(&self, now: Timestamp) -> io::Result<Vec<Pair>> {
        let _lock = self.lock.lock().unwrap();
        self.load(now)
    }

    /// Replaces the one with the same name, whose token no longer works then.
    pub fn add(&self, name: &str, token: &str, now: Timestamp) -> io::Result<()> {
        let _lock = self.lock.lock().unwrap();
        let mut pairs = self.load(now)?;
        pairs.retain(|pair| pair.name != name);
        pairs.push(Pair {
            name: name.into(),
            hash: hash(token),
            created: now.as_second(),
            used: None,
        });
        save(&self.path, &pairs)
    }

    /// Whether there was one.
    pub fn remove(&self, name: &str, now: Timestamp) -> io::Result<bool> {
        let _lock = self.lock.lock().unwrap();
        let mut pairs = self.load(now)?;
        let count = pairs.len();
        pairs.retain(|pair| pair.name != name);
        if pairs.len() == count {
            return Ok(false);
        }
        save(&self.path, &pairs)?;
        Ok(true)
    }

    /// The name that the token belongs to, which counts as a use of it.
    pub fn open(&self, token: &str, now: Timestamp) -> io::Result<Option<String>> {
        let _lock = self.lock.lock().unwrap();
        let mut pairs = self.load(now)?;
        let hash = hash(token);
        let Some(pair) = pairs.iter_mut().find(|pair| pair.hash == hash) else {
            return Ok(None);
        };
        pair.used = Some(now.as_second());
        let name = pair.name.clone();
        save(&self.path, &pairs)?;
        Ok(Some(name))
    }

    fn load(&self, now: Timestamp) -> io::Result<Vec<Pair>> {
        let text = match fs::read(&self.path) {
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            text => text?,
        };
        let mut pairs: Vec<Pair> = serde_json::from_slice(&text)?;
        pairs.retain(|pair| pair.is_valid(now));
        Ok(pairs)
    }
}

impl Mux {
    /// Only the user can agree, whatever the settings say.
    pub async fn pair_mcp(&self, name: String, config: PathBuf) -> Result<Response, MuxError> {
        let is_plain = |char: char| char.is_ascii_alphanumeric() || "-_".contains(char);
        if name.is_empty() || name.len() > MAX_NAME_CHARS || !name.chars().all(is_plain) {
            return Err(MuxError::InvalidArgument {
                field: "name".into(),
                reason: format!(
                    "must have 1 to {MAX_NAME_CHARS} ASCII letters, digits, \"-\" or \"_\""
                ),
            });
        }
        let settings = self.state.lock().unwrap().settings.mcp;
        if !settings.enabled {
            return Err(mcp::disabled());
        }
        let policy = describe(&settings.policies);
        let config = agent::visible(&config.to_string_lossy());
        let detail = format!("Let \"{name}\" use null-term\nSettings: {config}\n{policy}");
        let subject = Subject::Client(name.clone());
        let record = self
            .audit
            .record("pair_client", subject.clone(), None, detail.clone());
        let answer = self.ask(Wanted {
            pane: None,
            from: subject,
            tool: "pair_client",
            detail,
            can_remember: false,
        });
        match answer.await {
            Ok((Decision::Deny, source)) => {
                record.end("deny", source_name(source));
                return Err(MuxError::Denied {
                    reason: "the user did not allow it".into(),
                });
            }
            Ok((_, source)) => record.end("allow_once", source_name(source)),
            Err(error) => {
                if error == MuxError::Timeout {
                    record.end("deny", "timeout");
                }
                return Err(error);
            }
        }
        let token = new_token()?;
        let mut state = self.state.lock().unwrap();
        let added = self.pairs.add(&name, &token, Timestamp::now());
        added.map_err(io_error)?;
        if let Some(revoked) = state.paired.remove(&name) {
            revoked.cancel();
        }
        Ok(Response::Text(token))
    }

    pub fn unpair_mcp(&self, name: &str) -> Result<Response, MuxError> {
        let mut state = self.state.lock().unwrap();
        let removed = self.pairs.remove(name, Timestamp::now());
        let removed = removed.map_err(io_error)?;
        if let Some(revoked) = state.paired.remove(name) {
            revoked.cancel();
        }
        if !removed {
            return Err(MuxError::InvalidArgument {
                field: "name".into(),
                reason: "is not paired".into(),
            });
        }
        Ok(Response::Ok)
    }

    pub fn get_pairs(&self) -> Result<Response, MuxError> {
        let pairs = self.pairs.list(Timestamp::now()).map_err(io_error)?;
        let clients = pairs.into_iter().map(|pair| PairedClient {
            name: pair.name,
            used: pair.used,
        });
        Ok(Response::Pairs(clients.collect()))
    }
}

/// What the settings let agents do, a line for each policy that something has.
fn describe(policies: &McpPolicies) -> String {
    let kinds = [
        (policies.read, "read screens"),
        (policies.history, "read commands and their output"),
        (policies.input, "type into panes"),
        (policies.run, "run commands in new tabs"),
        (policies.run_in_panes, "run commands in open panes"),
        (policies.open, "open panes"),
        (policies.close, "close panes"),
        (policies.worktrees, "create worktrees"),
        (policies.remote, "use panes on other computers"),
        (policies.harmful, "run harmful commands"),
    ];
    let lines = [
        (Policy::Allow, "Without asking"),
        (Policy::Ask, "After asking you"),
        (Policy::Deny, "Never"),
    ];
    let lines = lines.into_iter().filter_map(|(policy, start)| {
        let named = kinds.iter().filter(|(of, _)| *of == policy);
        let named: Vec<_> = named.map(|(_, name)| *name).collect();
        (!named.is_empty()).then(|| format!("{start}: {}", named.join(", ")))
    });
    lines.collect::<Vec<_>>().join("\n")
}

fn hash(token: &str) -> String {
    let hash = Sha256::digest(token);
    hash.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn save(path: &Path, pairs: &[Pair]) -> io::Result<()> {
    let new = path.with_extension("new");
    match fs::remove_file(&new) {
        Err(error) if error.kind() != ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    let mut options = OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(&new)?.write_all(&serde_json::to_vec(pairs)?)?;
    fs::rename(&new, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_user_reads_what_an_agent_may_do() {
        let mut policies = McpPolicies::all(Policy::Ask);
        let all = "read screens, read commands and their output, type into panes, \
                   run commands in new tabs, run commands in open panes, open panes, close panes, \
                   create worktrees, use panes on other computers, run harmful commands";
        assert_eq!(describe(&policies), format!("After asking you: {all}"));
        policies.read = Policy::Allow;
        policies.harmful = Policy::Deny;
        let expected = "Without asking: read screens\n\
                        After asking you: read commands and their output, type into panes, \
                        run commands in new tabs, run commands in open panes, open panes, \
                        close panes, create worktrees, use panes on other computers\n\
                        Never: run harmful commands";
        assert_eq!(describe(&policies), expected);
    }

    #[test]
    fn tokens_work_until_they_are_replaced_removed_or_old() {
        let name = format!("nt-pairs-{}.json", std::process::id());
        let path = std::env::temp_dir().join(name);
        let _ = fs::remove_file(&path);
        let pairs = Pairs::new(path.clone());
        let start = Timestamp::from_second(1_000_000).unwrap();
        let open = |token: &str, now| pairs.open(token, now).unwrap();
        assert_eq!(open("a", start), None);

        pairs.add("cursor", "a", start).unwrap();
        pairs.add("other", "b", start).unwrap();
        assert_eq!(pairs.list(start).unwrap()[0].used, None);
        assert_eq!(open("a", start).as_deref(), Some("cursor"));
        assert_eq!(pairs.list(start).unwrap()[0].used, Some(1_000_000));
        assert_eq!(open("", start), None);
        let text = fs::read_to_string(&path).unwrap();
        assert!(!text.contains("\"a\""), "{text}");

        pairs.add("cursor", "c", start).unwrap();
        assert_eq!(open("a", start), None);
        assert_eq!(open("c", start).as_deref(), Some("cursor"));

        assert!(pairs.remove("other", start).unwrap());
        assert!(!pairs.remove("other", start).unwrap());
        assert_eq!(open("b", start), None);

        // Using a token does not make it last longer.
        let last = start + LIFETIME - SignedDuration::from_secs(1);
        assert_eq!(open("c", last).as_deref(), Some("cursor"));
        assert_eq!(open("c", start + LIFETIME), None);
        fs::remove_file(&path).unwrap();
    }
}
