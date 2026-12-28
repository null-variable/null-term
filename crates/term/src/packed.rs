//! A scrollback line without the 24 bytes `alacritty_terminal` spends on every cell.

use alacritty_terminal::{
    grid::{Dimensions, Grid, Row},
    index::{Column, Line},
    term::cell::{Cell, Flags, Hyperlink},
};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;

/// How many lines are unpacked at once to change their width.
const REWRAP_LINES: usize = 1000;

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

    /// Whether the next line goes on with this one.
    pub fn wraps(&self) -> bool {
        let last = self.spans.last();
        last.is_some_and(|span| span.cell.flags.contains(Flags::WRAPLINE))
    }

    fn width(&self) -> usize {
        let spans = self.spans.iter();
        spans
            .map(|span| usize::from(span.chars) * if span.wide { 2 } else { 1 })
            .sum()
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

/// Changes the width of lines, the last of which must not go on in another one. Returns where the
/// line `top` is now.
pub fn rewrap(rows: &mut VecDeque<PackedRow>, from: usize, to: usize, top: usize) -> usize {
    let start = (0..top).rev().find(|line| !rows[*line].wraps());
    let start = start.map_or(0, |line| line + 1);
    let mut new_start = 0;
    let mut done = VecDeque::with_capacity(rows.len());
    let mut wrapped = Vec::new();
    for (line, row) in std::mem::take(rows).into_iter().enumerate() {
        let goes_on = wrapped.last().is_some_and(PackedRow::wraps);
        let fits = !goes_on && !row.wraps() && row.width() <= to;
        if !goes_on && (fits || line == start || wrapped.len() >= REWRAP_LINES) {
            rewrap_all(&mut wrapped, from, to, &mut done);
        }
        if line == start {
            new_start = done.len();
        }
        if fits {
            done.push_back(row);
        } else {
            wrapped.push(row);
        }
    }
    rewrap_all(&mut wrapped, from, to, &mut done);
    *rows = done;
    new_start + (top - start) * from / to
}

/// Has the grid do it, so that these lines wrap like all others.
fn rewrap_all(rows: &mut Vec<PackedRow>, from: usize, to: usize, done: &mut VecDeque<PackedRow>) {
    if rows.is_empty() {
        return;
    }
    // The cursor is on a line of its own below.
    let mut grid = Grid::<Cell>::new(1, from, 0);
    grid.update_history(rows.len());
    grid.initialize_all();
    for (line, row) in (-(rows.len() as i32)..).zip(rows.iter()) {
        row.unpack(&mut grid[Line(line)]);
    }
    grid.update_history(rows.len() * (from + 1));
    grid.resize(true, 1, to);
    let lines = -(grid.history_size() as i32)..0;
    done.extend(lines.map(|line| PackedRow::new(&grid[Line(line)])));
    rows.clear();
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
