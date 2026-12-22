//! Picks out the OSC sequences that `alacritty_terminal` ignores.

use memchr::memchr;
use percent_encoding::percent_decode_str;
use std::path::PathBuf;

/// In bytes. Longer sequences are ignored.
const MAX_LEN: usize = 8 * 1024;
const BEL: u8 = 0x07;
const CAN: u8 = 0x18;
const SUB: u8 = 0x1a;
const ESC: u8 = 0x1b;

/// Follows the output next to the real parser, which does not report unknown sequences.
#[derive(Default)]
pub(crate) struct Scanner {
    state: State,
    text: Vec<u8>,
}

#[derive(Default)]
enum State {
    #[default]
    Ground,
    Escape,
    Osc,
}

impl Scanner {
    /// Calls `found` with what is inside each sequence that ends in `bytes`.
    pub fn scan(&mut self, mut bytes: &[u8], mut found: impl FnMut(&[u8])) {
        while !bytes.is_empty() {
            let used = match self.state {
                State::Ground => match memchr(ESC, bytes) {
                    Some(at) => {
                        self.state = State::Escape;
                        at + 1
                    }
                    None => return,
                },
                State::Escape => {
                    self.state = match bytes[0] {
                        b']' => State::Osc,
                        ESC => State::Escape,
                        _ => State::Ground,
                    };
                    self.text.clear();
                    1
                }
                State::Osc => {
                    let is_end = |byte: &u8| matches!(*byte, BEL | CAN | SUB | ESC);
                    let end = bytes.iter().position(is_end);
                    let text = &bytes[..end.unwrap_or(bytes.len())];
                    // One more than allowed marks it as too long.
                    let room = MAX_LEN + 1 - self.text.len();
                    self.text.extend_from_slice(&text[..text.len().min(room)]);
                    let Some(end) = end else { return };
                    if self.text.len() <= MAX_LEN {
                        found(&self.text);
                    }
                    // The escape may start the next sequence, or be half of the terminator.
                    self.state = match bytes[end] {
                        ESC => State::Escape,
                        _ => State::Ground,
                    };
                    end + 1
                }
            };
            bytes = &bytes[used..];
        }
    }
}

/// The directory in an OSC 7 sequence, unless it is on another computer.
pub(crate) fn cwd(osc: &[u8]) -> Option<PathBuf> {
    let url = std::str::from_utf8(osc.strip_prefix(b"7;")?).ok()?;
    let url = url.strip_prefix("file://")?;
    let (host, path) = url.split_at(url.find('/')?);
    let is_local = host.is_empty()
        || host.eq_ignore_ascii_case("localhost")
        || gethostname::gethostname().eq_ignore_ascii_case(host);
    let path = percent_decode_str(path).decode_utf8().ok()?;
    if !is_local || path.contains('\0') {
        return None;
    }
    // "/C:/Users"
    let has_drive = cfg!(windows) && path.as_bytes().get(2) == Some(&b':');
    Some(PathBuf::from(&path[usize::from(has_drive)..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sequences_are_found_wherever_the_output_is_cut() {
        let long = "x".repeat(MAX_LEN + 1);
        let output = format!(
            "a\x1b[1m\x1b]7;one\x07b\x1b]0;t\x1b\\\x1b]{long}\x07\x1b\x1b]133;A\x1b]7;two\x18]7;no\x07"
        );
        for size in [1, 2, 3, 7, output.len()] {
            let (mut scanner, mut found) = (Scanner::default(), Vec::new());
            for bytes in output.as_bytes().chunks(size) {
                scanner.scan(bytes, |osc| {
                    found.push(String::from_utf8(osc.to_vec()).unwrap())
                });
            }
            assert_eq!(found, ["7;one", "0;t", "133;A", "7;two"], "{size}");
        }
    }

    #[test]
    fn only_local_directories_count() {
        let host = gethostname::gethostname().into_string().unwrap();
        let cwd = |url: &str| cwd(format!("7;{url}").as_bytes());
        for host in ["", "localhost", &host] {
            let found = cwd(&format!("file://{host}/a%20b/100%25/한글;x"));
            assert_eq!(found, Some("/a b/100%/한글;x".into()), "{host:?}");
        }
        for url in [
            "file://elsewhere.invalid/a",
            "file:///a%00b",
            "file:///%ff",
            "/a",
            "file://",
        ] {
            assert_eq!(cwd(url), None, "{url}");
        }
    }
}
