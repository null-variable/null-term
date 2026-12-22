//! The only crate that touches `alacritty_terminal`.

pub use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::{
    Term,
    event::{Event as VtEvent, EventListener, WindowSize},
    grid::{Dimensions, Scroll},
    index::{Column, Line, Point},
    term::{Config, TermDamage, TermMode, cell::Flags, color::Colors},
    vte::ansi::{Color as VtColor, CursorShape as VtCursorShape, NamedColor, Processor},
};
use mux_protocol::{
    Color, Cursor, CursorShape, Frame, FrameVersion, GridSize, Modes, Row, Run, RunKind,
    ScrollInfo, ScrollTo, Style, TextPoint, TextRange,
};
use std::{
    sync::{Arc, Mutex},
    time::Instant,
};

const SCROLLBACK_LINES: usize = 10_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TermEvent {
    /// Reply bytes the terminal owes to the program.
    Reply(String),
    Title(String),
    Bell,
    ClipboardStore(String),
}

#[derive(Clone, Default)]
struct Listener(Arc<Mutex<Vec<VtEvent>>>);

impl EventListener for Listener {
    fn send_event(&self, event: VtEvent) {
        self.0.lock().unwrap().push(event);
    }
}

struct Size(GridSize);

impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.screen_lines()
    }
    fn screen_lines(&self) -> usize {
        self.0.rows as usize
    }
    fn columns(&self) -> usize {
        self.0.cols as usize
    }
}

pub struct Terminal {
    term: Term<Listener>,
    parser: Processor,
    listener: Listener,
    size: GridSize,
    version: FrameVersion,
    /// Version at which each viewport row last changed.
    row_versions: Vec<FrameVersion>,
}

impl Terminal {
    pub fn new(size: GridSize) -> Self {
        let size = clamp(size);
        let listener = Listener::default();
        let config = Config {
            scrolling_history: SCROLLBACK_LINES,
            ..Config::default()
        };
        Self {
            term: Term::new(config, &Size(size), listener.clone()),
            parser: Processor::new(),
            listener,
            size,
            version: 1,
            row_versions: vec![1; size.rows as usize],
        }
    }

    pub fn size(&self) -> GridSize {
        self.size
    }

    pub fn advance(&mut self, bytes: &[u8]) -> Vec<TermEvent> {
        self.parser.advance(&mut self.term, bytes);
        self.stamp_damage();
        self.drain_events()
    }

    /// When a synchronized update (mode 2026) must be shown even if the program never ends it.
    pub fn sync_deadline(&self) -> Option<Instant> {
        self.parser.sync_timeout().sync_timeout()
    }

    pub fn end_sync(&mut self) -> Vec<TermEvent> {
        self.parser.stop_sync(&mut self.term);
        self.stamp_damage();
        self.drain_events()
    }

    pub fn resize(&mut self, size: GridSize) {
        self.size = clamp(size);
        self.term.resize(Size(self.size));
        self.row_versions = vec![self.version; self.size.rows as usize];
        self.stamp_all();
    }

    pub fn scroll(&mut self, to: ScrollTo) {
        self.term.scroll_display(match to {
            ScrollTo::Bottom => Scroll::Bottom,
            ScrollTo::Delta(lines) => Scroll::Delta(lines),
        });
        self.stamp_damage();
    }

    /// Lines the terminal wrapped itself are joined again.
    pub fn text(&self, range: TextRange) -> String {
        let history = self.term.grid().history_size();
        let last_line = history + self.size.rows as usize - 1;
        if range.start.line as usize > last_line {
            return String::new();
        }
        let point = |at: TextPoint| {
            let line = (at.line as usize).min(last_line) as i32 - history as i32;
            Point::new(Line(line), Column(at.col.min(self.size.cols - 1) as usize))
        };
        let (start, end) = (point(range.start), point(range.end));
        let text = |start: Point, mut end: Point| {
            // For the blank left when a double-width character wraps, `bounds_to_string` would add
            // a character from the line above.
            let last = &self.term.grid()[end];
            if last.flags.contains(Flags::LEADING_WIDE_CHAR_SPACER) {
                end.column -= 1;
            }
            self.term.bounds_to_string(start, end)
        };
        if !range.block {
            return text(start, end);
        }
        let lines: Vec<_> = (start.line.0..=end.line.0)
            .map(|line| {
                let at = |column| Point::new(Line(line), column);
                text(at(start.column), at(end.column)).trim_end().to_owned()
            })
            .collect();
        lines.join("\n")
    }

    /// `since` 0 returns every row.
    pub fn frame(&self, since: FrameVersion) -> Frame {
        // A version from the future belongs to another terminal, so resend everything.
        let since = if since > self.version { 0 } else { since };
        let changed = self
            .row_versions
            .iter()
            .enumerate()
            .filter(|(_, version)| **version > since)
            .map(|(row, _)| (row as u16, self.row(row)))
            .collect();
        let grid = self.term.grid();
        Frame {
            version: self.version,
            cols: self.size.cols,
            rows: self.size.rows,
            changed,
            cursor: self.cursor(),
            modes: modes(*self.term.mode()),
            scroll: ScrollInfo {
                offset: grid.display_offset() as u32,
                history: grid.history_size() as u32,
            },
        }
    }

    fn cursor(&self) -> Option<Cursor> {
        let shape = match self.term.cursor_style().shape {
            _ if !self.term.mode().contains(TermMode::SHOW_CURSOR) => CursorShape::Hidden,
            VtCursorShape::Block => CursorShape::Block,
            VtCursorShape::Underline => CursorShape::Underline,
            VtCursorShape::Beam => CursorShape::Beam,
            VtCursorShape::HollowBlock => CursorShape::HollowBlock,
            VtCursorShape::Hidden => CursorShape::Hidden,
        };
        let grid = self.term.grid();
        let point = grid.cursor.point;
        let row = point.line.0 + grid.display_offset() as i32;
        (row < self.size.rows as i32).then_some(Cursor {
            row: row as u16,
            col: point.column.0 as u16,
            shape,
        })
    }

    fn row(&self, row: usize) -> Row {
        let grid = self.term.grid();
        let line = &grid[Line(row as i32 - grid.display_offset() as i32)];
        let colors = self.term.colors();
        let mut runs: Vec<Run> = Vec::new();
        for col in 0..self.size.cols as usize {
            let cell = &line[Column(col)];
            if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                continue;
            }
            let zerowidth = cell.zerowidth().unwrap_or_default();
            let wide = cell.flags.contains(Flags::WIDE_CHAR);
            let kind = match (zerowidth.is_empty(), wide) {
                (false, _) => RunKind::Cluster,
                (true, true) => RunKind::Wide,
                (true, false) => RunKind::Narrow,
            };
            let style = style(cell.fg, cell.bg, cell.flags, colors);
            // Tabs are stored in the grid as '\t'.
            let c = if cell.c.is_control() { ' ' } else { cell.c };
            let cols = if wide { 2 } else { 1 };
            match runs.last_mut() {
                Some(run) if kind != RunKind::Cluster && run.kind == kind && run.style == style => {
                    run.text.push(c);
                    run.cols += cols;
                }
                _ => {
                    let mut text = String::from(c);
                    text.extend(zerowidth);
                    runs.push(Run {
                        col: col as u16,
                        cols,
                        text,
                        kind,
                        style,
                    });
                }
            }
        }
        if let Some(last) = runs.last_mut()
            && last.style == Style::default()
            && last.kind == RunKind::Narrow
        {
            last.text.truncate(last.text.trim_end_matches(' ').len());
            last.cols = last.text.chars().count() as u16;
            if last.text.is_empty() {
                runs.pop();
            }
        }
        Row { runs }
    }

    fn stamp_damage(&mut self) {
        let version = self.version + 1;
        match self.term.damage() {
            TermDamage::Full => self.row_versions.fill(version),
            TermDamage::Partial(lines) => {
                for line in lines {
                    self.row_versions[line.line] = version;
                }
            }
        }
        self.term.reset_damage();
        self.version = version;
    }

    fn stamp_all(&mut self) {
        self.version += 1;
        self.row_versions.fill(self.version);
        self.term.reset_damage();
    }

    fn drain_events(&mut self) -> Vec<TermEvent> {
        let events = std::mem::take(&mut *self.listener.0.lock().unwrap());
        events
            .into_iter()
            .filter_map(|event| match event {
                VtEvent::PtyWrite(text) => Some(TermEvent::Reply(text)),
                VtEvent::Title(title) => Some(TermEvent::Title(title)),
                VtEvent::ResetTitle => Some(TermEvent::Title(String::new())),
                VtEvent::Bell => Some(TermEvent::Bell),
                VtEvent::ClipboardStore(_, text) => Some(TermEvent::ClipboardStore(text)),
                VtEvent::TextAreaSizeRequest(format) => {
                    Some(TermEvent::Reply(format(WindowSize {
                        num_lines: self.size.rows,
                        num_cols: self.size.cols,
                        cell_width: self.size.cell_px.0,
                        cell_height: self.size.cell_px.1,
                    })))
                }
                // shortcut: theme colors live in the GUI, so only colors a program set itself are
                // answered. Upgrade when the mux receives the active theme (S5).
                VtEvent::ColorRequest(index, format) => {
                    self.term.colors()[index].map(|rgb| TermEvent::Reply(format(rgb)))
                }
                _ => None,
            })
            .collect()
    }
}

/// alacritty_terminal needs at least two columns to place a double-width character.
fn clamp(size: GridSize) -> GridSize {
    GridSize {
        cols: size.cols.max(2),
        rows: size.rows.max(1),
        ..size
    }
}

fn style(fg: VtColor, bg: VtColor, flags: Flags, colors: &Colors) -> Style {
    Style {
        fg: color(fg, colors),
        bg: color(bg, colors),
        bold: flags.contains(Flags::BOLD),
        dim: flags.contains(Flags::DIM),
        italic: flags.contains(Flags::ITALIC),
        underline: flags.intersects(Flags::ALL_UNDERLINES),
        strikeout: flags.contains(Flags::STRIKEOUT),
        inverse: flags.contains(Flags::INVERSE),
        hidden: flags.contains(Flags::HIDDEN),
    }
}

fn color(color: VtColor, colors: &Colors) -> Color {
    let index = match color {
        VtColor::Spec(rgb) => return Color::Rgb(rgb.r, rgb.g, rgb.b),
        VtColor::Indexed(index) => index as usize,
        VtColor::Named(name) => name as usize,
    };
    if let Some(rgb) = colors[index] {
        return Color::Rgb(rgb.r, rgb.g, rgb.b);
    }
    const DIM_BLACK: usize = NamedColor::DimBlack as usize;
    const DIM_WHITE: usize = NamedColor::DimWhite as usize;
    match index {
        0..=255 => Color::Indexed(index as u8),
        // The dim flag travels separately in `Style`.
        DIM_BLACK..=DIM_WHITE => Color::Indexed((index - DIM_BLACK) as u8),
        _ if index == NamedColor::Background as usize => Color::Background,
        _ => Color::Foreground,
    }
}

fn modes(mode: TermMode) -> Modes {
    Modes {
        app_cursor: mode.contains(TermMode::APP_CURSOR),
        bracketed_paste: mode.contains(TermMode::BRACKETED_PASTE),
        alt_screen: mode.contains(TermMode::ALT_SCREEN),
        alternate_scroll: mode.contains(TermMode::ALTERNATE_SCROLL),
        mouse_click: mode.contains(TermMode::MOUSE_REPORT_CLICK),
        mouse_drag: mode.contains(TermMode::MOUSE_DRAG),
        mouse_motion: mode.contains(TermMode::MOUSE_MOTION),
        mouse_sgr: mode.contains(TermMode::SGR_MOUSE),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn terminal(cols: u16, rows: u16) -> Terminal {
        Terminal::new(GridSize {
            cols,
            rows,
            cell_px: (8, 16),
        })
    }

    fn text(row: &Row) -> String {
        row.runs.iter().map(|run| run.text.as_str()).collect()
    }

    #[test]
    fn frames_carry_only_rows_changed_since_the_given_version() {
        let mut term = terminal(20, 4);
        term.advance(b"one\r\ntwo");
        let first = term.frame(0);
        assert_eq!(first.changed.len(), 4);
        assert_eq!(text(&first.changed[0].1), "one");

        term.advance(b"!");
        let next = term.frame(first.version);
        assert_eq!(next.changed.len(), 1);
        assert_eq!(next.changed[0].0, 1);
        assert_eq!(text(&next.changed[0].1), "two!");
        assert!(term.frame(next.version).changed.is_empty());
        assert_eq!(term.frame(u64::MAX).changed.len(), 4);
    }

    #[test]
    fn wide_and_combining_characters_keep_their_columns() {
        let mut term = terminal(20, 2);
        term.advance("a한글e\u{301}b".as_bytes());
        let frame = term.frame(0);
        let runs: Vec<_> = frame.changed[0]
            .1
            .runs
            .iter()
            .map(|run| (run.col, run.cols, run.kind, run.text.as_str()))
            .collect();
        assert_eq!(
            runs,
            [
                (0, 1, RunKind::Narrow, "a"),
                (1, 4, RunKind::Wide, "한글"),
                (5, 1, RunKind::Cluster, "e\u{301}"),
                (6, 1, RunKind::Narrow, "b"),
            ]
        );
        assert_eq!(frame.cursor.unwrap().col, 7);
    }

    #[test]
    fn unfinished_synchronized_update_appears_after_end_sync() {
        let mut term = terminal(20, 2);
        term.advance(b"\x1b[?2026hhidden");
        assert!(term.sync_deadline().is_some());
        assert_eq!(text(&term.frame(0).changed[0].1), "");
        term.end_sync();
        assert!(term.sync_deadline().is_none());
        assert_eq!(text(&term.frame(0).changed[0].1), "hidden");
    }

    #[test]
    fn scrolling_shows_history_and_resize_resends_all_rows() {
        let mut term = terminal(10, 2);
        term.advance(b"1\r\n2\r\n3\r\n4");
        term.scroll(ScrollTo::Delta(1));
        let frame = term.frame(0);
        assert_eq!(text(&frame.changed[0].1), "2");
        assert_eq!((frame.scroll.offset, frame.scroll.history), (1, 2));

        term.resize(GridSize {
            cols: 0,
            rows: 3,
            cell_px: (8, 16),
        });
        assert_eq!(term.frame(frame.version).changed.len(), 3);
        assert_eq!(term.size().cols, 2);
    }

    #[test]
    fn text_spans_scrollback_and_joins_wrapped_lines() {
        let mut term = terminal(4, 2);
        term.advance("abcdef\r\n한글x".as_bytes());
        let text = |start: (u32, u16), end: (u32, u16), block| {
            let point = |(line, col)| TextPoint { line, col };
            term.text(TextRange {
                start: point(start),
                end: point(end),
                block,
            })
        };
        assert_eq!(text((0, 0), (3, 3), false), "abcdef\n한글x");
        assert_eq!(text((0, 2), (1, 0), false), "cde");
        assert_eq!(text((0, 1), (1, 2), true), "bc\nf");
        // Either half of a double-width character selects all of it.
        assert_eq!(text((2, 1), (2, 1), false), "한");
        assert_eq!(text((3, 0), (u32::MAX, u16::MAX), false), "x");
        assert_eq!(text((9, 0), (9, 0), false), "");

        let mut term = terminal(4, 3);
        term.advance("zzzzabc한".as_bytes());
        let range = TextRange {
            start: TextPoint { line: 1, col: 0 },
            end: TextPoint { line: 1, col: 3 },
            block: false,
        };
        assert_eq!(term.text(range), "abc");
    }

    #[test]
    fn device_status_query_is_answered() {
        let mut term = terminal(10, 2);
        assert_eq!(
            term.advance(b"\x1b[6n"),
            [TermEvent::Reply("\x1b[1;1R".into())]
        );
    }
}
