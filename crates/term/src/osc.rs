//! Picks out the OSC sequences that `alacritty_terminal` ignores, and those with pictures.

use crate::{graphics, sixel};
use alacritty_terminal::term::cell::{Cell, Hyperlink};
use memchr::memchr;
use mux_protocol::Direction;
use percent_encoding::{percent_decode, percent_decode_str};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// In bytes. Longer sequences are ignored.
const MAX_LEN: usize = 8 * 1024;
const BEL: u8 = 0x07;
const CAN: u8 = 0x18;
const SUB: u8 = 0x1a;
const ESC: u8 = 0x1b;
/// Stands for a full reset among the sequences found. None of them can contain an escape.
const RESET: &[u8] = b"\x1bc";
/// The same for DECSDM, which `alacritty_terminal` does not know.
const SIXEL_AT_TOP: &[u8] = b"\x1b[?80h";
const SIXEL_AT_CURSOR: &[u8] = b"\x1b[?80l";
/// In bytes, for a list of modes.
const MAX_MODES: usize = 64;

/// Follows the output next to the real parser, which does not report unknown sequences.
#[derive(Default, Serialize, Deserialize)]
pub(crate) struct Scanner {
    state: State,
    text: Vec<u8>,
}

#[derive(Default, Serialize, Deserialize)]
enum State {
    #[default]
    Ground,
    Escape,
    Osc,
    Apc,
    Dcs,
    /// Only as long as it can be about modes.
    Csi,
}

impl Scanner {
    /// What started the sequence that the output is in, if that can hold a picture.
    pub fn picture_start(&self) -> Option<&'static [u8]> {
        match self.state {
            State::Apc => Some(b"\x1b_"),
            State::Dcs => Some(sixel::START),
            _ => None,
        }
    }

    /// Calls `found` with what is inside each sequence that ends in `bytes`, or `RESET`, and the
    /// index after it.
    pub fn scan(&mut self, mut bytes: &[u8], mut found: impl FnMut(&[u8], usize)) {
        let len = bytes.len();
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
                    if bytes[0] == b'c' {
                        found(RESET, len - bytes.len() + 1);
                    }
                    self.state = match bytes[0] {
                        b']' => State::Osc,
                        b'_' => State::Apc,
                        b'P' => State::Dcs,
                        b'[' => State::Csi,
                        ESC => State::Escape,
                        _ => State::Ground,
                    };
                    self.text.clear();
                    if let Some(start) = self.picture_start() {
                        self.text.extend_from_slice(start);
                    }
                    1
                }
                State::Csi => {
                    let byte = bytes[0];
                    let is_other = self.text.is_empty() != (byte == b'?');
                    self.state = match byte {
                        ESC => State::Escape,
                        _ if is_other || self.text.len() == MAX_MODES => State::Ground,
                        b'?' | b'0'..=b'9' | b';' => {
                            self.text.push(byte);
                            State::Csi
                        }
                        _ => State::Ground,
                    };
                    let mode = match byte {
                        b'h' => Some(SIXEL_AT_TOP),
                        b'l' => Some(SIXEL_AT_CURSOR),
                        _ => None,
                    };
                    let modes = self.text.strip_prefix(b"?").unwrap_or_default();
                    if let Some(mode) = mode
                        && modes.split(|byte| *byte == b';').any(|mode| mode == b"80")
                    {
                        found(mode, len - bytes.len() + 1);
                    }
                    1
                }
                State::Osc | State::Apc | State::Dcs => {
                    let is_osc = matches!(self.state, State::Osc);
                    let max = if !is_osc {
                        graphics::MAX_SEQUENCE
                    } else {
                        MAX_LEN
                    };
                    let is_end =
                        |byte: &u8| matches!(*byte, CAN | SUB | ESC) || *byte == BEL && is_osc;
                    let end = bytes.iter().position(is_end);
                    let text = &bytes[..end.unwrap_or(bytes.len())];
                    // One more than allowed marks it as too long.
                    let room = max + 1 - self.text.len();
                    self.text.extend_from_slice(&text[..text.len().min(room)]);
                    let Some(end) = end else { return };
                    let is_picture =
                        self.text.starts_with(graphics::START) || sixel::data(&self.text).is_some();
                    let is_wanted = is_osc || bytes[end] == ESC && is_picture;
                    if self.text.len() <= max && is_wanted {
                        found(&self.text, len - bytes.len() + end + 1);
                    }
                    if !is_osc {
                        // Pictures take much memory.
                        self.text = Vec::new();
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

/// A sequence whose place in the output matters: OSC 133 is about what comes after it, and OSC 7501
/// tells the state of the program.
pub(crate) enum Mark {
    Prompt,
    /// Comes with the command, if the shell tells.
    Output(Option<String>),
    /// The command ended, with this exit code if the shell tells.
    End(Option<i64>),
    /// The same two for a command that `Terminal::begin_unmarked` announced, with its nonce.
    UnmarkedOutput(String),
    UnmarkedEnd(String, Option<i64>),
    Status(agent::Report),
    /// The program asks whether it can report its status.
    StatusQuery,
    /// A picture, or something about one.
    Graphics(Vec<u8>),
    /// The whole sequence.
    Sixel(Vec<u8>),
    /// Whether such pictures go to the top of the screen from now on.
    SixelAtTop(bool),
    Reset,
}

pub(crate) fn mark(osc: &[u8]) -> Option<Mark> {
    if osc == RESET {
        return Some(Mark::Reset);
    }
    if osc == SIXEL_AT_TOP || osc == SIXEL_AT_CURSOR {
        return Some(Mark::SixelAtTop(osc == SIXEL_AT_TOP));
    }
    if let Some(sequence) = osc.strip_prefix(graphics::START) {
        return Some(Mark::Graphics(sequence.to_vec()));
    }
    if sixel::data(osc).is_some() {
        return Some(Mark::Sixel(osc.to_vec()));
    }
    if agent::is_query(osc) {
        return Some(Mark::StatusQuery);
    }
    if let Some(report) = agent::parse(osc) {
        return Some(Mark::Status(report));
    }
    if let Some(rest) = osc.strip_prefix(b"1337;NullTerm") {
        let (kind, rest) = std::str::from_utf8(rest).ok()?.split_once('=')?;
        return match kind {
            "Run" => Some(Mark::UnmarkedOutput(rest.into())),
            "Done" => {
                let (nonce, code) = rest.split_once(';')?;
                Some(Mark::UnmarkedEnd(nonce.into(), code.parse().ok()))
            }
            _ => None,
        };
    }
    // Parameters may follow.
    let mut parts = osc.strip_prefix(b"133;")?.split(|byte| *byte == b';');
    match parts.next()? {
        b"A" => Some(Mark::Prompt),
        b"C" => {
            let text = parts.find_map(|part| part.strip_prefix(b"cmdline_url="));
            let text = text.and_then(|text| percent_decode(text).decode_utf8().ok());
            Some(Mark::Output(text.map(Into::into)))
        }
        b"D" => {
            let code = parts.next().and_then(|code| std::str::from_utf8(code).ok());
            Some(Mark::End(code.and_then(|code| code.parse().ok())))
        }
        _ => None,
    }
}

/// A program on a host asks to copy a file, with a full path there: the file to get, or the folder
/// for what the user picks. Only asks, as any output can hold this.
pub(crate) fn copy(osc: &[u8]) -> Option<(Direction, String)> {
    let request = std::str::from_utf8(osc.strip_prefix(b"1337;NullTerm")?).ok()?;
    let (kind, path) = request.split_once('=')?;
    let direction = match kind {
        "Get" => Direction::Download,
        "Put" => Direction::Upload,
        _ => return None,
    };
    let path = percent_decode_str(path).decode_utf8().ok()?;
    let is_plain = path.starts_with('/') && !path.contains(char::is_control);
    is_plain.then(|| (direction, path.into_owned()))
}

const PROMPT_URI: &str = "null-term:prompt";

/// Marks the cells of a prompt and the command typed there. As a link, it stays with them wherever
/// the grid moves them. No program can open it.
pub(crate) fn prompt(number: u64) -> Hyperlink {
    Hyperlink::new(Some(number), PROMPT_URI.into())
}

pub(crate) fn is_prompt(link: &Hyperlink) -> bool {
    link.uri() == PROMPT_URI
}

/// The prompt a row belongs to.
pub(crate) fn find_prompt<'a>(cells: impl IntoIterator<Item = &'a Cell>) -> Option<Hyperlink> {
    let mut links = cells.into_iter().filter_map(Cell::hyperlink);
    links.find(is_prompt)
}

/// The title and body of a notification, from OSC 9 or OSC 777.
pub(crate) fn notification(osc: &[u8]) -> Option<(String, String)> {
    let osc = std::str::from_utf8(osc).ok()?;
    if let Some(rest) = osc.strip_prefix("777;notify;") {
        let (title, body) = rest.split_once(';').unwrap_or((rest, ""));
        return Some((title.into(), body.into()));
    }
    let body = osc.strip_prefix("9;")?;
    // ConEmu's commands also start with 9, such as 9;4;1;50 for progress.
    let is_command = body
        .split_once(';')
        .is_some_and(|(number, _)| number.parse::<u8>().is_ok());
    (!is_command && !body.is_empty()).then(|| (String::new(), body.into()))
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
                scanner.scan(bytes, |osc, end| {
                    assert!(matches!(bytes[end - 1], BEL | CAN | ESC));
                    found.push(String::from_utf8(osc.to_vec()).unwrap())
                });
            }
            assert_eq!(found, ["7;one", "0;t", "133;A", "7;two"], "{size}");
        }
    }

    #[test]
    fn copies_need_a_full_path() {
        let get = |path: &str| copy(format!("1337;NullTermGet={path}").as_bytes());
        let is = |path: &str| Some((Direction::Download, path.to_owned()));
        assert_eq!(get("/a%20b%3Bc"), is("/a b;c"));
        for bad in ["", "a", "../a", "/a%0Ab", "/a%1B", "/%FF"] {
            assert_eq!(get(bad), None, "{bad}");
        }
        let put = copy(b"1337;NullTermPut=/srv");
        assert_eq!(put, Some((Direction::Upload, "/srv".into())));
        assert_eq!(copy(b"1337;NullTermRun=/srv"), None);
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
