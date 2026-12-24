//! Plays a recording in the terminal that this runs in, which is a pane when the app starts it.
//! The title shows the position, as every row belongs to the recording.

use anyhow::{Context, Result, bail, ensure};
use crossterm::{
    event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, poll, read},
    terminal::{disable_raw_mode, enable_raw_mode},
};
use std::{
    fs,
    io::{IsTerminal, Write, stdin, stdout},
    path::Path,
    time::{Duration, Instant},
};

/// Longer pauses are cut to this many seconds.
const MAX_IDLE: f64 = 2.0;
const SKIP: f64 = 5.0;
const SPEEDS: std::ops::RangeInclusive<f64> = 0.25..=16.0;
/// How often the position in the title changes.
const TICK: Duration = Duration::from_millis(500);
/// Clears the screen, the lines above it and every mode.
const RESET: &str = "\x1bc";

pub fn play(file: &Path) -> Result<()> {
    let text = fs::read_to_string(file)
        .with_context(|| format!("could not read the recording {}", file.display()))?;
    let recording = Recording::parse(&text)?;
    drop(text);
    ensure!(
        stdin().is_terminal() && stdout().is_terminal(),
        "a recording only plays in a terminal"
    );
    enable_raw_mode()?;
    let result = Player::new(recording, stdout()).run();
    disable_raw_mode()?;
    result
}

struct Entry {
    /// In seconds, without the pauses that were cut.
    time: f64,
    output: String,
    /// Where its text starts in `Recording::text`.
    text_start: usize,
    ends_command: bool,
}

struct Recording {
    entries: Vec<Entry>,
    /// What all entries print, in lowercase, to search in.
    text: String,
}

impl Recording {
    fn parse(file: &str) -> Result<Self> {
        let mut lines = file.lines();
        let header: serde_json::Value = serde_json::from_str(lines.next().unwrap_or_default())
            .context("this is not a recording")?;
        if header["version"] != 2 {
            bail!("this is not an asciicast v2 recording");
        }
        let mut filter = Filter::default();
        let mut text = String::new();
        let mut entries = Vec::new();
        let (mut time, mut last) = (0.0, 0.0);
        for line in lines {
            // The last line is cut if the disk was full.
            let Ok((at, kind, data)) = serde_json::from_str::<(f64, String, String)>(line) else {
                continue;
            };
            time += (at - last).clamp(0.0, MAX_IDLE);
            last = at;
            let text_start = text.len();
            let mut output = String::new();
            if kind == "o" {
                filter.push(&data, &mut output, &mut text);
            }
            entries.push(Entry {
                time,
                output,
                text_start,
                ends_command: kind == "m",
            });
        }
        Ok(Self { entries, text })
    }

    fn length(&self) -> f64 {
        self.entries.last().map_or(0.0, |entry| entry.time)
    }

    /// The number of entries up to the end of the next match, from the start again after the last.
    fn find(&self, query: &str, shown: usize) -> Option<usize> {
        let query = query.to_lowercase();
        if query.is_empty() {
            return None;
        }
        let from = self.entries.get(shown);
        let from = from.map_or(self.text.len(), |entry| entry.text_start);
        let after = self.text[from..].find(&query).map(|at| from + at);
        let end = after.or_else(|| self.text.find(&query))? + query.len();
        Some(self.entries.partition_point(|entry| entry.text_start < end))
    }
}

/// Takes out what does more than draw: a recording must not set the clipboard, notify, report the
/// state of an agent, change what keys send, or have the terminal answer as if the user typed.
#[derive(Default)]
struct Filter {
    state: State,
    sequence: String,
}

#[derive(Default)]
enum State {
    #[default]
    Text,
    Escape,
    Csi,
    /// OSC, DCS and the like, up to their terminator.
    String,
}

impl Filter {
    /// A sequence may go on in the next `data`.
    fn push(&mut self, data: &str, output: &mut String, text: &mut String) {
        for char in data.chars() {
            if char == '\x1b' {
                self.end_string(output);
                self.sequence.clear();
                self.sequence.push(char);
                self.state = State::Escape;
                continue;
            }
            match self.state {
                State::Text => match char {
                    '\n' => {
                        output.push(char);
                        text.push(char);
                    }
                    '\r' | '\t' | '\x08' | '\x0b' | '\x0c' | '\x0e' | '\x0f' => output.push(char),
                    _ if char.is_control() => {}
                    _ => {
                        output.push(char);
                        text.extend(char.to_lowercase());
                    }
                },
                State::Escape => {
                    self.sequence.push(char);
                    self.state = match char {
                        '[' => State::Csi,
                        ']' | 'P' | 'X' | '^' | '_' => State::String,
                        ' '..='/' => State::Escape,
                        _ => {
                            // Asks what terminal this is, changes the keypad, or ends a string.
                            if !char.is_control() && !matches!(char, 'Z' | '=' | '>' | '\\') {
                                output.push_str(&self.sequence);
                            }
                            State::Text
                        }
                    };
                }
                State::Csi => match char {
                    ' '..='?' => self.sequence.push(char),
                    '@'..='~' => {
                        push_csi(&self.sequence[2..], char, output);
                        self.state = State::Text;
                    }
                    _ => self.state = State::Text,
                },
                State::String => match char {
                    '\x07' => self.end_string(output),
                    '\x18' | '\x1a' => self.state = State::Text,
                    _ => self.sequence.push(char),
                },
            }
        }
    }

    /// Only links draw something.
    fn end_string(&mut self, output: &mut String) {
        if matches!(self.state, State::String) {
            if self.sequence.starts_with("\x1b]8;") {
                output.push_str(&self.sequence);
                output.push_str("\x1b\\");
            }
            self.state = State::Text;
        }
    }
}

fn push_csi(parameters: &str, end: char, output: &mut String) {
    if let (Some(modes), 'h' | 'l') = (parameters.strip_prefix('?'), end) {
        // Wrapping, the cursor, the alternate screen and synchronized updates.
        let draws = |mode: &&str| {
            matches!(
                *mode,
                "5" | "6" | "7" | "12" | "25" | "45" | "47" | "1047" | "1048" | "1049" | "2026"
            )
        };
        let modes: Vec<_> = modes.split(';').filter(draws).collect();
        if !modes.is_empty() {
            *output += &format!("\x1b[?{}{end}", modes.join(";"));
        }
        return;
    }
    let changes_keys = parameters.starts_with(['<', '=', '>']);
    let asks = matches!(end, 'c' | 'n' | 't' | 'x')
        || (matches!(end, 'p' | 'w') && parameters.contains('$'))
        || (matches!(end, 'u' | 'S') && parameters.starts_with('?'));
    if !changes_keys && !asks {
        *output += &format!("\x1b[{parameters}{end}");
    }
}

struct Player<W> {
    recording: Recording,
    to: W,
    /// How many entries are on the screen.
    shown: usize,
    time: f64,
    speed: f64,
    is_paused: bool,
    /// What the user is typing to search for.
    typed: Option<String>,
    query: String,
}

impl<W: Write> Player<W> {
    fn new(recording: Recording, to: W) -> Self {
        Self {
            recording,
            to,
            shown: 0,
            time: 0.0,
            speed: 1.0,
            is_paused: false,
            typed: None,
            query: String::new(),
        }
    }

    fn run(&mut self) -> Result<()> {
        write!(self.to, "{RESET}")?;
        let mut last = Instant::now();
        loop {
            self.show_title()?;
            self.to.flush()?;
            let has_input = if self.is_paused {
                true
            } else {
                let next = self.recording.entries.get(self.shown);
                let wait = next.map_or(0.0, |entry| (entry.time - self.time) / self.speed);
                poll(Duration::from_secs_f64(wait.max(0.0)).min(TICK))?
            };
            // Waits here while it is paused.
            let event = has_input.then(read).transpose()?;
            let now = Instant::now();
            if !self.is_paused {
                self.advance((now - last).as_secs_f64())?;
            }
            last = now;
            match event {
                Some(Event::Key(key)) if key.kind != KeyEventKind::Release => {
                    if !self.key(key)? {
                        break;
                    }
                }
                // Positions in the output are off after the terminal has moved its lines.
                Some(Event::Resize(..)) => self.redraw()?,
                _ => {}
            }
        }
        write!(self.to, "{RESET}")?;
        self.to.flush()?;
        Ok(())
    }

    /// Returns whether to go on.
    fn key(&mut self, key: KeyEvent) -> Result<bool> {
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            return Ok(key.code != KeyCode::Char('c'));
        }
        if let Some(typed) = &mut self.typed {
            match key.code {
                KeyCode::Char(char) => typed.push(char),
                KeyCode::Backspace => drop(typed.pop()),
                KeyCode::Esc => self.typed = None,
                KeyCode::Enter => {
                    self.query = self.typed.take().unwrap_or_default();
                    self.find()?;
                }
                _ => {}
            }
            return Ok(true);
        }
        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => return Ok(false),
            KeyCode::Char(' ') => {
                let is_over = self.shown == self.recording.entries.len();
                if self.is_paused && is_over {
                    self.go_to_time(0.0)?;
                }
                self.is_paused = !self.is_paused;
            }
            KeyCode::Left => self.go_to_time(self.time - SKIP)?,
            KeyCode::Right => self.go_to_time(self.time + SKIP)?,
            KeyCode::Home => self.go_to_time(0.0)?,
            KeyCode::End => self.go_to_time(f64::INFINITY)?,
            KeyCode::Char('+' | '=') => self.speed = (self.speed * 2.0).min(*SPEEDS.end()),
            KeyCode::Char('-') => self.speed = (self.speed / 2.0).max(*SPEEDS.start()),
            KeyCode::Char('[') => {
                let before = &self.recording.entries[..self.shown.saturating_sub(1)];
                let end = before.iter().rposition(|entry| entry.ends_command);
                self.stop_at(end.map_or(0, |at| at + 1))?;
            }
            KeyCode::Char(']') => {
                let after = &self.recording.entries[self.shown..];
                if let Some(at) = after.iter().position(|entry| entry.ends_command) {
                    self.stop_at(self.shown + at + 1)?;
                }
            }
            KeyCode::Char('/') => self.typed = Some(String::new()),
            KeyCode::Char('n') => self.find()?,
            _ => {}
        }
        Ok(true)
    }

    fn find(&mut self) -> Result<()> {
        match self.recording.find(&self.query, self.shown) {
            Some(shown) => self.stop_at(shown),
            None => Ok(()),
        }
    }

    fn advance(&mut self, seconds: f64) -> Result<()> {
        self.go_to_time(self.time + seconds * self.speed)?;
        self.is_paused = self.shown == self.recording.entries.len();
        Ok(())
    }

    fn go_to_time(&mut self, time: f64) -> Result<()> {
        let time = time.clamp(0.0, self.recording.length());
        let entries = &self.recording.entries;
        self.show(entries.partition_point(|entry| entry.time <= time))?;
        self.time = time;
        Ok(())
    }

    /// Pauses, for the user to look at what is there.
    fn stop_at(&mut self, shown: usize) -> Result<()> {
        self.show(shown)?;
        let last = shown.checked_sub(1);
        self.time = last.map_or(0.0, |last| self.recording.entries[last].time);
        self.is_paused = true;
        Ok(())
    }

    /// Going back starts over, as output cannot be undone.
    fn show(&mut self, shown: usize) -> Result<()> {
        if shown < self.shown {
            write!(self.to, "{RESET}")?;
            self.shown = 0;
        }
        for entry in &self.recording.entries[self.shown..shown] {
            self.to.write_all(entry.output.as_bytes())?;
        }
        self.shown = shown;
        Ok(())
    }

    fn redraw(&mut self) -> Result<()> {
        let shown = self.shown;
        self.show(0)?;
        self.show(shown)
    }

    fn show_title(&mut self) -> Result<()> {
        let title = self.title();
        write!(self.to, "\x1b]2;{title}\x1b\\")?;
        Ok(())
    }

    fn title(&self) -> String {
        if let Some(typed) = &self.typed {
            return format!("Find: {typed}");
        }
        let state = if self.is_paused { "⏸" } else { "▶" };
        let (time, length) = (clock(self.time), clock(self.recording.length()));
        let mut title = format!("{state} {time} / {length}");
        if self.speed != 1.0 {
            title += &format!(" {}x", self.speed);
        }
        title
    }
}

fn clock(seconds: f64) -> String {
    let seconds = seconds as u64;
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = r#"{"version":2,"width":80,"height":24}
[0.5,"o","$ make\r\n"]
[1.0,"o","Buil"]
[1.5,"o","ding\r\n"]
[1.5,"m","make"]
[61.5,"o","$ ls\r\n"]
[62.0,"r","100x24"]
[62.5,"o","src\r\n"]
[62.5,"m","ls"]
[63.0,"o","cut"#;

    fn player() -> Player<Vec<u8>> {
        Player::new(Recording::parse(FILE).unwrap(), Vec::new())
    }

    fn press(player: &mut Player<Vec<u8>>, keys: &str) {
        for key in keys.chars() {
            let code = match key {
                '\n' => KeyCode::Enter,
                '<' => KeyCode::Left,
                '>' => KeyCode::Right,
                _ => KeyCode::Char(key),
            };
            assert!(player.key(KeyEvent::from(code)).unwrap());
        }
    }

    /// What was written since the last call.
    fn written(player: &mut Player<Vec<u8>>) -> String {
        String::from_utf8(std::mem::take(&mut player.to)).unwrap()
    }

    fn filtered(parts: &[&str]) -> (String, String) {
        let (mut filter, mut output, mut text) = Default::default();
        for part in parts {
            Filter::push(&mut filter, part, &mut output, &mut text);
        }
        (output, text)
    }

    #[test]
    fn plays_in_time_and_cuts_long_pauses() {
        let mut player = player();
        assert_eq!(player.recording.length(), 4.5);
        player.advance(1.2).unwrap();
        assert_eq!(written(&mut player), "$ make\r\nBuil");
        press(&mut player, "+");
        player.advance(0.5).unwrap();
        assert_eq!(written(&mut player), "ding\r\n");
        assert_eq!(player.title(), "▶ 0:02 / 0:04 2x");
        player.advance(10.0).unwrap();
        assert_eq!(written(&mut player), "$ ls\r\nsrc\r\n");
        assert_eq!(player.title(), "⏸ 0:04 / 0:04 2x");

        press(&mut player, " ");
        assert_eq!(written(&mut player), RESET);
        assert!(!player.is_paused);
    }

    #[test]
    fn moves_by_time_and_by_command() {
        let mut player = player();
        press(&mut player, "]");
        assert_eq!(written(&mut player), "$ make\r\nBuilding\r\n");
        assert!(player.is_paused);
        press(&mut player, "]");
        assert_eq!(written(&mut player), "$ ls\r\nsrc\r\n");
        press(&mut player, "]");
        assert_eq!(written(&mut player), "");
        press(&mut player, "[");
        let first = format!("{RESET}$ make\r\nBuilding\r\n");
        assert_eq!(written(&mut player), first);
        press(&mut player, "[");
        assert_eq!(written(&mut player), RESET);

        press(&mut player, ">");
        assert_eq!(player.shown, player.recording.entries.len());
        press(&mut player, "<");
        assert_eq!((player.shown, player.time), (0, 0.0));
    }

    #[test]
    fn finds_text_across_entries_and_starts_over() {
        let mut player = player();
        press(&mut player, "/BUILDing");
        assert_eq!(player.title(), "Find: BUILDing");
        press(&mut player, "\n");
        assert_eq!(player.shown, 3);
        press(&mut player, "/$\n");
        assert_eq!(player.shown, 5);
        press(&mut player, "n");
        assert_eq!(player.shown, 1);
        press(&mut player, "/nothing\n");
        assert_eq!(player.shown, 1);
        let is_end = !player.key(KeyEvent::from(KeyCode::Char('q'))).unwrap();
        assert!(is_end);
    }

    #[test]
    fn only_what_draws_is_played() {
        let kept = "\x1b[1;31mRed\x1b[0m \x1b[2J\x1b[3 q\x1b(B\x1b]8;;https://a.b\x1b\\";
        assert_eq!(filtered(&[kept]).0, kept);
        assert_eq!(filtered(&[kept]).1, "red ");
        let dropped = [
            "\x1b]52;c;aGk=\x07",
            "\x1b]9;done\x07",
            "\x1b]2;title\x07",
            "\x1bP$q m\x07",
            "\x1b=",
            "\x1b[c",
            "\x1b[>c",
            "\x1b[6n",
            "\x1b[21t",
            "\x1b[?u",
            "\x1b[>1u",
            "\x1b[>4;2m",
            "\x1b[?2026$p",
            "\x1b[?1000;1006h",
            "\x07",
            "\x05",
        ];
        for sequence in dropped {
            assert_eq!(filtered(&[sequence]).0, "", "{sequence:?}");
        }
        // Cut between two entries, and with modes of both kinds.
        let parts = ["a\x1b[?10", "49;1000", "hb\x1b]52;c;", "aGk=\x07c"];
        let expected = ("a\x1b[?1049hbc".into(), "abc".into());
        assert_eq!(filtered(&parts), expected);
    }

    #[test]
    fn other_files_are_refused() {
        assert!(Recording::parse("").is_err());
        assert!(Recording::parse("hello").is_err());
        assert!(Recording::parse(r#"{"version":3}"#).is_err());
        assert!(Recording::parse(r#"{"version":2}"#).is_ok());
    }
}
