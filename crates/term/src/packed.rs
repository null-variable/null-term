//! A scrollback line without the 24 bytes `alacritty_terminal` spends on every cell.

use alacritty_terminal::{
    grid::Row,
    index::Column,
    term::cell::{Cell, Flags, Hyperlink},
};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
pub struct PackedRow {
    text: Box<str>,
    /// Blank cells at the end of the line are left out.
    spans: Box<[Span]>,
}

/// Neighbouring characters that differ in nothing else.
#[derive(Serialize, Deserialize)]
struct Span {
    /// The first character's cell.
    cell: Cell,
    chars: u16,
    /// Each character is followed by the spacer cell of a double-width character.
    wide: bool,
}

impl PackedRow {
    pub fn new(row: &Row<Cell>) -> Self {
        let blank = Cell::default();
        let cells = &row[..];
        let len = cells.iter().rposition(|cell| *cell != blank);
        let mut cells = cells[..len.map_or(0, |last| last + 1)].iter().peekable();
        let mut text = String::new();
        let mut spans: Vec<Span> = Vec::new();
        while let Some(cell) = cells.next() {
            let wide = cell.flags.contains(Flags::WIDE_CHAR)
                && cells.next_if(|next| **next == spacer(cell)).is_some();
            text.push(cell.c);
            match spans.last_mut() {
                Some(span) if span.wide == wide && same_style(&span.cell, cell) => span.chars += 1,
                _ => spans.push(Span {
                    cell: cell.clone(),
                    chars: 1,
                    wide,
                }),
            }
        }
        Self {
            text: text.into(),
            spans: spans.into(),
        }
    }

    /// `row` must be blank and as wide as the packed one was.
    pub fn unpack(&self, row: &mut Row<Cell>) {
        for (column, cell) in self.cells().enumerate() {
            row[Column(column)] = cell;
        }
    }

    pub fn prompt(&self) -> Option<Hyperlink> {
        crate::osc::find_prompt(self.spans.iter().map(|span| &span.cell))
    }

    /// Without the blank cells at the end of the line.
    pub fn cells(&self) -> impl Iterator<Item = Cell> {
        let spans = self.spans.iter();
        let spans = spans.flat_map(|span| std::iter::repeat_n(span, span.chars.into()));
        self.text.chars().zip(spans).flat_map(|(c, span)| {
            let cell = Cell {
                c,
                ..span.cell.clone()
            };
            let spacer = span.wide.then(|| spacer(&cell));
            std::iter::once(cell).chain(spacer)
        })
    }
}

fn spacer(wide: &Cell) -> Cell {
    Cell {
        c: ' ',
        flags: (wide.flags - Flags::WIDE_CHAR) | Flags::WIDE_CHAR_SPACER,
        ..wide.clone()
    }
}

fn same_style(a: &Cell, b: &Cell) -> bool {
    a.fg == b.fg && a.bg == b.bg && a.flags == b.flags && a.extra == b.extra
}
