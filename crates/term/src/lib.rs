//! The only crate that touches `alacritty_terminal`.

mod graphics;
mod link;
mod osc;
mod packed;
mod saved;
pub mod search;
mod sixel;

pub use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::{
    Term,
    event::{Event as VtEvent, EventListener, WindowSize},
    grid::{Dimensions, Scroll},
    index::{Column, Line, Point},
    term::{
        Config, TermDamage, TermMode,
        cell::{Cell, CellExtra, Flags, Hyperlink},
        color::Colors,
        test::TermSize,
    },
    vte::ansi::{
        Color as VtColor, CursorShape as VtCursorShape, CursorStyle, Handler, NamedColor,
        Processor, Rgb,
    },
};
use mux_protocol::{
    Color, CommandEnd, Cursor, CursorShape, Direction, Frame, FrameVersion, GridSize, ImageSlice,
    Modes, Picture, Row, Run, RunKind, ScrollInfo, ScrollTo, SearchDir, Style, TextPoint,
    TextRange, ThemeColors,
};
use packed::PackedRow;
use search::SearchText;
use serde::{Deserialize, Serialize};
use std::{
    borrow::Cow,
    collections::{BTreeMap, VecDeque},
    ops::RangeInclusive,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

/// How many lines a new terminal keeps above the screen.
pub const SCROLLBACK_LINES: u32 = 10_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TermEvent {
    /// Reply bytes the terminal owes to the program.
    Reply(String),
    Title(String),
    Bell,
    ClipboardStore(String),
    /// The directory the shell is in now.
    Cwd(PathBuf),
    /// The title is empty if the program gives none.
    Notify {
        title: String,
        body: String,
    },
    CommandFinished {
        /// Empty if the shell does not tell.
        command: String,
        exit_code: Option<i64>,
        duration: Duration,
    },
    /// The shell shows its prompt, maybe not for the first time.
    Prompt,
    /// Someone finished a line with the enter key, and the program showed it.
    Entered {
        /// What the line had before the first key.
        prompt: String,
        text: String,
    },
    /// A program tells what it is doing.
    Status(agent::Report),
    /// A program asks to copy a file from or to its host. See `osc::copy`.
    CopyAsked(Direction, String),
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

fn options(scrollback: usize) -> Config {
    Config {
        scrolling_history: scrollback,
        // No program can ask for this shape, so it stands for the user's choice.
        default_cursor_style: CursorStyle {
            shape: VtCursorShape::HollowBlock,
            blinking: false,
        },
        ..Config::default()
    }
}

#[derive(Default)]
struct Command {
    /// Empty if the shell does not tell.
    text: String,
    started: Option<Instant>,
    /// The exit code, if the shell tells, and how long the command ran.
    end: Option<(Option<i64>, Duration)>,
}

/// A command that ran in a shell which marks its prompts.
pub struct ShellCommand {
    /// Later commands have higher ones. The first possible one is 1.
    pub number: u64,
    /// Empty if the shell does not tell.
    pub text: String,
    pub is_running: bool,
    /// `None` while it runs, or if the shell does not tell.
    pub exit_code: Option<i64>,
    pub duration: Option<Duration>,
}

/// For a shell that does not mark its prompts. Those where commands were typed with
/// `begin_unmarked` are marked for it.
#[derive(Default, Clone, Serialize, Deserialize)]
struct Unmarked {
    is_active: bool,
    pending: Option<Pending>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Pending {
    number: u64,
    nonce: String,
    text: String,
    /// Ctrl+C also keeps the shell from telling the end.
    is_interrupted: bool,
}

pub struct Terminal {
    term: Term<Listener>,
    parser: Processor,
    osc: osc::Scanner,
    graphics: graphics::Graphics,
    /// Pictures came or went, which the grid does not report.
    has_new_graphics: bool,
    /// Numbers the prompts, to tell neighbouring ones apart.
    prompt: u64,
    /// The prompt whose command runs now.
    running: Option<u64>,
    unmarked: Unmarked,
    last_output: Instant,
    /// Whether the line at the prompt may have text that someone typed.
    is_typed_into: bool,
    /// What the line had before someone began to type in it.
    typed_after: Option<String>,
    /// The same for a line that was finished, until the program shows the line break.
    entered_after: Option<String>,
    /// What is known about the commands, by prompt.
    commands: BTreeMap<u64, Command>,
    listener: Listener,
    size: GridSize,
    version: FrameVersion,
    /// Version at which each viewport row last changed.
    row_versions: Vec<FrameVersion>,
    /// The most lines kept above the screen, packed or not.
    scrollback: usize,
    /// The oldest scrollback lines, which the grid no longer holds.
    packed: VecDeque<PackedRow>,
    /// How many packed lines the user has scrolled up, beyond all lines of the grid.
    above: usize,
    /// Sits in the first cell of the line after the packed ones. The grid does not report that a
    /// program cleared the scrollback, but the cell is gone then.
    marker: Arc<CellExtra>,
    /// The latest output, from its last escape on. See `keep_tail`.
    tail: Vec<u8>,
    /// What programs hear about colors that none of them has set.
    theme: Option<ThemeColors>,
}

impl Terminal {
    pub fn new(size: GridSize) -> Self {
        let size = clamp(size);
        let listener = Listener::default();
        let scrollback = SCROLLBACK_LINES as usize;
        Self {
            term: Term::new(options(scrollback), &Size(size), listener.clone()),
            parser: Processor::new(),
            osc: osc::Scanner::default(),
            graphics: graphics::Graphics::default(),
            has_new_graphics: false,
            prompt: 0,
            running: None,
            unmarked: Unmarked::default(),
            last_output: Instant::now(),
            is_typed_into: false,
            typed_after: None,
            entered_after: None,
            commands: BTreeMap::new(),
            listener,
            size,
            version: 1,
            row_versions: vec![1; size.rows as usize],
            scrollback,
            packed: VecDeque::new(),
            above: 0,
            marker: Arc::default(),
            tail: Vec::new(),
            theme: None,
        }
    }

    pub fn set_theme(&mut self, theme: ThemeColors) {
        self.theme = Some(theme);
    }

    /// Drops the oldest lines over the new limit.
    pub fn set_scrollback(&mut self, lines: u32) {
        let lines = lines as usize;
        if lines == self.scrollback {
            return;
        }
        self.scrollback = lines;
        self.term.set_options(options(lines));
        // Only repeats the title.
        self.listener.0.lock().unwrap().clear();
        self.trim_packed();
        self.stamp_damage();
    }

    /// Moves the scrollback into a compact form. Packing a line takes about
    /// as long as parsing it, so call this now and then rather than for all output.
    pub fn pack(&mut self) {
        let history = self.term.grid().history_size();
        // One line stays behind to carry the marker.
        if self.is_alt_screen() || history < 2 {
            return;
        }
        let offset = self.offset();
        let grid = self.term.grid_mut();
        let lines = -(history as i32)..-1;
        self.packed
            .extend(lines.map(|line| PackedRow::new(&grid[Line(line)])));
        grid.update_history(1);
        grid.update_history(self.scrollback);
        self.above = offset - grid.display_offset();
        self.mark_top();
    }

    /// Puts the marker into the line after the packed ones.
    fn mark_top(&mut self) {
        let grid = self.term.grid_mut();
        let top = Line(-(grid.history_size() as i32));
        let first = &mut grid[top][Column(0)];
        // Equal content in a new allocation, which tells it apart from every other cell.
        self.marker = Arc::new(first.extra.as_deref().cloned().unwrap_or_default());
        first.extra = Some(self.marker.clone());
    }

    /// Only the grid in front can be changed, and the scrollback belongs to the primary one.
    fn on_primary(&mut self, change: impl FnOnce(&mut Self)) {
        // Returning to the alternate screen clears it.
        let alt = self.is_alt_screen().then(|| self.term.grid().clone());
        if alt.is_some() {
            self.term.swap_alt();
        }
        change(self);
        if let Some(alt) = alt {
            self.term.swap_alt();
            *self.term.grid_mut() = alt;
        }
    }

    /// Gives the packed lines after the first `keep` back to the primary grid, which must be in
    /// front.
    fn unpack(&mut self, keep: usize) {
        let packed = self.packed.split_off(keep);
        let scrolled = self.above.min(packed.len());
        self.above -= scrolled;
        let grid = self.term.grid_mut();
        let history = grid.history_size() + packed.len();
        // Fills up to the limit with blank lines, above the ones already there.
        grid.update_history(history);
        grid.initialize_all();
        for (line, row) in (-(history as i32)..).zip(&packed) {
            row.unpack(&mut grid[Line(line)]);
        }
        grid.update_history(self.scrollback);
        grid.scroll_display(Scroll::Delta(scrolled as i32));
        self.mark_top();
    }

    /// Prepares the packed lines for another size of the grid.
    fn resize_packed(&mut self, size: GridSize) {
        let [from, to] = [self.size.cols, size.cols].map(usize::from);
        // The grid takes lines from its scrollback to fill the screen, and must keep one for the
        // marker. Wider lines are fewer, and a double-width character can leave a column empty.
        let rows = usize::from(self.size.rows) + usize::from(size.rows) + 2;
        let taken = rows * to.div_ceil((from - 1).max(1));
        let mut keep = self.packed.len().saturating_sub(taken);
        while keep > 0 && self.packed[keep - 1].wraps() {
            keep -= 1;
        }
        self.on_primary(|term| term.unpack(keep));
        if from != to {
            let top = packed::rewrap(&mut self.packed, from, to, keep - self.above);
            if self.above > 0 {
                self.above = self.packed.len().saturating_sub(top).max(1);
            }
        }
    }

    /// Drops the packed lines that new output pushed out or the program cleared.
    fn trim_packed(&mut self) {
        if self.packed.is_empty() || self.is_alt_screen() {
            return;
        }
        let grid = self.term.grid();
        let history = grid.history_size();
        let first = &grid[Line(-(history as i32))][Column(0)];
        let has_marker = first.extra.as_ref();
        if has_marker.is_some_and(|extra| Arc::ptr_eq(extra, &self.marker)) {
            let excess = (self.packed.len() + history).saturating_sub(self.scrollback);
            self.packed.drain(..excess);
        } else {
            self.packed = VecDeque::new();
        }
        if self.above > self.packed.len() {
            self.above = self.packed.len();
            // Callers stamp the damage next, which raises the version to this one.
            self.row_versions.fill(self.version + 1);
        }
    }

    fn is_alt_screen(&self) -> bool {
        self.term.mode().contains(TermMode::ALT_SCREEN)
    }

    /// Lines above the screen. The alternate screen has none.
    fn history(&self) -> usize {
        let packed = if self.is_alt_screen() {
            0
        } else {
            self.packed.len()
        };
        self.term.grid().history_size() + packed
    }

    /// How many lines the user has scrolled up.
    fn offset(&self) -> usize {
        let above = if self.is_alt_screen() { 0 } else { self.above };
        self.term.grid().display_offset() + above
    }

    pub fn size(&self) -> GridSize {
        self.size
    }

    pub fn modes(&self) -> Modes {
        Modes {
            free_prompt: self.free_prompt().is_some(),
            ..modes(*self.term.mode())
        }
    }

    /// Goes up with every change.
    pub fn version(&self) -> FrameVersion {
        self.version
    }

    /// Those on the screen and above it, counted like those of a `TextPoint`.
    pub fn line_count(&self) -> usize {
        self.history() + self.size.rows as usize
    }

    pub fn advance(&mut self, bytes: &[u8]) -> Vec<TermEvent> {
        self.last_output = Instant::now();
        let (mut cwd, mut marks, mut notifications) = (None, Vec::new(), Vec::new());
        let mut copy = None;
        self.osc.scan(bytes, |osc, end| {
            cwd = osc::cwd(osc).or(cwd.take());
            marks.extend(osc::mark(osc).map(|mark| (mark, end)));
            notifications.extend(osc::notification(osc));
            copy = osc::copy(osc).or(copy.take());
        });
        let (mut start, mut marked) = (0, Vec::new());
        let line_break = self.entered_after.as_ref();
        let mut line_break = line_break.and_then(|_| memchr::memmem::find(bytes, b"\r\n"));
        // At the end of the line, as this is about what the line has before that.
        while let Some(at) = line_break.filter(|at| *at > 0 && bytes[at - 1] == b'\r') {
            line_break = Some(at - 1);
        }
        let mut entered = None;
        for (mark, end) in marks {
            if let Some(at) = line_break.take_if(|at| *at <= end) {
                self.parser.advance(&mut self.term, &bytes[start..at]);
                entered = self.entered();
                start = at;
            }
            self.parser.advance(&mut self.term, &bytes[start..end]);
            marked.extend(self.mark(mark));
            start = end;
        }
        if let Some(at) = line_break {
            self.parser.advance(&mut self.term, &bytes[start..at]);
            entered = self.entered();
            start = at;
        }
        self.parser.advance(&mut self.term, &bytes[start..]);
        self.keep_tail(bytes);
        self.trim_packed();
        self.stamp_damage();
        let is_end = |event: &TermEvent| matches!(event, TermEvent::CommandFinished { .. });
        if std::mem::take(&mut self.has_new_graphics) || marked.iter().any(is_end) {
            // The prompt may be anywhere on the screen.
            self.row_versions.fill(self.version);
        }
        let mut events = self.drain_events();
        events.extend(cwd.map(TermEvent::Cwd));
        let notify = |(title, body)| TermEvent::Notify { title, body };
        events.extend(notifications.into_iter().map(notify));
        events.extend(copy.map(|(direction, path)| TermEvent::CopyAsked(direction, path)));
        events.extend(marked);
        events.extend(entered);
        events
    }

    fn entered(&mut self) -> Option<TermEvent> {
        let prompt = self.entered_after.take()?;
        let unmarked = &self.unmarked;
        if unmarked.is_active && unmarked.pending.is_none() {
            // The user's own command, whose output does not belong to the prompt.
            self.set_link(None);
            self.prompt += 1;
        }
        let text = self.line_to_cursor().strip_prefix(&prompt)?.to_owned();
        Some(TermEvent::Entered { prompt, text })
    }

    /// What the line has before the cursor. Empty while a full-screen program runs.
    pub fn line_to_cursor(&self) -> String {
        let mut text = String::new();
        if self.is_alt_screen() {
            return text;
        }
        let grid = self.term.grid();
        let end = grid.cursor.point;
        let wraps = |line: Line| {
            grid[line][grid.last_column()]
                .flags
                .contains(Flags::WRAPLINE)
        };
        let mut line = end.line;
        while line > grid.topmost_line() && wraps(line - 1) {
            line -= 1;
        }
        while line <= end.line {
            let is_last = line == end.line;
            let len = if is_last {
                end.column.0
            } else {
                grid.columns()
            };
            for cell in &grid[line][..Column(len)] {
                let spacers = Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER;
                if !cell.flags.intersects(spacers) {
                    text.push(cell.c);
                    text.extend(cell.zerowidth().into_iter().flatten());
                }
            }
            line += 1;
        }
        text
    }

    /// Applies to what the program writes from here on.
    fn mark(&mut self, mark: osc::Mark) -> Option<TermEvent> {
        let mut link = None;
        let mut event = None;
        let ends_line = matches!(mark, osc::Mark::Output(_) | osc::Mark::End(_));
        if ends_line && self.is_at_prompt() {
            self.is_typed_into = false;
        }
        match mark {
            // Shells repeat this when they draw the same prompt again.
            osc::Mark::Prompt => {
                self.running = None;
                self.unmarked = Unmarked::default();
                link = Some(osc::prompt(self.prompt));
                event = Some(TermEvent::Prompt);
            }
            // Shells may repeat this to add the command.
            osc::Mark::Output(text) => {
                let prompt = *self.running.get_or_insert(self.prompt);
                let command = self.command_mut(prompt);
                command.started.get_or_insert_with(Instant::now);
                if let Some(text) = text {
                    command.text = text;
                }
                self.prompt += 1;
            }
            osc::Mark::End(code) => {
                // Without a command, shells repeat the exit code of the last one.
                if let Some(prompt) = self.running.take() {
                    let command = self.command_mut(prompt);
                    let duration = command.started.map(|started| started.elapsed());
                    let duration = duration.unwrap_or_default();
                    command.end = Some((code, duration));
                    event = Some(TermEvent::CommandFinished {
                        command: command.text.clone(),
                        exit_code: code,
                        duration,
                    });
                }
                self.prompt += 1;
            }
            osc::Mark::UnmarkedOutput(nonce) => {
                let pending = self.unmarked.pending.as_ref();
                let pending = pending.filter(|pending| pending.nonce == nonce)?;
                return self.mark(osc::Mark::Output(Some(pending.text.clone())));
            }
            osc::Mark::UnmarkedEnd(nonce, code) => {
                let pending = &mut self.unmarked.pending;
                pending.take_if(|pending| pending.nonce == nonce)?;
                return self.end_unmarked(code);
            }
            osc::Mark::Status(report) => return Some(TermEvent::Status(report)),
            osc::Mark::StatusQuery => {
                // Programs also ask something every terminal answers, and see which comes first.
                let reply = agent::QUERY_REPLY.to_owned();
                self.listener.send_event(VtEvent::PtyWrite(reply));
                return None;
            }
            osc::Mark::Graphics(sequence) => {
                self.draw(&sequence);
                return None;
            }
            osc::Mark::Sixel(sequence) => {
                self.draw_sixel(&sequence);
                return None;
            }
            osc::Mark::SixelAtTop(at_top) => {
                self.graphics.sixel_at_top = at_top;
                return None;
            }
            osc::Mark::Reset => {
                self.graphics.sixel_at_top = false;
                return Some(TermEvent::Status(agent::Report {
                    id: String::new(),
                    status: None,
                }));
            }
        }
        self.set_link(link);
        event
    }

    fn draw(&mut self, sequence: &[u8]) {
        if self.sync_deadline().is_some() {
            // The cursor is only in place once everything before is drawn.
            self.parser.stop_sync(&mut self.term);
        }
        let outcome = self.graphics.run(sequence, self.size.cell_px);
        if let Some(reply) = outcome.reply {
            self.listener.send_event(VtEvent::PtyWrite(reply));
        }
        if outcome.clears_screen {
            for line in 0..self.size.rows as i32 {
                for cell in &mut self.term.grid_mut()[Line(line)][..] {
                    if cell.hyperlink().as_ref().is_some_and(graphics::is_mark) {
                        cell.set_hyperlink(None);
                    }
                }
            }
        }
        if let Some(place) = &outcome.place {
            self.place(place);
        }
        self.has_new_graphics |=
            outcome.clears_screen || outcome.is_changed || outcome.place.is_some();
    }

    fn draw_sixel(&mut self, sequence: &[u8]) {
        if self.sync_deadline().is_some() {
            self.parser.stop_sync(&mut self.term);
        }
        let Some(place) = self.graphics.sixel(sequence, self.size.cell_px) else {
            return;
        };
        let before = self.term.grid().cursor.point;
        if place.keeps_cursor {
            self.term.grid_mut().cursor.point = Point::new(Line(0), Column(0));
        }
        self.place(&place);
        let cursor = &mut self.term.grid_mut().cursor.point;
        if place.keeps_cursor {
            *cursor = before;
        } else {
            // Below where it was, unlike with the kitty protocol.
            cursor.column = before.column;
        }
        self.has_new_graphics = true;
    }

    /// Puts a picture where the cursor is, and the cursor behind its last line.
    /// shortcut: text written over the first cell of a line takes that line of the picture away.
    fn place(&mut self, place: &graphics::Place) {
        let start = self.term.grid().cursor.point;
        for row in 0..place.rows {
            let line = if place.keeps_cursor {
                start.line + i32::from(row)
            } else {
                self.term.grid().cursor.point.line
            };
            if line.0 >= self.size.rows as i32 {
                break;
            }
            let cells = &mut self.term.grid_mut()[line];
            if place.clears {
                let first = start.column.0;
                let end = (first + usize::from(place.cols)).min(cells.len());
                let is_half = |cell: &Cell| cell.flags.contains(Flags::WIDE_CHAR_SPACER);
                // Characters that are half covered go as well.
                let from = first - usize::from(first > 0 && is_half(&cells[Column(first)]));
                let past = end < cells.len() && is_half(&cells[Column(end)]);
                for cell in &mut cells[Column(from)..Column(end + usize::from(past))] {
                    *cell = Cell::default();
                }
            }
            let cell = &mut cells[start.column];
            let mark = graphics::mark(place, row, cell.hyperlink().as_ref());
            cell.set_hyperlink(Some(mark));
            if !place.keeps_cursor && row + 1 < place.rows {
                self.term.linefeed();
            }
        }
        if !place.keeps_cursor {
            self.term.move_forward(place.cols.into());
        }
    }

    /// By the key in an `ImageSlice`, without the first `since` steps.
    pub fn picture(&self, key: u32, since: u32) -> Option<Picture> {
        self.graphics.picture(key, since)
    }

    fn set_link(&mut self, link: Option<Hyperlink>) {
        self.term.grid_mut().cursor.template.set_hyperlink(link);
    }

    fn end_unmarked(&mut self, code: Option<i64>) -> Option<TermEvent> {
        let event = self.mark(osc::Mark::End(code));
        // What follows is the next prompt, and not output.
        self.set_link(Some(osc::prompt(self.prompt)));
        event
    }

    /// Like `free_prompt` for a shell that does not mark its prompts, as far as the screen tells.
    /// The caller has to know that a shell has the terminal.
    pub fn free_unmarked_prompt(&self) -> Option<u64> {
        let is_free = (self.prompt == 0 || self.unmarked.is_active)
            && self.running.is_none()
            && self.unmarked.pending.is_none()
            && !self.is_typed_into
            && !self.line_to_cursor().trim().is_empty();
        is_free.then_some(self.prompt + 1)
    }

    /// Has to be called right before the command is typed at a `free_unmarked_prompt`. The shell
    /// has to print the OSC 1337 sequences `NullTermRun=<nonce>` before it runs the command and
    /// `NullTermDone=<nonce>;<exit code>` after that.
    pub fn begin_unmarked(&mut self, nonce: String, text: String) {
        self.unmarked = Unmarked {
            is_active: true,
            pending: Some(Pending {
                number: self.prompt + 1,
                nonce,
                text,
                is_interrupted: false,
            }),
        };
        self.set_link(Some(osc::prompt(self.prompt)));
    }

    /// Whether the end of the command from `begin_unmarked` is still to come.
    pub fn is_pending(&self, number: u64) -> bool {
        let pending = self.unmarked.pending.as_ref();
        pending.is_some_and(|pending| pending.number == number)
    }

    /// Has to be called when the shell has the terminal, to end a command that Ctrl+C stopped.
    pub fn end_interrupted(&mut self) {
        let pending = &mut self.unmarked.pending;
        if pending.take_if(|pending| pending.is_interrupted).is_some() {
            self.end_unmarked(None);
        }
    }

    pub fn last_output(&self) -> Instant {
        self.last_output
    }

    /// Whether the program seems to wait for a line: it has been quiet for that long, with the
    /// cursor behind some text at the end of the screen. Only a guess.
    pub fn seems_to_wait(&self, quiet: Duration) -> bool {
        let grid = self.term.grid();
        let below = grid.cursor.point.line.0 + 1..self.size.rows as i32;
        let is_blank = |line| grid[Line(line)][..].iter().all(|cell| cell.c == ' ');
        !self.is_alt_screen()
            && !self.is_typed_into
            && self.last_output.elapsed() >= quiet
            && !self.line_to_cursor().trim().is_empty()
            && below.into_iter().all(is_blank)
    }

    /// The line with the cursor, counted like those of a `TextPoint`.
    pub fn cursor_line(&self) -> usize {
        self.history() + self.term.grid().cursor.point.line.0 as usize
    }

    /// What is between a line with a command and the one with the cursor. `None` once lines may
    /// have moved, as the scrollback is full.
    /// shortcut: a new width moves lines too, and then some are missing or too many.
    pub fn output_after(&mut self, line: usize) -> Option<String> {
        if self.is_alt_screen() || self.history() >= self.scrollback {
            return None;
        }
        let end = self.cursor_line();
        if line >= end {
            return Some(String::new());
        }
        let text = self.text(TextRange {
            start: TextPoint {
                line: line as u32,
                col: 0,
            },
            end: TextPoint {
                line: end as u32,
                col: u16::MAX,
            },
            block: false,
        });
        // Wrapped lines are joined, so the command and the prompt are one line each.
        let mut lines: Vec<_> = text.split('\n').skip(1).collect();
        lines.pop();
        Some(lines.join("\n").trim_end().into())
    }

    fn is_at_prompt(&self) -> bool {
        let link = self.term.grid().cursor.template.hyperlink();
        !self.is_alt_screen()
            && self.running.is_none()
            && !self.unmarked.is_active
            && link.as_ref().is_some_and(osc::is_prompt)
    }

    /// Has to be called with all input for the program.
    pub fn note_input(&mut self, data: &[u8]) {
        // What a program does not read ends up at the next prompt, but not after these keys.
        let is_done = matches!(data.last(), Some(b'\r' | 0x03 | 0x04));
        self.is_typed_into = self.is_at_prompt() || !is_done;
        if let Some(pending) = &mut self.unmarked.pending {
            pending.is_interrupted |= data.ends_with(b"\x03");
        }
        if self.typed_after.is_none() {
            self.typed_after = Some(self.line_to_cursor());
        }
        if is_done {
            let before = self.typed_after.take();
            self.entered_after = before.filter(|_| data.ends_with(b"\r"));
        }
    }

    /// The number that the next command gets, if the shell waits for one at an empty line.
    pub fn free_prompt(&self) -> Option<u64> {
        (self.is_at_prompt() && !self.is_typed_into).then_some(self.prompt + 1)
    }

    /// Whether the shell shows a later prompt than the one with this number.
    pub fn is_past(&self, number: u64) -> bool {
        self.is_at_prompt() && self.prompt + 1 > number
    }

    fn command_mut(&mut self, prompt: u64) -> &mut Command {
        // Every prompt takes a line, so older ones are gone.
        if self.commands.len() > self.scrollback + self.size.rows as usize {
            self.commands.pop_first();
        }
        self.commands.entry(prompt).or_default()
    }

    /// The command at the top of the screen or, when not scrolled up, the last one. Empty while a
    /// command runs, or if the shell does not tell. Programs can fake it, so never run it unseen.
    pub fn command(&self) -> String {
        if self.is_alt_screen() || self.running.is_some() {
            return String::new();
        }
        let offset = self.offset();
        let command = if offset == 0 {
            let mut commands = self.commands.values().rev();
            commands.find(|command| !command.text.is_empty())
        } else {
            let top = self.history() - offset;
            let line = self.prompts().into_iter().map(|(first, _)| first);
            let line = line.take_while(|line| *line <= top).last();
            line.and_then(|line| osc::find_prompt(self.cells(line).iter()))
                .and_then(|prompt| self.commands.get(&prompt.id().parse().ok()?))
        };
        command.map_or_else(String::new, |command| command.text.clone())
    }

    /// The commands that are still known, from old to new.
    pub fn commands(&self) -> impl Iterator<Item = ShellCommand> {
        self.commands.iter().map(|(prompt, command)| ShellCommand {
            number: prompt + 1,
            text: command.text.clone(),
            is_running: self.running == Some(*prompt),
            exit_code: command.end.and_then(|(code, _)| code),
            duration: command.end.map(|(_, duration)| duration),
        })
    }

    /// What a command printed, unless its prompt is gone or a full-screen program hides it.
    pub fn output_of(&mut self, number: u64) -> Option<String> {
        if self.is_alt_screen() {
            return None;
        }
        let prompt = osc::prompt(number.checked_sub(1)?);
        let prompts = self.prompts();
        let is_wanted = |(first, _): &(usize, usize)| {
            osc::find_prompt(self.cells(*first).iter()).as_ref() == Some(&prompt)
        };
        let index = prompts.iter().position(is_wanted)?;
        Some(self.output_below(&prompts, index))
    }

    /// The first and last line of each prompt, from old to new.
    fn prompts(&self) -> Vec<(usize, usize)> {
        let grid = self.term.grid();
        let packed = self.packed.iter().filter(|_| !self.is_alt_screen());
        let rows = -(grid.history_size() as i32)..self.size.rows as i32;
        let rows = rows.map(|row| osc::find_prompt(&grid[Line(row)][..]));
        let mut last = None;
        let mut lines: Vec<(usize, usize)> = Vec::new();
        for (line, prompt) in packed.map(PackedRow::prompt).chain(rows).enumerate() {
            if prompt.is_none() {
                continue;
            }
            match lines.last_mut() {
                Some((_, end)) if prompt == last => *end = line,
                _ => lines.push((line, line)),
            }
            last = prompt;
        }
        lines
    }

    /// What the command at the top of the screen printed or, when not scrolled up, the last one
    /// that printed anything. Empty if the shell does not mark its prompts.
    pub fn command_output(&mut self) -> String {
        if self.is_alt_screen() {
            return String::new();
        }
        let offset = self.offset();
        let top = self.history() - offset;
        let prompts = self.prompts();
        for (index, (first, _)) in prompts.iter().enumerate().rev() {
            if offset > 0 && *first > top {
                continue;
            }
            let text = self.output_below(&prompts, index);
            if offset > 0 || !text.is_empty() {
                return text;
            }
        }
        String::new()
    }

    /// The text between one of the `prompts` and the next.
    fn output_below(&mut self, prompts: &[(usize, usize)], index: usize) -> String {
        let end = prompts.get(index + 1).map(|(next, _)| {
            // Output that does not end its line has the next prompt behind it.
            let cells = self.cells(*next);
            let is_prompt = |cell: &Cell| cell.hyperlink().as_ref().is_some_and(osc::is_prompt);
            match cells.iter().position(is_prompt) {
                Some(col @ 1..) => (*next, col as u16 - 1),
                _ => (next - 1, u16::MAX),
            }
        });
        let (line, col) = end.unwrap_or((u32::MAX as usize, u16::MAX));
        let range = TextRange {
            start: TextPoint {
                line: prompts[index].1 as u32 + 1,
                col: 0,
            },
            end: TextPoint {
                line: line as u32,
                col,
            },
            block: false,
        };
        let mut text = String::new();
        if range.start <= range.end {
            text = self.text(range);
            text.truncate(text.trim_end().len());
        }
        text
    }

    /// The cells of a line, counted like those of a `TextPoint`.
    fn cells(&self, line: usize) -> Cow<'_, [Cell]> {
        let grid = self.term.grid();
        let packed = self.history() - grid.history_size();
        match line.checked_sub(packed) {
            Some(line) => grid[Line(line as i32 - grid.history_size() as i32)][..].into(),
            None => {
                let mut cells: Vec<_> = self.packed[line].cells().collect();
                cells.resize(self.size.cols as usize, Cell::default());
                cells.into()
            }
        }
    }

    /// A terminal with nothing but these lines on its screen.
    fn copy_lines(&self, lines: RangeInclusive<usize>) -> Term<Listener> {
        let size = TermSize::new(self.size.cols as usize, lines.clone().count());
        let mut term = Term::new(options(0), &size, Listener::default());
        for (row, line) in (0..).zip(lines) {
            term.grid_mut()[Line(row)][..].clone_from_slice(&self.cells(line));
        }
        term
    }

    /// When a synchronized update (mode 2026) must be shown even if the program never ends it.
    pub fn sync_deadline(&self) -> Option<Instant> {
        self.parser.sync_timeout().sync_timeout()
    }

    pub fn end_sync(&mut self) -> Vec<TermEvent> {
        self.parser.stop_sync(&mut self.term);
        self.trim_packed();
        self.stamp_damage();
        self.drain_events()
    }

    pub fn resize(&mut self, size: GridSize) {
        let size = clamp(size);
        let is_new = (size.cols, size.rows) != (self.size.cols, self.size.rows);
        if is_new && !self.packed.is_empty() {
            self.resize_packed(size);
        }
        self.size = size;
        self.term.resize(Size(self.size));
        if self.above > 0 {
            // The first line on screen is a packed one and stays there.
            self.on_primary(|term| term.term.grid_mut().scroll_display(Scroll::Top));
        }
        self.trim_packed();
        self.row_versions = vec![self.version; self.size.rows as usize];
        self.stamp_all();
    }

    pub fn scroll(&mut self, to: ScrollTo) {
        let delta = match to {
            ScrollTo::Bottom => None,
            ScrollTo::Delta(lines) => Some(lines),
            ScrollTo::Line(line) => {
                let rows = i64::from(self.size.rows);
                let offset = self.offset() as i64;
                let row = i64::from(line) - self.history() as i64 + offset;
                if (0..rows).contains(&row) {
                    return;
                }
                Some((rows / 2 - row).clamp(i32::MIN.into(), i32::MAX.into()) as i32)
            }
            ScrollTo::Prompt(dir) => {
                let top = self.history() - self.offset();
                let mut prompts = self.prompts().into_iter().map(|(first, _)| first);
                let line = match dir {
                    SearchDir::Backward => prompts.rfind(|line| *line < top),
                    SearchDir::Forward => prompts.find(|line| *line > top),
                };
                if line.is_none() && dir == SearchDir::Backward {
                    return;
                }
                line.map(|line| top as i32 - line as i32)
            }
        };
        let offset = delta.map_or(0, |delta| {
            let offset = self.offset() as i64 + i64::from(delta);
            offset.clamp(0, self.history() as i64) as usize
        });
        let grid = self.term.grid();
        let in_grid = offset.min(grid.history_size());
        let delta = in_grid as i32 - grid.display_offset() as i32;
        self.term.scroll_display(Scroll::Delta(delta));
        if !self.is_alt_screen() && self.above != offset - in_grid {
            self.above = offset - in_grid;
            self.stamp_all();
        } else {
            self.stamp_damage();
        }
    }

    /// Copies the text to search, scrollback included.
    pub fn search_text(&self) -> SearchText {
        let grid = self.term.grid();
        let mut text = SearchText::default();
        let mut lines = 0..;
        if !self.is_alt_screen() {
            for (row, line) in self.packed.iter().zip(&mut lines) {
                text.push_row(line, row.cells());
            }
        }
        let rows = -(grid.history_size() as i32)..self.size.rows as i32;
        for (row, line) in rows.zip(lines) {
            text.push_row(line, grid[Line(row)][..].iter().cloned());
        }
        text
    }

    /// The web or mail link at a cell.
    pub fn link(&self, at: TextPoint) -> Option<mux_protocol::Link> {
        let row = |line| self.cells(line).into_owned();
        let end = self.history() + self.size.rows as usize;
        let line = at.line as usize;
        if line >= end {
            return None;
        }
        // Far enough for the longest link.
        let reach = link::MAX_LEN / self.size.cols as usize + 2;
        let mut rows = VecDeque::from([(at.line, row(line))]);
        for line in (line.saturating_sub(reach)..line).rev() {
            let row = row(line);
            if !link::wraps(&row) {
                break;
            }
            rows.push_front((line as u32, row));
        }
        for line in line + 1..end.min(line + reach) {
            if !rows.back().is_some_and(|(_, row)| link::wraps(row)) {
                break;
            }
            rows.push_back((line as u32, row(line)));
        }
        link::find(rows.into(), at)
    }

    /// Lines the terminal wrapped itself are joined again.
    pub fn text(&mut self, range: TextRange) -> String {
        let history = self.history();
        let last_line = history + self.size.rows as usize - 1;
        let first = range.start.line as usize;
        let last = last_line.min(range.end.line as usize);
        if first > last {
            return String::new();
        }
        let copy;
        let (term, top) = if first < history - self.term.grid().history_size() {
            copy = self.copy_lines(first..=last);
            (&copy, first)
        } else {
            (&self.term, history)
        };
        let point = |at: TextPoint| {
            let line = (at.line as usize).min(last_line) as i32 - top as i32;
            Point::new(Line(line), Column(at.col.min(self.size.cols - 1) as usize))
        };
        let (start, end) = (point(range.start), point(range.end));
        let text = |start: Point, mut end: Point| {
            // For the blank left when a double-width character wraps, `bounds_to_string` would add
            // a character from the line above.
            let last = &term.grid()[end];
            if last.flags.contains(Flags::LEADING_WIDE_CHAR_SPACER) {
                end.column -= 1;
            }
            term.bounds_to_string(start, end)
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

    /// Output that draws the screen on an empty terminal of the same size.
    /// shortcut: without colors and modes, which come back with what the program draws next.
    pub fn redraw(&mut self) -> String {
        let cursor = self.term.grid().cursor.point;
        let (line, column) = (cursor.line.0 + 1, cursor.column.0 + 1);
        let enter = if self.is_alt_screen() {
            "\x1b[?1049h"
        } else {
            ""
        };
        let screen = self.screen().replace('\n', "\r\n");
        format!("{enter}\x1b[H{screen}\x1b[{line};{column}H")
    }

    /// The text on the screen, wherever the user has scrolled to.
    pub fn screen(&mut self) -> String {
        let start = self.history() as u32;
        self.text(TextRange {
            start: TextPoint {
                line: start,
                col: 0,
            },
            end: TextPoint {
                line: start + u32::from(self.size.rows) - 1,
                col: u16::MAX,
            },
            block: false,
        })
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
        Frame {
            version: self.version,
            cols: self.size.cols,
            rows: self.size.rows,
            changed,
            cursor: self.cursor(),
            modes: self.modes(),
            scroll: ScrollInfo {
                offset: self.offset() as u32,
                history: self.history() as u32,
            },
        }
    }

    fn cursor(&self) -> Option<Cursor> {
        let style = self.term.cursor_style();
        // Programs restore the cursor with a sequence that also turns blinking off, so that alone
        // is no choice.
        let chosen = style.blinking || style.shape != VtCursorShape::HollowBlock;
        let shape = match style.shape {
            _ if !self.term.mode().contains(TermMode::SHOW_CURSOR) => CursorShape::Hidden,
            VtCursorShape::Block => CursorShape::Block,
            VtCursorShape::Underline => CursorShape::Underline,
            VtCursorShape::Beam => CursorShape::Beam,
            VtCursorShape::HollowBlock => CursorShape::Default,
            VtCursorShape::Hidden => CursorShape::Hidden,
        };
        let grid = self.term.grid();
        let point = grid.cursor.point;
        let row = point.line.0 + self.offset() as i32;
        (row < self.size.rows as i32).then_some(Cursor {
            row: row as u16,
            col: point.column.0 as u16,
            shape,
            blink: chosen.then_some(style.blinking),
        })
    }

    fn row(&self, row: usize) -> Row {
        let number = self.history() - self.offset() + row;
        let line = self.cells(number);
        let colors = self.term.colors();
        let mut runs: Vec<Run> = Vec::new();
        let mut images = Vec::new();
        for col in 0..self.size.cols as usize {
            let cell = &line[col];
            if let Some(link) = cell.hyperlink() {
                let slices = graphics::slices(&link, col as u16).into_iter();
                images.extend(slices.filter_map(|slice| {
                    let version = self.graphics.version(slice.key)?;
                    Some(ImageSlice { version, ..slice })
                }));
            }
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
        let command = self.command_end(number);
        let last = line.last().map_or(Flags::empty(), |cell| cell.flags);
        let blank = u16::from(last.contains(Flags::LEADING_WIDE_CHAR_SPACER));
        let wraps = last.contains(Flags::WRAPLINE);
        Row {
            runs,
            command,
            images,
            wraps_at: wraps.then(|| self.size.cols.saturating_sub(blank)),
        }
    }

    /// How the command typed on a line ended.
    fn command_end(&self, line: usize) -> Option<CommandEnd> {
        if self.commands.is_empty() {
            return None;
        }
        let prompt = |line| osc::find_prompt(self.cells(line).iter());
        let here = prompt(line)?;
        let id = here.id().parse().ok()?;
        let (exit_code, duration) = self.commands.get(&id)?.end?;
        let has_above = line > 0;
        Some(CommandEnd {
            exit_code,
            duration_ms: duration.as_millis() as u64,
            first_row: !has_above || prompt(line - 1).as_ref() != Some(&here),
            number: id + 1,
        })
    }

    fn stamp_damage(&mut self) {
        let version = self.version + 1;
        // The grid does not know about the packed lines on screen.
        let above = self.offset() - self.term.grid().display_offset();
        match self.term.damage() {
            TermDamage::Full => self.row_versions.fill(version),
            TermDamage::Partial(lines) => {
                for line in lines {
                    if let Some(row) = self.row_versions.get_mut(line.line + above) {
                        *row = version;
                    }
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
                // The answer of `alacritty_terminal` to what the terminal can do. 4 is sixel.
                VtEvent::PtyWrite(text) if text == "\x1b[?6c" => {
                    Some(TermEvent::Reply("\x1b[?62;4c".into()))
                }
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
                // shortcut: no answer before a GUI has told its theme.
                VtEvent::ColorRequest(index, format) => self.term.colors()[index]
                    .or_else(|| theme_color(self.theme.as_ref()?, index))
                    .map(|rgb| TermEvent::Reply(format(rgb))),
                _ => None,
            })
            .collect()
    }
}

fn theme_color(theme: &ThemeColors, index: usize) -> Option<Rgb> {
    const FOREGROUND: usize = NamedColor::Foreground as usize;
    const BACKGROUND: usize = NamedColor::Background as usize;
    const CURSOR: usize = NamedColor::Cursor as usize;
    let [r, g, b] = match index {
        FOREGROUND => theme.foreground,
        BACKGROUND => theme.background,
        CURSOR => theme.cursor,
        index => *theme.indexed.get(index)?,
    };
    Some(Rgb { r, g, b })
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
        free_prompt: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mux_protocol::SearchDir;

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
    fn sixel_pictures_replace_text_and_can_go_to_the_top() {
        let shown = |term: &Terminal| {
            let rows = term.frame(0).changed.into_iter();
            rows.map(|(_, row)| {
                let text: String = row.runs.iter().map(|run| run.text.as_str()).collect();
                let images = row.images.iter().map(|slice| (slice.col, slice.row));
                (text, images.collect::<Vec<_>>())
            })
            .collect::<Vec<_>>()
        };
        let draw = |term: &mut Terminal, start: &str| {
            term.advance("abcdefghij\r\n한글한글\x1b[1;2H".as_bytes());
            // As large as two cells.
            let (width, bands) = (16, "~-".repeat(5));
            let data = bands.replace('~', &format!("!{width}~"));
            term.advance(format!("{start}{data}\x1b\\").as_bytes());
        };
        let mut term = terminal(12, 4);
        draw(&mut term, "\x1bPq");
        let cols = usize::from(term.frame(0).changed[0].1.images[0].cols);
        let rows = shown(&term);
        assert!(
            !rows[0].0.contains('b') && rows[0].0.starts_with('a'),
            "{rows:?}"
        );
        assert_eq!(rows[0].0.trim_end().len(), 10, "{cols}: {rows:?}");
        assert_eq!(rows[0].1, [(1, 0)]);
        // Both halves of a character go.
        assert!(!rows[1].0.starts_with('한'), "{rows:?}");

        let mut term = terminal(12, 4);
        draw(&mut term, "\x1bP0;1q");
        assert_eq!(shown(&term)[0].0, "abcdefghij");

        let mut term = terminal(12, 4);
        term.advance(b"\x1b[?25;80h\r\n");
        draw(&mut term, "\x1b[3;5H\x1bP0;1q");
        assert_eq!(shown(&term)[0].1, [(0, 0)]);
        let cursor = term.frame(0).cursor.unwrap();
        assert_eq!((cursor.row, cursor.col), (2, 4));
        let mut term = Terminal::restore(&term.save()).unwrap();
        for back in ["\x1b[?80l", "\x1b[?80h\x1bc"] {
            term.advance(format!("\x1b[2J{back}").as_bytes());
            draw(&mut term, "\x1bP0;1q");
            assert_eq!(shown(&term)[0].1, [(1, 0)], "{back:?}");
        }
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
    fn entered_lines_are_told_apart_from_the_prompt() {
        let entered = |term: &mut Terminal, output: &str| {
            let events = term.advance(output.as_bytes());
            events.into_iter().find_map(|event| match event {
                TermEvent::Entered { prompt, text } => Some((prompt, text)),
                _ => None,
            })
        };
        let line = |text: &str| Some(("me@한 $ ".to_owned(), text.to_owned()));
        let mut term = terminal(12, 4);
        term.advance("me@한 $ ".as_bytes());
        assert_eq!(term.line_to_cursor(), "me@한 $ ");
        term.note_input(b"s");
        assert_eq!(entered(&mut term, "s"), None);
        term.note_input(b"sh web\r");
        // The echo may come late, and the line wraps.
        assert_eq!(entered(&mut term, "sh w"), None);
        let output = "eb\x1b[?2004l\r\r\nout\r\nme@한 $ ";
        assert_eq!(entered(&mut term, output), line("ssh web"));
        assert_eq!(entered(&mut term, "x\r\n"), None);

        term.advance("me@한 $ ".as_bytes());
        term.note_input(b"no\x03");
        assert_eq!(entered(&mut term, "no^C\r\nme@한 $ "), None);
        term.note_input(b"ls\r");
        assert_eq!(entered(&mut term, "ls\r\n\x1b]133;C\x07"), line("ls"));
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
    fn pictures_move_with_the_text() {
        let picture = |control: &str| {
            let data = "AAAA".repeat(16 * 32);
            format!("\x1b_Ga=T,f=24,s=16,v=32,{control};{data}\x1b\\")
        };
        let slices = |term: &Terminal| {
            let rows = term.frame(0).changed.into_iter();
            rows.flat_map(|(row, line)| {
                let slices = line.images.into_iter();
                slices.map(move |slice| (row, slice.col, slice.row))
            })
            .collect::<Vec<_>>()
        };
        let mut term = terminal(20, 4);
        let events = term.advance(format!("one\r\n  {}x", picture("i=1")).as_bytes());
        assert_eq!(events, [TermEvent::Reply("\x1b_Gi=1;OK\x1b\\".into())]);
        assert_eq!(slices(&term), [(1, 2, 0), (2, 2, 1)]);
        let cursor = term.frame(0).cursor.unwrap();
        assert_eq!((cursor.row, cursor.col), (2, 5));

        term.advance(b"\r\n2\r\n3\r\n4\r\n5\r\n6");
        assert_eq!(slices(&term), []);
        term.pack();
        term.scroll(ScrollTo::Line(1));
        assert_eq!(slices(&term).len(), 2);
        term.resize(GridSize {
            cols: 12,
            rows: 4,
            cell_px: (8, 16),
        });
        term.scroll(ScrollTo::Line(1));
        assert_eq!(slices(&term).len(), 2);

        let before = term.version();
        term.advance(b"\x1b_Ga=d,d=I,i=1\x1b\\");
        assert_eq!(slices(&term), []);
        assert_eq!(term.frame(before).changed.len(), 4);

        term.scroll(ScrollTo::Bottom);
        term.advance(b"\x1b[2J\x1b[H");
        term.advance(picture("C=1").as_bytes());
        let cursor = term.frame(0).cursor.unwrap();
        assert_eq!((cursor.row, cursor.col), (0, 0));
        assert_eq!(slices(&term), [(0, 0, 0), (1, 0, 1)]);
        term.advance(b"\x1b_Ga=d\x1b\\");
        assert_eq!(slices(&term), []);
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
    fn output_below_packed_lines_on_screen_changes_its_own_row() {
        let mut term = terminal(10, 6);
        term.advance("line\r\n".repeat(20).as_bytes());
        term.advance(b"\x1b[H");
        term.pack();
        term.scroll(ScrollTo::Delta(3));
        assert_eq!(term.above, 2);
        term.advance(b"a");
        let since = term.version;
        term.advance(b"b");
        let changed = term.frame(since).changed;
        let row = changed.iter().find(|(row, _)| *row == 3);
        assert_eq!(text(&row.expect("the row of the output").1), "abne");
    }

    #[test]
    fn packed_lines_wrap_like_all_others() {
        let output: String = (0..300)
            .map(|i| match i % 5 {
                0 => format!("{i} \x1b[31m{}\x1b[m\r\n", "한글abc ".repeat(i % 11)),
                1 => format!("{i}{}\x1b[44m   \x1b[m\r\n", " ".repeat(i % 40)),
                2 => "\r\n".into(),
                _ => format!("{i}\r\n"),
            })
            .collect();
        let all = TextRange {
            start: TextPoint { line: 0, col: 0 },
            end: TextPoint {
                line: u32::MAX,
                col: u16::MAX,
            },
            block: false,
        };
        for alt in [false, true] {
            let mut plain = terminal(20, 4);
            let mut packed = terminal(20, 4);
            for term in [&mut plain, &mut packed] {
                term.advance(output.as_bytes());
            }
            for (cols, rows) in [
                (13, 4),
                (14, 9),
                (80, 3),
                (7, 5),
                (33, 20),
                (20, 4),
                (200, 2),
            ] {
                packed.pack();
                for term in [&mut plain, &mut packed] {
                    if alt {
                        term.advance(b"\x1b[?1049h\x1b[Heditor");
                    }
                    term.resize(GridSize {
                        cols,
                        rows,
                        ..term.size()
                    });
                    if alt {
                        assert!(term.screen().starts_with("editor"));
                        term.advance(b"\x1b[?1049l");
                    }
                }
                let what = format!("{cols}x{rows} {alt}");
                assert!(cols == 200 || !packed.packed.is_empty(), "{what}");
                assert_eq!(plain.history(), packed.history(), "{what}");
                for line in 0..plain.history() + usize::from(rows) {
                    let [a, b] = [&plain, &packed].map(|term| {
                        let line = term.cells(line);
                        line.iter()
                            .map(|cell| (cell.c, cell.flags, cell.bg))
                            .collect::<Vec<_>>()
                    });
                    assert_eq!(a, b, "{what} line {line}");
                }
                assert_eq!(plain.text(all), packed.text(all), "{what}");
                assert_eq!(plain.frame(0).cursor, packed.frame(0).cursor, "{what}");
            }
        }
    }

    #[test]
    fn packed_lines_on_screen_stay_there_when_the_size_changes() {
        let mut term = terminal(20, 4);
        let long = "x".repeat(50);
        let output: String = (0..500)
            .map(|i| format!("line {i}\r\n{long}\r\n"))
            .collect();
        term.advance(output.as_bytes());
        term.pack();
        // Every other line takes three rows.
        term.scroll(ScrollTo::Delta(-1));
        let delta = term.history() - 4 * 100;
        term.scroll(ScrollTo::Delta(delta as i32));
        for (cols, rows) in [(20, 4), (20, 8), (11, 5), (90, 6), (20, 4)] {
            term.resize(GridSize {
                cols,
                rows,
                ..term.size()
            });
            assert!(term.above > 0, "{cols}x{rows}");
            let frame = term.frame(0);
            assert_eq!(frame.changed.len(), usize::from(rows));
            assert_eq!(text(&frame.changed[0].1), "line 100", "{cols}x{rows}");
        }
    }

    #[test]
    fn packed_lines_look_the_same_when_scrolled_to() {
        let prompt = "\x1b]133;D;1\x07\x1b]133;A\x07$ \x1b]133;C\x07\r\n";
        let output = format!("{prompt}\x1b[31m한글 abcdefghij\x1b[m\r\nmore\r\n").repeat(9);
        let mut plain = terminal(10, 3);
        plain.set_scrollback(30);
        plain.advance(output.as_bytes());
        // A copy, since each terminal would time the commands itself.
        let mut packed = Terminal::restore(&plain.save()).unwrap();
        packed.pack();
        let check = |plain: &mut Terminal, packed: &mut Terminal, what: &str| {
            let look = |term: &Terminal| Frame {
                version: 0,
                ..term.frame(0)
            };
            assert_eq!(look(plain), look(packed), "{what}");
            assert_eq!(plain.command(), packed.command(), "{what}");
            let range = TextRange {
                start: TextPoint { line: 2, col: 1 },
                end: TextPoint { line: 20, col: 5 },
                block: false,
            };
            assert_eq!(plain.text(range), packed.text(range), "{what}");
        };
        for delta in [1, 4, 1000, -3, 2, -1000, 12] {
            let since = packed.version;
            for term in [&mut plain, &mut packed] {
                term.scroll(ScrollTo::Delta(delta));
            }
            assert_eq!(packed.frame(since).changed.len(), 3, "{delta}");
            check(&mut plain, &mut packed, &format!("scrolled by {delta}"));
        }
        assert!(!packed.packed.is_empty());
        // The view stays where it is, until its lines are gone.
        for step in 0..30 {
            for term in [&mut plain, &mut packed] {
                term.advance(b"new\r\n");
            }
            check(&mut plain, &mut packed, &format!("output {step}"));
            if step % 7 == 3 {
                packed.pack();
                check(&mut plain, &mut packed, &format!("packed {step}"));
            }
        }
        packed.pack();
        for term in [&mut plain, &mut packed] {
            term.scroll(ScrollTo::Delta(20));
            term.advance(b"\x1b[?1049h");
        }
        check(&mut plain, &mut packed, "alternate screen");
        for term in [&mut plain, &mut packed] {
            term.advance(b"\x1b[?1049l");
        }
        check(&mut plain, &mut packed, "back");
        let mut restored = Terminal::restore(&packed.save()).unwrap();
        check(&mut plain, &mut restored, "restored");
        for term in [&mut plain, &mut packed] {
            term.resize(GridSize {
                cols: 7,
                ..term.size()
            });
        }
        for term in [&mut plain, &mut packed] {
            term.scroll(ScrollTo::Bottom);
        }
        check(&mut plain, &mut packed, "resized");
        packed.pack();
        for term in [&mut plain, &mut packed] {
            term.advance(b"\x1b[3J");
        }
        check(&mut plain, &mut packed, "cleared");
    }

    #[test]
    fn rows_tell_where_the_terminal_wrapped_them() {
        let mut term = terminal(4, 4);
        term.advance("abc한\r\nabcdef".as_bytes());
        let rows = term.frame(0).changed;
        let wraps: Vec<_> = rows.iter().map(|(_, row)| row.wraps_at).collect();
        assert_eq!(wraps, [Some(3), None, Some(4), None]);
    }

    #[test]
    fn text_spans_scrollback_and_joins_wrapped_lines() {
        let mut term = terminal(4, 2);
        term.advance("abcdef\r\n한글x".as_bytes());
        let mut text = |start: (u32, u16), end: (u32, u16), block| {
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

    fn find(term: &Terminal, pattern: &str, regex: bool, case: bool) -> Vec<[(u32, u16); 2]> {
        let regex = search::pattern(pattern, regex, case).unwrap();
        let found = term.search_text().find(&regex, None, SearchDir::Forward);
        let point = |at: TextPoint| (at.line, at.col);
        found
            .iter()
            .map(|range| [point(range.start), point(range.end)])
            .collect()
    }

    #[test]
    fn search_finds_text_where_it_is_in_the_grid() {
        let mut term = terminal(6, 3);
        term.advance("abcdeFgh\r\nab한글e\u{301}x\r\nzzzzz한a.b\r\nend".as_bytes());
        for packed in [false, true] {
            if packed {
                term.pack();
            }
            // Across the end of a row, and after double-width and combining characters.
            assert_eq!(find(&term, "efg", false, false), [[(0, 4), (1, 0)]]);
            assert!(find(&term, "efg", false, true).is_empty());
            assert_eq!(find(&term, "한글", false, true), [[(2, 2), (2, 5)]]);
            assert_eq!(find(&term, "e\u{301}", false, true), [[(3, 0), (3, 0)]]);
            assert_eq!(find(&term, "x", false, true), [[(3, 1), (3, 1)]]);
            // The blank before a wrapped double-width character is not part of the text.
            assert_eq!(find(&term, "z한", false, true), [[(4, 4), (5, 1)]]);
            assert_eq!(find(&term, "a.b", false, true), [[(5, 2), (5, 4)]]);
            // Matches stay within a line, and empty ones are left out.
            assert!(find(&term, r"h\s*a", true, true).is_empty());
            assert!(find(&term, "q*", true, true).is_empty());
            assert_eq!(find(&term, "^end$", true, true), [[(6, 0), (6, 2)]]);
        }
        assert!(search::pattern("(", true, true).is_err());
        assert!(search::pattern("(", false, true).is_ok());

        term.advance("\x1b[?1049h\x1b[Hend한\u{301}".as_bytes());
        assert_eq!(find(&term, "한\u{301}", false, true), [[(0, 3), (0, 4)]]);
        assert_eq!(find(&term, "end", false, true), [[(0, 0), (0, 2)]]);
    }

    #[test]
    fn search_goes_both_ways_from_a_point() {
        let mut term = terminal(20, 3);
        term.advance("a a\r\n".repeat(search::MAX_MATCHES).as_bytes());
        term.pack();
        let text = term.search_text();
        let regex = search::pattern("a", false, true).unwrap();
        let starts = |from: Option<(u32, u16)>, dir| {
            let from = from.map(|(line, col)| TextPoint { line, col });
            let found = text.find(&regex, from, dir);
            assert!(found.len() <= search::MAX_MATCHES);
            let starts = found.iter().take(2);
            starts
                .map(|range| (range.start.line, range.start.col))
                .collect::<Vec<_>>()
        };
        assert_eq!(starts(None, SearchDir::Forward), [(0, 0), (0, 2)]);
        assert_eq!(starts(Some((5, 1)), SearchDir::Forward), [(5, 2), (6, 0)]);
        assert_eq!(starts(None, SearchDir::Backward), [(999, 2), (999, 0)]);
        assert_eq!(starts(Some((5, 2)), SearchDir::Backward), [(5, 0), (4, 2)]);
    }

    #[test]
    fn links_are_found_where_they_are_in_the_grid() {
        let mut term = terminal(10, 3);
        let marked = "\x1b]8;;https://b.io/x\x1b\\한글 text\x1b]8;;\x1b\\ no\r\n";
        let unsafe_link = "\x1b]8;;file:///bin/sh\x1b\\run\x1b]8;;\x1b\\\r\n";
        let output = format!("(see https://a.io/b_(c)?d=1).\r\n{marked}{unsafe_link}end");
        term.advance(output.as_bytes());
        for packed in [false, true] {
            if packed {
                term.pack();
            }
            let link = |line, col| {
                let link = term.link(TextPoint { line, col })?;
                let point = |at: TextPoint| (at.line, at.col);
                Some((link.uri, point(link.range.start), point(link.range.end)))
            };
            // Wrapped over three rows, without the punctuation around it.
            let plain = Some(("https://a.io/b_(c)?d=1".to_owned(), (0, 5), (2, 6)));
            for at in [(0, 5), (1, 3), (2, 6)] {
                assert_eq!(link(at.0, at.1), plain, "{at:?}");
            }
            assert_eq!(link(0, 4), None);
            assert_eq!(link(2, 7), None);
            let marked = Some(("https://b.io/x".to_owned(), (3, 0), (3, 8)));
            assert_eq!(link(3, 1), marked);
            assert_eq!(link(3, 8), marked);
            assert_eq!(link(3, 9), None);
            assert_eq!(link(5, 0), None, "only web and mail links");
            assert_eq!(link(u32::MAX, 0), None);
            assert_eq!(link(0, u16::MAX), None);
        }
    }

    #[test]
    fn scrolling_goes_from_prompt_to_prompt() {
        let prompt = "\x1b]133;D\x07\x1b]133;A\x07";
        // Two lines, the second one after a blank, drawn twice. Then an empty command.
        let output = format!(
            "{prompt}top\r\n\r\n$ \r\x1b]133;A;x=1\x1b\\$ https://a.io\r\n\x1b]133;C\x07{}{prompt}$ \r\n{prompt}$ last\r\n\x1b]133;C\x07{}",
            "out\r\n".repeat(10),
            "end\r\n".repeat(10),
        );
        for (cut, pack, cols) in [(1, false, 20), (7, true, 20), (4096, true, 9)] {
            let mut term = terminal(20, 4);
            for bytes in output.as_bytes().chunks(cut) {
                term.advance(bytes);
            }
            if pack {
                term.pack();
            }
            let at = TextPoint { line: 2, col: 5 };
            assert_eq!(term.link(at).unwrap().uri, "https://a.io");
            term.resize(GridSize {
                cols,
                ..term.size()
            });
            if pack {
                term.pack();
            }
            let mut go = |dir| {
                term.scroll(ScrollTo::Prompt(dir));
                let frame = term.frame(0);
                (text(&frame.changed[0].1), frame.scroll.offset)
            };
            let (back, on) = (SearchDir::Backward, SearchDir::Forward);
            let last = go(back);
            assert_eq!(last.0, "$ last");
            assert_eq!(go(back).0, "$");
            let first = go(back);
            assert_eq!(first.0, "top");
            assert_eq!(go(back), first);
            assert_eq!(go(on).0, "$");
            assert_eq!(go(on), last);
            assert_eq!(go(on).1, 0);
        }
    }

    #[test]
    fn prompts_show_how_their_commands_ended() {
        let mut term = terminal(20, 8);
        let ended = |term: &Terminal, since| -> Vec<(String, Option<i64>, bool)> {
            let changed = term.frame(since).changed;
            let ended = changed
                .iter()
                .filter_map(|(_, row)| Some((row, row.command?)));
            ended
                .map(|(row, end)| (text(row), end.exit_code, end.first_row))
                .collect()
        };
        let end = |text: &str, code, first| (text.to_owned(), code, first);
        let prompt = "\x1b]133;A\x07$ ";
        let run = "\r\n\x1b]133;C\x07out\r\n";
        term.advance(format!("{prompt}bad{run}").as_bytes());
        assert_eq!(ended(&term, 0), [], "still running");
        let before = term.frame(0).version;
        std::thread::sleep(Duration::from_millis(20));
        // Repeated to add the command, which does not start the clock again.
        term.advance(b"\x1b]133;C;cmdline_url=bad\x07\x1b]133;D;1\x07");
        assert_eq!(ended(&term, before), [end("$ bad", Some(1), true)]);
        let row = &term.frame(0).changed[0].1;
        assert!(row.command.unwrap().duration_ms >= 20);
        // Nothing ran at the second prompt, and the last command has no exit code.
        term.advance(format!("{prompt}\r\n\x1b]133;D;1\x07{prompt}good{run}").as_bytes());
        term.advance(format!("\x1b]133;D;0\x07{prompt}odd{run}\x1b]133;D\x07").as_bytes());
        let all = [
            end("$ bad", Some(1), true),
            end("$ good", Some(0), true),
            end("$ odd", None, true),
        ];
        assert_eq!(ended(&term, 0), all);
        let rows = term.frame(0).changed;
        let shown: Vec<_> = rows.iter().filter_map(|(_, row)| row.command).collect();
        for end in shown {
            let command = term.commands().find(|command| command.number == end.number);
            assert_eq!(command.unwrap().exit_code, end.exit_code);
        }

        // A prompt over two rows.
        let mut term = terminal(20, 8);
        term.advance(format!("\x1b]133;A\x07~/dir\r\n$ x{run}\x1b]133;D;0\x07").as_bytes());
        let rows = [end("~/dir", Some(0), true), end("$ x", Some(0), false)];
        assert_eq!(ended(&term, 0), rows);
    }

    #[test]
    fn the_output_of_a_command_can_be_read() {
        let run = |command: &str, output: &str| {
            format!("\x1b]133;D\x07\x1b]133;A\x07$ {command}\r\n\x1b]133;C\x07{output}")
        };
        for pack in [false, true] {
            let mut term = terminal(20, 4);
            assert_eq!(term.command_output(), "");
            let long = "x".repeat(30);
            let many = "line\r\n".repeat(8);
            // The first command takes two rows. The last output does not end its line.
            term.advance(run(&"long ".repeat(5), &format!("{long}\r\n\r\n{many}")).as_bytes());
            term.advance(run("quiet", "").as_bytes());
            term.advance(run("part", "a\r\n\r\nb").as_bytes());
            term.advance(b"\x1b]133;D\x07\x1b]133;A\x07$ ");
            if pack {
                term.pack();
            }
            assert_eq!(term.command_output(), "a\n\nb");
            let mut back = || {
                term.scroll(ScrollTo::Prompt(SearchDir::Backward));
                term.command_output()
            };
            assert_eq!(back(), "", "of the quiet command");
            assert_eq!(back(), format!("{long}\n\n{}", ["line"; 8].join("\n")));

            // Still running.
            term.scroll(ScrollTo::Bottom);
            term.advance(b"slow\r\n\x1b]133;C\x07so far");
            assert_eq!(term.command_output(), "so far");
            term.advance(b"\x1b[?1049h");
            assert_eq!(term.command_output(), "");
        }
    }

    #[test]
    fn each_command_has_its_own_output() {
        let run = |text: &str, output: &str, code: u8| {
            format!(
                "\x1b]133;A\x07$ {text}\r\n\x1b]133;C;cmdline_url={text}\x07{output}\x1b]133;D;{code}\x07"
            )
        };
        let mut term = terminal(20, 4);
        assert_eq!(term.commands().count(), 0);
        term.advance(run("one", "a\r\nb\r\n", 0).as_bytes());
        term.advance(run("two", &"c\r\n".repeat(6), 3).as_bytes());
        term.advance(b"\x1b]133;A\x07$ three\r\n\x1b]133;C;cmdline_url=three\x07d");
        term.pack();
        let commands: Vec<_> = term.commands().collect();
        let told: Vec<_> = commands
            .iter()
            .map(|command| (command.text.as_str(), command.exit_code, command.is_running))
            .collect();
        assert_eq!(
            told,
            [
                ("one", Some(0), false),
                ("two", Some(3), false),
                ("three", None, true)
            ]
        );
        let outputs: Vec<_> = commands
            .iter()
            .map(|command| term.output_of(command.number).unwrap())
            .collect();
        assert_eq!(outputs, ["a\nb", "c\nc\nc\nc\nc\nc", "d"]);
        assert_eq!(term.output_of(0), None);
        assert_eq!(term.output_of(99), None);
    }

    #[test]
    fn commands_can_be_read_back() {
        let mut term = terminal(20, 4);
        let prompt = "\x1b]133;D;0\x07\x1b]133;A\x07$ ";
        let run =
            |text: &str| format!("{prompt}x\r\n\x1b]133;C\x07\x1b]133;C;cmdline_url={text}\x07");
        assert_eq!(term.command(), "");
        term.advance(run("one%3B%0A%ED%95%9C 글").as_bytes());
        assert_eq!(term.command(), "", "still running");
        term.advance("out\r\n".repeat(5).as_bytes());
        term.advance(run("two").as_bytes());
        term.advance("out\r\n".repeat(5).as_bytes());
        // The shell does not tell what the last command was.
        term.advance(format!("{prompt}x\r\n\x1b]133;C\x07{prompt}").as_bytes());
        assert_eq!(term.command(), "two");
        term.pack();
        let mut back = || {
            term.scroll(ScrollTo::Prompt(SearchDir::Backward));
            term.command()
        };
        assert_eq!(back(), "two");
        assert_eq!(back(), "one;\n한 글");
        term.advance(b"\x1b[?1049h");
        assert_eq!(term.command(), "");
    }

    #[test]
    fn scrolling_to_a_line_shows_it() {
        let mut term = terminal(10, 4);
        let lines: Vec<_> = (0..100).map(|i| i.to_string()).collect();
        term.advance(lines.join("\r\n").as_bytes());
        term.pack();
        let mut top = |line| {
            term.scroll(ScrollTo::Line(line));
            text(&term.frame(0).changed[0].1)
        };
        assert_eq!(top(98), "96");
        assert_eq!(top(50), "48");
        // Already on screen.
        assert_eq!(top(51), "48");
        assert_eq!(top(0), "0");
        assert_eq!(top(u32::MAX), "96");
    }

    #[test]
    fn packing_the_scrollback_changes_nothing_visible() {
        let mut plain = terminal(20, 4);
        let mut packing = terminal(20, 4);
        let check = |plain: &mut Terminal, packing: &mut Terminal, step: &str| {
            assert_eq!(plain.frame(0), packing.frame(0), "{step}");
        };
        let all = TextRange {
            start: TextPoint { line: 0, col: 0 },
            end: TextPoint {
                line: u32::MAX,
                col: u16::MAX,
            },
            block: false,
        };
        let mixed: String = (0..200)
            .map(|i| {
                format!("{i} \x1b[31mred\x1b[44m 한글e\u{301} \x1b[0m\ttab \x1b[1;4m漢字漢字漢\x1b[0m\r\n")
            })
            .collect();
        let many: String = (0..SCROLLBACK_LINES - 50)
            .map(|i| format!("line {i}\r\n"))
            .collect();
        type Step<'a> = (&'a str, &'a dyn Fn(&mut Terminal));
        let output = |bytes: &str| {
            let bytes = bytes.to_owned();
            move |term: &mut Terminal| drop(term.advance(bytes.as_bytes()))
        };
        let resize = |cols, rows| {
            move |term: &mut Terminal| {
                term.resize(GridSize {
                    cols,
                    rows,
                    cell_px: (8, 16),
                });
            }
        };
        let scroll = |lines| move |term: &mut Terminal| term.scroll(ScrollTo::Delta(lines));
        let steps: [Step; 17] = [
            ("mixed", &output(&mixed)),
            ("scroll up", &scroll(150)),
            ("scroll down", &scroll(-150)),
            ("narrower", &resize(13, 6)),
            ("more", &output(&mixed)),
            ("wider", &resize(31, 3)),
            ("past the limit", &output(&many)),
            ("scroll to the top", &scroll(20_000)),
            ("output while scrolled", &output("new\r\nlines\r\n")),
            ("scroll to the bottom", &scroll(-20_000)),
            ("alternate screen", &output("\x1b[?1049h\x1b[2;3Heditor")),
            ("resize the alternate screen", &resize(25, 7)),
            ("scroll the alternate screen", &scroll(5)),
            ("primary screen", &output("\x1b[?1049lback\r\n")),
            ("clear and refill", &output(&format!("\x1b[3J{mixed}"))),
            ("clear", &output("\x1b[3J")),
            ("reset", &output(&format!("{mixed}\x1bc"))),
        ];
        for (name, step) in steps {
            packing.pack();
            check(&mut plain, &mut packing, name);
            step(&mut plain);
            step(&mut packing);
            check(&mut plain, &mut packing, name);
            packing.pack();
            check(&mut plain, &mut packing, name);
            assert!(plain.text(all) == packing.text(all), "text after {name}");
        }
    }

    #[test]
    fn the_scrollback_can_get_shorter_and_longer() {
        let output = |lines: std::ops::Range<u32>| -> String {
            lines.map(|i| format!("line {i}\r\n")).collect()
        };
        for (packed, alt) in [(false, false), (true, false), (false, true), (true, true)] {
            let mut term = terminal(20, 4);
            term.advance(output(0..100).as_bytes());
            if packed {
                term.pack();
            }
            if alt {
                term.advance(b"\x1b[?1049h");
            }
            term.set_scrollback(10);
            if alt {
                term.advance(b"\x1b[?1049l");
            }
            let mut check = |history: u32, first: &str| {
                assert_eq!(term.frame(0).scroll.history, history, "{packed} {alt}");
                let start = TextPoint { line: 0, col: 0 };
                let end = TextPoint { line: 0, col: 19 };
                let block = false;
                let text = term.text(TextRange { start, end, block });
                assert_eq!(text, first, "{packed} {alt}");
            };
            // Three lines and the cursor's are on the screen.
            check(10, "line 87");
            term.set_scrollback(20);
            term.advance(output(100..115).as_bytes());
            assert_eq!(term.frame(0).scroll.history, 20, "{packed} {alt}");
            term.set_scrollback(0);
            assert_eq!(term.frame(0).scroll.history, 0, "{packed} {alt}");
        }
    }

    #[test]
    fn programs_can_notify() {
        let mut term = terminal(10, 2);
        let notify = |title: &str, body: &str| TermEvent::Notify {
            title: title.into(),
            body: body.into(),
        };
        let output = "\x1b]9;done; 끝\x07\x1b]777;notify;Build;ok;1\x1b\\\x1b]777;notify;only\x07";
        let expected = [
            notify("", "done; 끝"),
            notify("Build", "ok;1"),
            notify("only", ""),
        ];
        assert_eq!(term.advance(output.as_bytes()), expected);
        // Progress, a directory, nothing, and another extension.
        let other = b"\x1b]9;4;1;50\x07\x1b]9;9;/tmp\x07\x1b]9;\x07\x1b]777;precmd\x07";
        assert_eq!(term.advance(other), []);
    }

    #[test]
    fn finished_commands_are_reported() {
        let mut term = terminal(10, 2);
        let start = b"\x1b]133;A\x07$ \x1b]133;C\x07\x1b]133;C;cmdline_url=make%20x\x07";
        assert_eq!(term.advance(start), [TermEvent::Prompt]);
        let events = term.advance(b"\x1b]133;D;2\x07");
        let [
            TermEvent::CommandFinished {
                command, exit_code, ..
            },
        ] = &events[..]
        else {
            panic!("{events:?}");
        };
        assert_eq!((command.as_str(), *exit_code), ("make x", Some(2)));
        // An empty command line repeats the exit code.
        let events = term.advance(b"\x1b]133;A\x07$ \x1b]133;D;2\x07");
        assert_eq!(events, [TermEvent::Prompt]);
    }

    #[test]
    fn programs_can_report_their_status() {
        let mut term = terminal(10, 2);
        let report = |body: &str| {
            let report = agent::parse(format!("7501;{body}").as_bytes());
            TermEvent::Status(report.unwrap())
        };
        // In the order of the output, as a prompt ends what was reported before it.
        let events = term.advance(
            b"\x1b]7501;state=working\x07\x1b]133;A\x07\x1b]7501;state=done\x1b\\\x1b]7501;x=1\x07",
        );
        let expected = [
            report("state=working"),
            TermEvent::Prompt,
            report("state=done"),
        ];
        assert_eq!(events, expected);
        // A full reset removes every record.
        assert_eq!(term.advance(b"\x1bc"), [report("state=clear")]);
        // The answer comes before the one to the question after it.
        let events = term.advance(b"\x1b]7501;?\x1b\\\x1b[c");
        let [TermEvent::Reply(status), TermEvent::Reply(_)] = &events[..] else {
            panic!("{events:?}");
        };
        assert_eq!(status, agent::QUERY_REPLY);
    }

    #[test]
    fn the_cursor_has_the_default_shape_until_a_program_sets_one() {
        let mut term = terminal(10, 2);
        let mut shape = |output: &str| {
            term.advance(output.as_bytes());
            term.frame(0).cursor.unwrap().shape
        };
        assert_eq!(shape("$ "), CursorShape::Default);
        assert_eq!(shape("\x1b[?12h"), CursorShape::Default);
        assert_eq!(shape("\x1b[2 q"), CursorShape::Block);
        assert_eq!(shape("\x1b[4 q"), CursorShape::Underline);
        assert_eq!(shape("\x1b[6 q"), CursorShape::Beam);
        assert_eq!(shape("\x1b[?25l"), CursorShape::Hidden);
        assert_eq!(shape("\x1b[?25h\x1b[0 q"), CursorShape::Default);
    }

    #[test]
    fn the_cursor_blinks_as_the_user_likes_until_a_program_chooses() {
        let mut term = terminal(10, 2);
        let mut blink = |output: &str| {
            term.advance(output.as_bytes());
            term.frame(0).cursor.unwrap().blink
        };
        assert_eq!(blink("$ "), None);
        assert_eq!(blink("\x1b[?12h"), Some(true));
        assert_eq!(blink("\x1b[?12l\x1b[?25h"), None);
        assert_eq!(blink("\x1b[5 q"), Some(true));
        assert_eq!(blink("\x1b[6 q"), Some(false));
        assert_eq!(blink("\x1b[0 q"), None);
    }

    #[test]
    fn color_queries_get_the_theme_unless_a_program_chose() {
        let mut term = terminal(10, 2);
        let ask = |term: &mut Terminal, what: &str| {
            let events = term.advance(format!("\x1b]{what};?\x07").as_bytes());
            events.into_iter().find_map(|event| match event {
                TermEvent::Reply(text) => Some(text),
                _ => None,
            })
        };
        assert_eq!(ask(&mut term, "11"), None);
        let mut indexed = vec![[0; 3]; 256];
        indexed[4] = [4, 5, 6];
        term.set_theme(ThemeColors {
            indexed,
            foreground: [1; 3],
            background: [0x11, 0x22, 0x33],
            cursor: [3; 3],
        });
        for (what, color) in [
            ("10", "0101/0101/0101"),
            ("11", "1111/2222/3333"),
            ("12", "0303/0303/0303"),
            ("4;4", "0404/0505/0606"),
        ] {
            let reply = format!("\x1b]{what};rgb:{color}\x07");
            assert_eq!(ask(&mut term, what), Some(reply));
        }
        term.advance(b"\x1b]11;#ffffff\x07");
        let own = ask(&mut term, "11").unwrap();
        assert!(own.contains("ffff/ffff/ffff"), "{own:?}");
        term.advance(b"\x1b]111\x07");
        let back = ask(&mut term, "11").unwrap();
        assert!(back.contains("1111/2222/3333"), "{back:?}");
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
