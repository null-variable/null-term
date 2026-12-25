//! Copies a recording for others to see, without the secrets that it shows.

use crate::mcp::{mask, secrets};
use serde_json::{Number, Value, json};
use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::{self, BufWriter, Write},
    ops::Range,
    path::Path,
};

/// No terminal is wider.
const MAX_COLUMN: usize = crate::MAX_GRID_SIDE as usize;

/// Each character of a secret becomes a `*`, which keeps the layout. Titles, links and other
/// strings that are not on the screen are left out.
pub fn export_recording(from: &Path, to: &Path) -> io::Result<()> {
    let lines = export(&fs::read_to_string(from)?)?;
    let mut file = BufWriter::new(File::create(to)?);
    for line in lines {
        writeln!(file, "{line}")?;
    }
    file.flush()
}

fn export(file: &str) -> io::Result<Vec<Value>> {
    let mut lines = file.lines();
    let header: Value = serde_json::from_str(lines.next().unwrap_or_default())?;
    if header["version"] != 2 {
        return Err(io::Error::other("this is not an asciicast v2 recording"));
    }
    let mut scan = Scan::default();
    let mut entries = Vec::new();
    for line in lines {
        // The last line is cut if the disk was full.
        let Ok((time, kind, data)) = serde_json::from_str::<(Number, String, String)>(line) else {
            continue;
        };
        let data = if kind == "o" {
            scan.output(entries.len(), &data)
        } else {
            mask(&data)
        };
        entries.push((time, kind, data));
    }
    // From the end, as a `*` can be shorter than what it replaces.
    for (entry, at) in scan.finish().into_iter().rev() {
        let data = &mut entries[entry].2;
        if let Some(char) = data[at..].chars().next() {
            data.replace_range(at..at + char.len_utf8(), "*");
        }
    }
    let entries = entries.into_iter().map(|entry| json!(entry));
    Ok([header].into_iter().chain(entries).collect())
}

/// An entry, and where a character starts in its data.
type Place = (usize, usize);

/// Finds secrets that are spread over entries, colored in parts, or drawn again while typed.
#[derive(Default)]
struct Scan {
    state: State,
    sequence: String,
    /// All that was printed, in that order.
    text: String,
    /// The parts of `text` that are in the data as they are, and where they start there.
    runs: Vec<(Range<usize>, Place)>,
    /// Whether the cursor went back to the start of the line since the last character.
    returned: bool,
    /// The line as it looks now, with every place that has drawn at a column.
    line: Vec<(char, Vec<Place>)>,
    column: usize,
    found: BTreeSet<Place>,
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

impl Scan {
    /// Returns what to keep of the data. A sequence may go on in the next entry.
    fn output(&mut self, entry: usize, data: &str) -> String {
        let mut kept = String::with_capacity(data.len());
        for char in data.chars() {
            if char == '\x1b' {
                self.sequence.clear();
                self.sequence.push(char);
                self.state = State::Escape;
                continue;
            }
            match self.state {
                State::Text => {
                    if char.is_control() {
                        self.control(char);
                    } else {
                        self.print(char, (entry, kept.len()));
                    }
                    kept.push(char);
                }
                State::Escape => {
                    self.sequence.push(char);
                    self.state = match char {
                        '[' => State::Csi,
                        ']' | 'P' | 'X' | '^' | '_' => State::String,
                        ' '..='/' => State::Escape,
                        _ => {
                            // The end of a string, which is not kept either.
                            if char != '\\' {
                                kept.push_str(&self.sequence);
                            }
                            State::Text
                        }
                    };
                }
                State::Csi => {
                    self.sequence.push(char);
                    if !(' '..='?').contains(&char) {
                        self.move_cursor(char);
                        kept.push_str(&self.sequence);
                        self.state = State::Text;
                    }
                }
                State::String => {
                    if matches!(char, '\x07' | '\x18' | '\x1a') {
                        self.state = State::Text;
                    }
                }
            }
        }
        kept
    }

    fn print(&mut self, char: char, place: Place) {
        if std::mem::take(&mut self.returned) {
            let last = self.runs.last_mut();
            let last = last.filter(|(run, _)| run.end == self.text.len());
            if let Some((run, _)) = last.filter(|_| self.text.ends_with(' ')) {
                // Shells print a space and return to get to the next row of a long line.
                run.end -= 1;
                self.text.pop();
                self.line.pop();
                self.column = self.line.len();
            } else {
                self.text.push('\n');
            }
        }
        let start = self.text.len();
        self.text.push(char);
        let end = self.text.len();
        match self.runs.last_mut() {
            Some((run, (entry, at)))
                if run.end == start && *entry == place.0 && *at + run.len() == place.1 =>
            {
                run.end = end;
            }
            _ => self.runs.push((start..end, place)),
        }

        if self.line.len() <= self.column {
            self.line.resize(self.column + 1, (' ', Vec::new()));
        }
        let (shown, places) = &mut self.line[self.column];
        *shown = char;
        places.push(place);
        self.column += 1;
    }

    fn control(&mut self, char: char) {
        match char {
            '\n' => self.end_line(),
            '\r' => {
                self.returned = true;
                self.column = 0;
            }
            '\x08' => self.column = self.column.saturating_sub(1),
            '\t' => {
                self.text.push(' ');
                self.column = (self.column / 8 + 1) * 8;
            }
            _ => {}
        }
    }

    fn move_cursor(&mut self, end: char) {
        let count = &self.sequence[2..self.sequence.len() - end.len_utf8()];
        let count = count.parse().unwrap_or(1).clamp(1, MAX_COLUMN);
        match end {
            'C' => {
                self.text.push(' ');
                self.column = (self.column + count).min(MAX_COLUMN);
            }
            'D' => self.column = self.column.saturating_sub(count),
            'G' => self.column = count - 1,
            'A' | 'B' | 'E' | 'F' | 'H' | 'd' | 'f' => self.end_line(),
            _ => {}
        }
    }

    fn end_line(&mut self) {
        self.text.push('\n');
        self.returned = false;
        self.column = 0;
        let line = std::mem::take(&mut self.line);
        let text: String = line.iter().map(|(char, _)| char).collect();
        for secret in secrets(&text) {
            for ((at, _), (_, places)) in text.char_indices().zip(&line) {
                if secret.contains(&at) {
                    self.found.extend(places);
                }
            }
        }
    }

    /// Where the characters of all secrets are.
    fn finish(mut self) -> BTreeSet<Place> {
        self.end_line();
        for secret in secrets(&self.text) {
            let first = self
                .runs
                .partition_point(|(run, _)| run.end <= secret.start);
            for (run, (entry, at)) in &self.runs[first..] {
                if run.start >= secret.end {
                    break;
                }
                let part = secret.start.max(run.start)..secret.end.min(run.end);
                for (offset, _) in self.text[part.clone()].char_indices() {
                    let place = at + part.start - run.start + offset;
                    self.found.insert((*entry, place));
                }
            }
        }
        self.found
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The data of each entry after an export.
    fn exported(entries: &[(&str, &str)]) -> Vec<String> {
        let mut file = String::from("{\"version\":2,\"width\":80,\"height\":24}\n");
        for (kind, data) in entries {
            file += &format!("{}\n", json!([0.5, kind, data]));
        }
        let lines = export(&(file + "[1.0,\"o\",\"cut")).unwrap();
        assert_eq!(lines[0]["width"], 80);
        let data = |line: &Value| line[2].as_str().unwrap().to_owned();
        lines[1..].iter().map(data).collect()
    }

    fn output(parts: &[&str]) -> Vec<String> {
        let entries: Vec<_> = parts.iter().map(|part| ("o", *part)).collect();
        exported(&entries)
    }

    #[test]
    fn secrets_are_masked_and_the_rest_stays() {
        let plain = "$ make\r\n\x1b[31m한글\x1b[0m\tdone\x1b[2;3H100%\r\n";
        assert_eq!(output(&[plain]), [plain]);
        assert_eq!(
            output(&["API_KEY=abc def\r\n", "ok"]),
            ["API_KEY=*** def\r\n", "ok"]
        );
        // Longer characters before others in the same entry.
        assert_eq!(output(&["한 TOKEN=한a b"]), ["한 TOKEN=** b"]);
        let key = "-----BEGIN PRIVATE KEY-----\r\nabc\r\n-----END PRIVATE KEY-----\r\nok";
        let [masked] = &output(&[key])[..] else {
            panic!("one entry")
        };
        assert!(masked.ends_with("*\r\n***\r\n*************************\r\nok"));
        let command = exported(&[("m", "export TOKEN=abc"), ("r", "100x24")]);
        assert_eq!(command, ["export TOKEN=[masked]", "100x24"]);
    }

    #[test]
    fn secrets_are_found_across_entries_colors_and_rows() {
        assert_eq!(
            output(&["TOKEN=a", "b\x1b[1", "mc\x1b[0m d"]),
            ["TOKEN=*", "*", "\x1b[1m*\x1b[0m d"]
        );
        assert_eq!(output(&["TOKEN=ab \rcd e"]), ["TOKEN=** \r** e"]);
    }

    #[test]
    fn secrets_are_found_while_they_are_typed() {
        // Shells that color the input draw the last character again.
        let typed = ["$ T", "\x08TO", "KEN=", "a", "\x08ab", "\x08bc", " d\r\n"];
        let masked = ["$ T", "\x08TO", "KEN=", "*", "\x08**", "\x08**", " d\r\n"];
        assert_eq!(output(&typed), masked);
    }

    #[test]
    fn what_is_not_on_the_screen_is_left_out() {
        let title = "a\x1b]2;TOKEN=abc\x07b\x1b]8;;https://a.b\x1b\\c";
        assert_eq!(output(&[title]), ["abc"]);
        assert_eq!(
            output(&["a\x1b]2;TOK", "EN=abc\x1b", "\\b"]),
            ["a", "", "b"]
        );
    }

    #[test]
    fn other_files_are_refused() {
        assert!(export("").is_err());
        assert!(export("{\"version\":3}").is_err());
    }
}
