//! Turns a terminal into bytes and back, so that another mux can go on with it.
//!
//! `alacritty_terminal` keeps some of its state to itself. That is found out by trying what the
//! terminal does, on a grid that is put back afterwards.

use crate::{
    Command, Terminal, Unmarked, graphics::Graphics, options, osc::Scanner, packed::PackedRow,
    sixel,
};
use alacritty_terminal::{
    Term,
    event::{Event as VtEvent, EventListener},
    grid::{Cursor, Dimensions, Grid},
    index::{Column, Line, Point},
    term::{
        TermMode,
        cell::Cell,
        color::{COUNT, Colors},
    },
    vte::ansi::{
        CharsetIndex, CursorShape, CursorStyle, Handler, Mode, NamedMode, NamedPrivateMode,
        Processor, Rgb, StandardCharset, TabulationClearMode,
    },
};
use memchr::memrchr;
use mux_protocol::{FrameVersion, GridSize, ScrollTo};
use serde::{Deserialize, Serialize};
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

const ESC: u8 = 0x1b;
/// shortcut: a longer sequence that is cut off by the change of the mux ends up as text. Upgrade by
/// waiting for its end if programs turn out to send such ones often.
const MAX_TAIL: usize = 8 * 1024;
/// A character without its last byte.
const MAX_PARTIAL_CHAR: usize = 3;

const CHARSETS: [CharsetIndex; 4] = [
    CharsetIndex::G0,
    CharsetIndex::G1,
    CharsetIndex::G2,
    CharsetIndex::G3,
];
const SHAPES: [CursorShape; 5] = [
    CursorShape::Block,
    CursorShape::Underline,
    CursorShape::Beam,
    CursorShape::HollowBlock,
    CursorShape::Hidden,
];
const PRIVATE_MODES: [(TermMode, NamedPrivateMode); 13] = [
    (TermMode::URGENCY_HINTS, NamedPrivateMode::UrgencyHints),
    (TermMode::SHOW_CURSOR, NamedPrivateMode::ShowCursor),
    (TermMode::APP_CURSOR, NamedPrivateMode::CursorKeys),
    (
        TermMode::MOUSE_REPORT_CLICK,
        NamedPrivateMode::ReportMouseClicks,
    ),
    (
        TermMode::MOUSE_DRAG,
        NamedPrivateMode::ReportCellMouseMotion,
    ),
    (
        TermMode::MOUSE_MOTION,
        NamedPrivateMode::ReportAllMouseMotion,
    ),
    (TermMode::FOCUS_IN_OUT, NamedPrivateMode::ReportFocusInOut),
    (TermMode::BRACKETED_PASTE, NamedPrivateMode::BracketedPaste),
    (TermMode::SGR_MOUSE, NamedPrivateMode::SgrMouse),
    (TermMode::UTF8_MOUSE, NamedPrivateMode::Utf8Mouse),
    (
        TermMode::ALTERNATE_SCROLL,
        NamedPrivateMode::AlternateScroll,
    ),
    (TermMode::LINE_WRAP, NamedPrivateMode::LineWrap),
    (TermMode::ORIGIN, NamedPrivateMode::Origin),
];

#[derive(Serialize, Deserialize)]
struct Saved {
    size: GridSize,
    scrollback: usize,
    version: FrameVersion,
    prompt: u64,
    running: Option<u64>,
    unmarked: Unmarked,
    commands: Vec<(u64, SavedCommand)>,
    osc: Scanner,
    graphics: Graphics,
    unfinished: Vec<u8>,
    packed: VecDeque<PackedRow>,
    above: usize,
    primary: Screen,
    alternate: Option<Screen>,
    /// The bits of `TermMode`.
    modes: u32,
    /// An index into `CHARSETS`.
    charset: usize,
    /// The first line, and the one after the last.
    region: (usize, usize),
    tabs: Vec<usize>,
    colors: Vec<(usize, Rgb)>,
    /// An index into `SHAPES`, and whether it blinks.
    cursor: Option<(usize, bool)>,
    title: Option<String>,
    titles: Vec<Option<String>>,
}

#[derive(Serialize, Deserialize)]
struct SavedCommand {
    text: String,
    /// How long ago it started.
    started: Option<Duration>,
    end: Option<(Option<i64>, Duration)>,
}

#[derive(Serialize, Deserialize)]
struct Screen {
    grid: Grid<Cell>,
    cursor: SavedCursor,
    saved_cursor: SavedCursor,
}

#[derive(Serialize, Deserialize)]
struct SavedCursor {
    point: Point,
    template: Cell,
    /// Which of `CHARSETS` draw lines.
    drawing: [bool; 4],
    input_needs_wrap: bool,
}

impl Screen {
    fn new(grid: &Grid<Cell>) -> Self {
        let mut grid = grid.clone();
        grid.truncate();
        Self {
            cursor: SavedCursor::new(&grid.cursor),
            saved_cursor: SavedCursor::new(&grid.saved_cursor),
            grid,
        }
    }

    fn restore(self) -> Grid<Cell> {
        let mut grid = self.grid;
        grid.cursor = self.cursor.restore();
        grid.saved_cursor = self.saved_cursor.restore();
        grid
    }
}

impl SavedCursor {
    fn new(cursor: &Cursor<Cell>) -> Self {
        Self {
            point: cursor.point,
            template: cursor.template.clone(),
            drawing: CHARSETS.map(|index| cursor.charsets[index] != StandardCharset::Ascii),
            input_needs_wrap: cursor.input_needs_wrap,
        }
    }

    fn restore(self) -> Cursor<Cell> {
        let mut cursor = Cursor {
            point: self.point,
            template: self.template,
            input_needs_wrap: self.input_needs_wrap,
            ..Cursor::default()
        };
        for (index, drawing) in CHARSETS.into_iter().zip(self.drawing) {
            if drawing {
                cursor.charsets[index] = StandardCharset::SpecialCharacterAndLineDrawing;
            }
        }
        cursor
    }
}

impl Terminal {
    /// Call `end_sync` before, as what a synchronized update holds back is lost otherwise. The
    /// terminal can still be used afterwards.
    pub fn save(&mut self) -> Vec<u8> {
        self.pack();
        let modes = self.term.mode().bits();
        let alternate = self.is_alt_screen().then(|| self.term.grid().clone());
        if alternate.is_some() {
            self.term.swap_alt();
        }
        let grid = self.term.grid().clone();
        let charset = charset(&mut self.term);
        let region = region(&mut self.term, modes);
        let tabs = tabs(&mut self.term);
        *self.term.grid_mut() = grid;
        let primary = Screen::new(self.term.grid());
        let (title, titles) = self.titles();
        let style = self.term.cursor_style();
        let default = options(self.scrollback).default_cursor_style;
        let shape = SHAPES.iter().position(|shape| *shape == style.shape);
        let commands = self.commands.iter().map(|(prompt, command)| {
            let command = SavedCommand {
                text: command.text.clone(),
                started: command.started.map(|started| started.elapsed()),
                end: command.end,
            };
            (*prompt, command)
        });
        let saved = Saved {
            size: self.size,
            scrollback: self.scrollback,
            version: self.version,
            prompt: self.prompt,
            running: self.running,
            unmarked: self.unmarked.clone(),
            commands: commands.collect(),
            // The parser ignores what is inside, which can be longer than the tail.
            unfinished: match self.osc.picture_start() {
                // Without the final letter, the rest could be taken for one.
                Some(sixel::START) => b"\x1bPq".to_vec(),
                Some(start) => start.to_vec(),
                None => unfinished(&self.tail).to_vec(),
            },
            osc: std::mem::take(&mut self.osc),
            graphics: std::mem::take(&mut self.graphics),
            packed: std::mem::take(&mut self.packed),
            above: self.above,
            primary,
            alternate: alternate.as_ref().map(Screen::new),
            modes,
            charset,
            region,
            tabs,
            colors: colors(self.term.colors()),
            cursor: shape
                .filter(|_| style != default)
                .map(|shape| (shape, style.blinking)),
            title,
            titles,
        };
        let bytes = postcard::to_stdvec(&saved).expect("everything in it can be written");
        self.osc = saved.osc;
        self.graphics = saved.graphics;
        self.packed = saved.packed;
        if let Some(alternate) = alternate {
            self.term.swap_alt();
            *self.term.grid_mut() = alternate;
        }
        self.listener.0.lock().unwrap().clear();
        self.stamp_all();
        bytes
    }

    pub fn restore(bytes: &[u8]) -> Result<Self, postcard::Error> {
        Ok(Self::rebuild(postcard::from_bytes(bytes)?))
    }

    /// Keeps only the output, for a new shell that goes on below it.
    pub fn reopen(bytes: &[u8]) -> Result<Self, postcard::Error> {
        let mut saved: Saved = postcard::from_bytes(bytes)?;
        saved.running = None;
        saved.unmarked = Unmarked::default();
        saved.osc = Scanner::default();
        saved.graphics.give_up();
        saved.unfinished.clear();
        saved.alternate = None;
        saved.modes = Self::new(saved.size).term.mode().bits();
        saved.charset = 0;
        saved.region = (0, saved.size.rows as usize);
        saved.tabs = (0..saved.size.cols as usize).step_by(8).collect();
        saved.colors.clear();
        saved.cursor = None;
        saved.title = None;
        saved.titles.clear();
        saved.primary.cursor.drawing = [false; 4];
        saved.primary.saved_cursor = SavedCursor::new(&Cursor::default());
        let mut terminal = Self::rebuild(saved);
        terminal.scroll(ScrollTo::Bottom);
        // A scrolling region can have left the cursor above some of the output.
        let grid = terminal.term.grid();
        let has_text = |line: &i32| grid[Line(*line)][..].iter().any(|cell| cell.c != ' ');
        let last = (0..terminal.size.rows as i32).rev().find(has_text);
        let line = last.unwrap_or(0).max(grid.cursor.point.line.0);
        terminal.term.goto(line, 0);
        terminal.advance(b"\x1b[0m\r\n");
        Ok(terminal)
    }

    fn rebuild(saved: Saved) -> Self {
        let mut terminal = Self::new(saved.size);
        terminal.scrollback = saved.scrollback;
        terminal.version = saved.version;
        terminal.prompt = saved.prompt;
        terminal.running = saved.running;
        terminal.unmarked = saved.unmarked;
        // Not known anymore.
        terminal.is_typed_into = true;
        terminal.osc = saved.osc;
        terminal.graphics = saved.graphics;
        let now = Instant::now();
        let commands = saved.commands.into_iter().map(|(prompt, command)| {
            let started = command.started;
            let command = Command {
                text: command.text,
                started: started.map(|ago| now.checked_sub(ago).unwrap_or(now)),
                end: command.end,
            };
            (prompt, command)
        });
        terminal.commands = commands.collect();
        terminal.set_titles(saved.title, saved.titles);

        let term = &mut terminal.term;
        term.set_options(options(saved.scrollback));
        for (index, color) in saved.colors {
            term.set_color(index, color);
        }
        if let Some((shape, blinking)) = saved.cursor {
            let shape = SHAPES.get(shape).copied().unwrap_or_default();
            term.set_cursor_style(Some(CursorStyle { shape, blinking }));
        }
        term.clear_tabs(TabulationClearMode::All);
        for column in saved.tabs {
            term.goto(0, column);
            term.set_horizontal_tabstop();
        }
        term.set_scrolling_region(saved.region.0 + 1, Some(saved.region.1));
        let charset = CHARSETS.get(saved.charset).copied().unwrap_or_default();
        term.set_active_charset(charset);
        set_modes(term, TermMode::from_bits_truncate(saved.modes));

        // All of the above moves the cursor.
        *term.grid_mut() = saved.primary.restore();
        terminal.packed = saved.packed;
        terminal.above = saved.above.min(terminal.packed.len());
        if !terminal.packed.is_empty() {
            terminal.mark_top();
        }
        if let Some(alternate) = saved.alternate {
            terminal.term.swap_alt();
            *terminal.term.grid_mut() = alternate.restore();
        }
        terminal
            .parser
            .advance(&mut terminal.term, &saved.unfinished);
        terminal.tail = saved.unfinished;
        terminal.listener.0.lock().unwrap().clear();
        terminal.stamp_all();
        terminal
    }

    /// Remembers the output that a sequence may have started in.
    pub(crate) fn keep_tail(&mut self, bytes: &[u8]) {
        let start = memrchr(ESC, bytes);
        if start.is_some() {
            self.tail.clear();
        }
        let bytes = &bytes[start.unwrap_or(0)..];
        if self.tail.len() + bytes.len() <= MAX_TAIL {
            self.tail.extend_from_slice(bytes);
            return;
        }
        self.tail
            .extend_from_slice(&bytes[bytes.len().saturating_sub(MAX_PARTIAL_CHAR)..]);
        let excess = self.tail.len().saturating_sub(MAX_PARTIAL_CHAR);
        self.tail.drain(..excess);
    }

    /// The title, and those that the program put aside.
    fn titles(&mut self) -> (Option<String>, Vec<Option<String>>) {
        self.take_title();
        self.term.set_options(options(self.scrollback));
        let title = self.take_title().flatten();
        let mut titles = Vec::new();
        loop {
            self.term.pop_title();
            let Some(title) = self.take_title() else {
                break;
            };
            titles.push(title);
        }
        titles.reverse();
        self.set_titles(title.clone(), titles.clone());
        (title, titles)
    }

    /// The title that the terminal has announced since the last call.
    fn take_title(&mut self) -> Option<Option<String>> {
        let events = std::mem::take(&mut *self.listener.0.lock().unwrap());
        events.into_iter().rev().find_map(|event| match event {
            VtEvent::Title(title) => Some(Some(title)),
            VtEvent::ResetTitle => Some(None),
            _ => None,
        })
    }

    fn set_titles(&mut self, title: Option<String>, titles: Vec<Option<String>>) {
        for title in titles {
            self.term.set_title(title);
            self.term.push_title();
        }
        self.term.set_title(title);
    }
}

fn charset<T: EventListener>(term: &mut Term<T>) -> usize {
    let insert = term.mode().contains(TermMode::INSERT);
    let is_active = |index: &CharsetIndex| {
        for other in CHARSETS {
            term.configure_charset(other, StandardCharset::Ascii);
        }
        term.configure_charset(*index, StandardCharset::SpecialCharacterAndLineDrawing);
        term.unset_mode(Mode::Named(NamedMode::Insert));
        term.grid_mut().cursor.point = Point::default();
        term.grid_mut().cursor.input_needs_wrap = false;
        term.input('q');
        term.grid()[Line(0)][Column(0)].c != 'q'
    };
    let active = CHARSETS.iter().position(is_active).unwrap_or_default();
    if insert {
        term.set_mode(Mode::Named(NamedMode::Insert));
    }
    active
}

fn region<T: EventListener>(term: &mut Term<T>, modes: u32) -> (usize, usize) {
    // With this mode, lines count from the start of the region and stop at its end.
    term.set_private_mode(NamedPrivateMode::Origin.into());
    let first = term.grid().cursor.point.line.0;
    term.goto(term.screen_lines() as i32, 0);
    let last = term.grid().cursor.point.line.0;
    if !TermMode::from_bits_truncate(modes).contains(TermMode::ORIGIN) {
        term.unset_private_mode(NamedPrivateMode::Origin.into());
    }
    (first as usize, last as usize + 1)
}

/// Leaves out the first column, where no tab ends.
fn tabs<T: EventListener>(term: &mut Term<T>) -> Vec<usize> {
    let last = term.columns() - 1;
    let mut tabs = Vec::new();
    term.grid_mut().cursor.point = Point::default();
    term.grid_mut().cursor.input_needs_wrap = false;
    while term.grid().cursor.point.column.0 < last {
        term.put_tab(1);
        tabs.push(term.grid().cursor.point.column.0);
    }
    tabs
}

fn colors(colors: &Colors) -> Vec<(usize, Rgb)> {
    (0..COUNT)
        .filter_map(|index| Some((index, colors[index]?)))
        .collect()
}

/// Leaves the alternate screen to the caller.
fn set_modes<T: EventListener>(term: &mut Term<T>, modes: TermMode) {
    for (mode, private) in PRIVATE_MODES {
        if modes.contains(mode) {
            term.set_private_mode(private.into());
        } else {
            term.unset_private_mode(private.into());
        }
    }
    if modes.contains(TermMode::INSERT) {
        term.set_mode(Mode::Named(NamedMode::Insert));
    }
    if modes.contains(TermMode::LINE_FEED_NEW_LINE) {
        term.set_mode(Mode::Named(NamedMode::LineFeedNewLine));
    }
    if modes.contains(TermMode::APP_KEYPAD) {
        term.set_keypad_application_mode();
    }
}

/// The end of `tail` that the parser still waits to see the rest of.
fn unfinished(tail: &[u8]) -> &[u8] {
    if is_finished(tail) {
        return &[];
    }
    let partial = (1..=MAX_PARTIAL_CHAR.min(tail.len())).find(|len| {
        let needed = match tail[tail.len() - len] {
            0xc2..=0xdf => 2,
            0xe0..=0xef => 3,
            0xf0..=0xf4 => 4,
            _ => 0,
        };
        needed > *len
    });
    match partial.map(|len| tail.split_at(tail.len() - len)) {
        Some((before, partial)) if is_finished(before) => partial,
        _ => tail,
    }
}

/// Whether a character after `bytes` would be printed as it is.
fn is_finished(bytes: &[u8]) -> bool {
    #[derive(Default)]
    struct Printed(String);
    impl Handler for Printed {
        fn input(&mut self, c: char) {
            self.0.push(c);
        }
    }

    let mut parser: Processor = Processor::new();
    let mut printed = Printed::default();
    parser.advance(&mut printed, bytes);
    printed.0.clear();
    parser.advance(&mut printed, b"x");
    printed.0 == "x"
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TermEvent;
    use mux_protocol::Frame;

    fn terminal() -> Terminal {
        Terminal::new(GridSize {
            cols: 20,
            rows: 6,
            cell_px: (8, 16),
        })
    }

    fn frame(term: &Terminal) -> Frame {
        Frame {
            version: 0,
            ..term.frame(0)
        }
    }

    fn check(kept: &mut Terminal, restored: &mut Terminal, step: &str) {
        assert_eq!(frame(kept), frame(restored), "{step}");
        for term in [&mut *kept, &mut *restored] {
            term.scroll(ScrollTo::Delta(5));
        }
        assert_eq!(frame(kept), frame(restored), "{step}, scrolled up");
        for term in [kept, restored] {
            term.scroll(ScrollTo::Bottom);
        }
    }

    #[test]
    fn a_restored_terminal_goes_on_wherever_the_output_was_cut() {
        let lines: String = (0..12).map(|i| format!("line {i}\r\n")).collect();
        let output = [
            lines.as_str(),
            "\x1b]0;first\x07\x1b[22t\x1b]0;제목\x1b\\",
            "\x1b[1;31m한글 \x1b[38;2;1;2;3me\u{301}\x1b[0m\r\n",
            "\x1b]8;;https://example.com\x1b\\link\x1b]8;;\x1b\\ \u{1f600}\r\n",
            // Tab stops, then line drawing in the second character set.
            "\x1b[3g\x1b[5G\x1bH\x1b[11G\x1bH\r\ta\tb\r\n\x1b)0\x0eqqx\x0fq\r\n",
            // A changed color, a saved cursor and the shape of the cursor.
            "\x1b]4;1;rgb:11/22/33\x07\x1b[31mred\x1b7\x1b[5 q\x1b[?2004h\x1b[?1002h\x1b[?1006h",
            "\x1b[2;4r\x1b[?6h\x1b[3;1Hin\r\nthe\r\nregion\x1b[4hX\x1b[4l\x1b[?6l",
            "\x1b[?1049h\x1b[Hother \x1b[7mscreen\x1b[0m\r\n\tx\r\n\r\n\r\ny",
            "\x1b[?2026hat once\x1b[?2026l",
            "\x1b[?1049l\x1b8back\x1b[r\x1b[6;1H\r\n\tend\x1b[23t\x1b[6n",
        ]
        .concat()
        .into_bytes();
        for cut in 0..=output.len() {
            let (before, after) = output.split_at(cut);
            let mut kept = terminal();
            kept.advance(before);
            kept.end_sync();
            let bytes = kept.save();
            let mut restored = Terminal::restore(&bytes).unwrap();
            check(&mut kept, &mut restored, &format!("cut at {cut}"));

            let mut whole = terminal();
            whole.advance(before);
            let expected = whole.advance(after);
            assert_eq!(restored.advance(after), expected, "cut at {cut}");
            assert_eq!(kept.advance(after), expected, "kept, cut at {cut}");
            check(&mut whole, &mut restored, &format!("end, cut at {cut}"));
            check(&mut whole, &mut kept, &format!("end, kept, cut at {cut}"));
        }
    }

    #[test]
    fn packed_lines_and_commands_come_along() {
        let mut kept = terminal();
        kept.advance(b"\x1b]133;A\x07$ \x1b]133;C;cmdline_url=make\x07");
        let lines: String = (0..500).map(|i| format!("line {i}\r\n")).collect();
        kept.advance(lines.as_bytes());
        kept.pack();
        let mut restored = Terminal::restore(&kept.save()).unwrap();
        assert!(!restored.packed.is_empty());
        assert!(restored.frame(kept.version).changed.is_empty());
        for term in [&mut kept, &mut restored] {
            term.advance(b"more\r\nlines\r\n");
            assert!(!term.packed.is_empty());
        }
        check(&mut kept, &mut restored, "more output");

        let ended = restored.advance(b"\x1b]133;D;2\x07");
        let [
            TermEvent::CommandFinished {
                command, exit_code, ..
            },
        ] = &ended[..]
        else {
            panic!("{ended:?}");
        };
        assert_eq!((command.as_str(), *exit_code), ("make", Some(2)));
        assert_eq!(restored.command(), "make");

        // Clears the scrollback, packed or not.
        restored.advance(b"\x1b[3J");
        assert!(restored.packed.is_empty());
    }

    #[test]
    fn a_reopened_terminal_has_the_output_but_no_modes() {
        let mut kept = terminal();
        let lines: String = (0..30).map(|i| format!("line {i}\r\n")).collect();
        kept.advance(lines.as_bytes());
        kept.advance(b"\x1b]133;A\x07$ \x1b]133;C;cmdline_url=vim\x07\x1b[31m\x1b[2;4r\x1b)0\x0e");
        kept.advance(b"\x1b[?1002h\x1b[?2004h\x1b[?1049hfull screen\x1b]0;vim");
        let mut term = Terminal::reopen(&kept.save()).unwrap();
        assert_eq!(term.modes(), terminal().modes());
        assert!(term.commands().all(|command| !command.is_running));
        term.advance(b"q new");
        let all = term.search_text();
        let count = |text: &str| {
            let regex = crate::search::pattern(text, false, true).unwrap();
            all.find(&regex, None, mux_protocol::SearchDir::Backward)
                .len()
        };
        assert_eq!((count("line 0"), count("line 29")), (1, 1));
        assert_eq!((count("q new"), count("full")), (1, 0));
    }

    #[test]
    fn pictures_are_kept_even_half_sent() {
        let data = "AAAA".repeat(30 * 30);
        let kitty = format!("a\x1b_Ga=T,f=24,s=30,v=30,i=1,q=2;{data}\x1b\\b");
        let sixel = "a\x1bPq#1;2;100;0;0!30~-!30~-!30~\x1b\\b".to_owned();
        for output in [kitty, sixel] {
            for cut in [3, 20, output.len() / 2, output.len() - 2, output.len()] {
                let mut kept = terminal();
                kept.advance(&output.as_bytes()[..cut]);
                let mut restored = Terminal::restore(&kept.save()).unwrap();
                restored.advance(&output.as_bytes()[cut..]);
                let row = restored.frame(0).changed.remove(0).1;
                assert_eq!(row.runs[0].text, "a", "cut at {cut}");
                assert_eq!(row.images.len(), 1, "cut at {cut}");
                assert!(restored.picture(row.images[0].key, 0).is_some());
            }
        }
    }

    #[test]
    fn sixel_pictures_leave_the_cursor_below_their_start() {
        let mut term = terminal();
        // 30 x 18 pixels, in cells of 8 x 16.
        let events = term.advance(b"ab\x1bP0;1q!30~-!30~-!30~\x1b\\\x1b[6n\x1b[c");
        let replies: Vec<_> = events
            .into_iter()
            .filter_map(|event| match event {
                TermEvent::Reply(text) => Some(text),
                _ => None,
            })
            .collect();
        assert_eq!(replies, ["\x1b[2;3R", "\x1b[?62;4c"]);
        let changed = term.frame(0).changed;
        for (at, (_, row)) in changed.iter().take(2).enumerate() {
            let slice = &row.images[0];
            assert_eq!((slice.col, slice.row), (2, at as u16));
            assert_eq!((slice.cols, slice.rows), (4, 2));
        }
    }

    #[test]
    fn broken_state_is_refused() {
        assert!(Terminal::restore(&[]).is_err());
        let bytes = terminal().save();
        assert!(Terminal::restore(&bytes[..bytes.len() / 2]).is_err());
    }
}
