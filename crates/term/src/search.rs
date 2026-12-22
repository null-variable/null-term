//! Searching works on a copy of the text, so the terminal is locked only while copying.

use alacritty_terminal::term::cell::{Cell, Flags};
use mux_protocol::{SearchDir, TextPoint, TextRange};
use regex::{Regex, RegexBuilder};

pub const MAX_MATCHES: usize = 1000;

pub fn pattern(pattern: &str, regex: bool, case: bool) -> Result<Regex, String> {
    let escaped = (!regex).then(|| regex::escape(pattern));
    RegexBuilder::new(escaped.as_deref().unwrap_or(pattern))
        .case_insensitive(!case)
        .build()
        .map_err(|error| error.to_string())
}

/// The text of a terminal, with the lines it wrapped itself joined again.
#[derive(Default)]
pub struct SearchText {
    pub(crate) text: String,
    /// Where characters are in the grid. Those after an anchor follow it column by column.
    anchors: Vec<(usize, TextPoint)>,
    /// Offsets of double-width characters and what combines with them.
    wide: Vec<usize>,
    /// The point the next character has without a new anchor.
    next: Option<TextPoint>,
}

impl SearchText {
    pub(crate) fn push_row(&mut self, line: u32, cells: impl Iterator<Item = Cell>) {
        let mut cells: Vec<_> = cells.collect();
        let wrapped = cells
            .last()
            .is_some_and(|cell| cell.flags.contains(Flags::WRAPLINE));
        if !wrapped {
            let blank = |cell: &Cell| cell.c == ' ' && cell.zerowidth().is_none();
            let len = cells.iter().rposition(|cell| !blank(cell));
            cells.truncate(len.map_or(0, |last| last + 1));
        }
        for (col, cell) in cells.iter().enumerate() {
            let spacers = Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER;
            if cell.flags.intersects(spacers) {
                continue;
            }
            let at = TextPoint {
                line,
                col: col as u16,
            };
            // Tabs are stored in the grid as '\t'.
            let c = if cell.c.is_control() { ' ' } else { cell.c };
            let combining = cell.zerowidth().unwrap_or_default().iter().copied();
            for c in std::iter::once(c).chain(combining) {
                if cell.flags.contains(Flags::WIDE_CHAR) {
                    self.wide.push(self.text.len());
                }
                self.push(c, at);
            }
        }
        if !wrapped {
            self.text.push('\n');
            self.next = None;
        }
    }

    fn push(&mut self, c: char, at: TextPoint) {
        if self.next != Some(at) {
            self.anchors.push((self.text.len(), at));
        }
        self.text.push(c);
        self.next = Some(TextPoint {
            col: at.col + 1,
            ..at
        });
    }

    fn point(&self, offset: usize) -> TextPoint {
        let after = self.anchors.partition_point(|(start, _)| *start <= offset);
        let (start, at) = self.anchors[after - 1];
        TextPoint {
            col: at.col + self.text[start..offset].chars().count() as u16,
            ..at
        }
    }

    /// Finds up to `MAX_MATCHES` matches, nearest first: those that start at `from` or later, or
    /// going backward those that start before it. Without `from` the search covers everything.
    pub fn find(&self, regex: &Regex, from: Option<TextPoint>, dir: SearchDir) -> Vec<TextRange> {
        let mut end = 0;
        let lines = self.text.split_terminator('\n').map(|line| {
            let start = end;
            end += line.len() + 1;
            (start, line)
        });
        let in_line = |(start, line): (usize, &str)| -> Vec<TextRange> {
            regex
                .find_iter(line)
                .filter(|found| !found.is_empty())
                .map(|found| self.range(start + found.start(), start + found.end()))
                .collect()
        };
        match dir {
            SearchDir::Forward => lines
                .flat_map(in_line)
                .filter(|found| from.is_none_or(|from| found.start >= from))
                .take(MAX_MATCHES)
                .collect(),
            SearchDir::Backward => {
                let lines: Vec<_> = lines.collect();
                lines
                    .into_iter()
                    .rev()
                    .flat_map(|line| in_line(line).into_iter().rev())
                    .filter(|found| from.is_none_or(|from| found.start < from))
                    .take(MAX_MATCHES)
                    .collect()
            }
        }
    }

    /// `end` is exclusive here.
    pub(crate) fn range(&self, start: usize, end: usize) -> TextRange {
        let last = self.text[..end].char_indices().next_back();
        let last = last.map_or(start, |(offset, _)| offset);
        let mut end = self.point(last);
        if self.wide.binary_search(&last).is_ok() {
            end.col += 1;
        }
        TextRange {
            start: self.point(start),
            end,
            block: false,
        }
    }
}
