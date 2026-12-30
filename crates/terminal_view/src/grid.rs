//! The client's copy of the screen and how it is drawn.

use crate::{
    images::Shown,
    selection::{self, Selection, Span, Unit},
    spoken::Heard,
    theme,
};
use config::{Appearance, Config};
use gpui::{
    App, BorderStyle, Bounds, ContentMask, Font, FontFallbacks, FontFeatures, FontWeight, Hsla,
    Pixels, Point, ShapedLine, SharedString, TextAlign, TextRun, Window, fill, font, outline,
    point, px, rgb, size,
};
use mux_protocol::{
    CommandEnd, Cursor, CursorShape, Frame, FrameVersion, Modes, Row, RunKind, ScrollInfo, Style,
    TextPoint, TextRange,
};
use std::{
    collections::HashMap,
    ops::Range,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};
use unicode_width::UnicodeWidthChar;

/// Characters that end a word, besides blanks.
const WORD_SEPARATORS: &str = ",│`|:\"'()[]{}<>";

/// How wide the button is that asks an agent about a command.
pub const ASK_COLS: u16 = 11;

/// How long a smooth cursor takes to reach its new place.
const SLIDE_TIME: Duration = Duration::from_millis(80);

#[derive(Clone, Copy)]
pub struct Cell {
    pub width: Pixels,
    pub height: Pixels,
    /// How far down text moves from the middle of its line.
    text_offset: Pixels,
}

impl Cell {
    pub fn measure(font: &config::Font, window: &Window) -> Self {
        let text = window.text_system();
        let id = text.resolve_font(&terminal_font(&Style::default(), font));
        let size = px(font.size);
        let width = text.em_advance(id, size).unwrap_or(size * 0.6);
        Self {
            // Small fonts can be narrower than what the settings take away.
            width: (width + px(font.letter_spacing)).max(px(1.)),
            height: px((font.size * font.line_height).round()),
            text_offset: px(font.offset),
        }
    }

    /// Edges are rounded to device pixels so that neighbouring backgrounds meet without a seam.
    pub fn bounds(
        &self,
        origin: Point<Pixels>,
        (col, row): (u16, u16),
        cols: u16,
        scale: f32,
    ) -> Bounds<Pixels> {
        let snap = |x: Pixels| px((f32::from(x) * scale).round() / scale);
        let top = origin.y + self.height * row as f32;
        Bounds::from_corners(
            point(snap(origin.x + self.width * col as f32), snap(top)),
            point(
                snap(origin.x + self.width * (col + cols) as f32),
                snap(top + self.height),
            ),
        )
    }
}

pub struct Grid {
    pub version: FrameVersion,
    pub cursor: Option<Cursor>,
    /// The cursor is in the part of its blinking where it does not show.
    pub blinked_off: bool,
    /// The last move of a smooth cursor. Without one, it appears in place.
    slide: Option<Slide>,
    pub modes: Modes,
    pub scroll: ScrollInfo,
    pub selection: Option<Selection>,
    /// What the search found, from new to old.
    pub matches: Vec<TextRange>,
    /// Index of the match the user is at.
    pub current_match: usize,
    /// The pictures in view, by key.
    pub images: HashMap<u32, Shown>,
    cols: u16,
    lines: Vec<Line>,
    /// What the line layouts were made with.
    appearance: Arc<Appearance>,
}

impl Default for Grid {
    fn default() -> Self {
        Self {
            version: FrameVersion::default(),
            cursor: None,
            blinked_off: false,
            slide: None,
            modes: Modes::default(),
            scroll: ScrollInfo::default(),
            selection: None,
            matches: Vec::new(),
            current_match: 0,
            images: HashMap::new(),
            cols: 0,
            lines: Vec::new(),
            appearance: Config::default().dark,
        }
    }
}

/// A move of the cursor, in columns and rows.
struct Slide {
    from: (f32, f32),
    to: (u16, u16),
    started: Instant,
}

impl Slide {
    /// How far the cursor still is from `to`. Starts another move when that is a new place.
    fn follow(slide: &mut Option<Self>, to: (u16, u16), now: Instant) -> (f32, f32) {
        let place = (f32::from(to.0), f32::from(to.1));
        let from = match slide {
            None => place,
            Some(slide) => {
                let left = slide.left(now);
                if slide.to == to {
                    return left;
                }
                (
                    f32::from(slide.to.0) + left.0,
                    f32::from(slide.to.1) + left.1,
                )
            }
        };
        *slide = Some(Self {
            from,
            to,
            started: now,
        });
        (from.0 - place.0, from.1 - place.1)
    }

    fn left(&self, now: Instant) -> (f32, f32) {
        let passed = now.duration_since(self.started).as_secs_f32() / SLIDE_TIME.as_secs_f32();
        // Fast at first, then slower.
        let left = (1. - passed.min(1.)).powi(3);
        (
            (self.from.0 - f32::from(self.to.0)) * left,
            (self.from.1 - f32::from(self.to.1)) * left,
        )
    }
}

/// Pictures in lower layers are behind colored cells.
const BEHIND_CELLS: i64 = -1_073_741_824;

#[derive(Default, Clone)]
struct Line {
    row: Row,
    /// Dropped when the row changes.
    layout: Option<Rc<LineLayout>>,
}

struct LineLayout {
    backgrounds: Vec<(u16, u16, Hsla)>,
    texts: Vec<(u16, ShapedLine)>,
    /// Runs with an underline or strikeout, drawn across whole cells.
    decorations: Vec<(u16, u16, Style, Hsla)>,
}

impl Grid {
    /// What the screen shows, for screen readers.
    pub fn text(&self) -> String {
        let mut text = self.texts(self.lines.len()).join("\n");
        text.truncate(text.trim_end().len());
        text
    }

    /// The lines down to the cursor. `None` if that is out of view.
    pub fn heard(&self) -> Option<Heard> {
        let cursor = self.cursor?;
        Some(Heard {
            cols: self.cols,
            lines: self.texts(cursor.row as usize + 1),
        })
    }

    fn texts(&self, count: usize) -> Vec<String> {
        let lines = self.lines.iter().take(count).map(|line| {
            let mut text = String::new();
            let mut col = 0;
            for run in &line.row.runs {
                text.extend((col..run.col).map(|_| ' '));
                text.push_str(&run.text);
                col = run.col + run.cols;
            }
            text.truncate(text.trim_end().len());
            text
        });
        lines.collect()
    }

    /// The version of each picture in view, by key.
    pub fn shown_images(&self) -> HashMap<u32, u32> {
        let slices = self.lines.iter().flat_map(|line| &line.row.images);
        slices.map(|slice| (slice.key, slice.version)).collect()
    }

    /// Those whose layer is in `layers`, the lowest first. Each line draws its own part, as the lines
    /// can be apart.
    fn paint_images(
        &self,
        layers: Range<i64>,
        origin: Point<Pixels>,
        cell: Cell,
        window: &mut Window,
    ) {
        let rows = self.lines.iter().enumerate();
        let slices = rows.flat_map(|(row, line)| line.row.images.iter().map(move |it| (row, it)));
        let mut slices: Vec<_> = slices
            .filter(|(_, slice)| layers.contains(&slice.layer.into()))
            .collect();
        slices.sort_by_key(|(_, slice)| (slice.layer, slice.key));
        for (row, slice) in slices {
            let Some(image) = self.images.get(&slice.key).and_then(Shown::frame) else {
                continue;
            };
            let cols = slice.cols.min(self.cols.saturating_sub(slice.col));
            let part = cell.bounds(origin, (slice.col, row as u16), cols, window.scale_factor());
            let top = origin.y + cell.height * (row as f32 - f32::from(slice.row));
            let room = size(
                cell.width * f32::from(slice.cols),
                cell.height * f32::from(slice.rows),
            );
            let pixels = image.size(0).map(|side| side.0 as f32);
            let [left, above, width, height] = slice.area.map(|side| side as f32);
            let zoom = (room.width / px(width)).min(room.height / px(height));
            let start = point(part.left(), top);
            let area = Bounds::new(start, size(px(width * zoom), px(height * zoom)));
            let whole = Bounds::new(
                start - point(px(left * zoom), px(above * zoom)),
                pixels.map(|side| px(side * zoom)),
            );
            let part = part.intersect(&area);
            // One that does not fit into the memory of the GPU is left out.
            let _ = window.paint_image(part, whole, Default::default(), image.clone(), 0, false);
        }
    }

    /// Drops the selection when the text under it changes.
    pub fn apply(&mut self, frame: Frame) {
        let selected: Vec<_> = self.selected().map_or(Vec::new(), |range| {
            let top = self.top_line();
            (top..)
                .zip(&self.lines)
                .filter(|(line, _)| selection::columns(&range, *line, self.cols).is_some())
                .map(|(line, old)| (line, old.row.clone()))
                .collect()
        });
        // Line numbers mean something else on another screen, at another width, or once the
        // scrollback was cleared.
        let renumbered = frame.cols != self.cols
            || frame.modes.alt_screen != self.modes.alt_screen
            || frame.scroll.history < self.scroll.history;
        // The text jumps, so the cursor goes with it.
        if renumbered || frame.scroll.offset != self.scroll.offset {
            self.slide = None;
        }
        self.version = frame.version;
        self.cursor = frame.cursor;
        self.modes = frame.modes;
        self.scroll = frame.scroll;
        if frame.cols != self.cols {
            // How commands ended is shown at the right edge.
            for line in &mut self.lines {
                line.layout = None;
            }
        }
        self.cols = frame.cols;
        self.lines.resize(frame.rows as usize, Line::default());
        for (index, row) in frame.changed {
            if let Some(line) = self.lines.get_mut(index as usize)
                && line.row != row
            {
                *line = Line { row, layout: None };
            }
        }
        let top = self.top_line();
        let changed = selected.iter().any(|(line, old)| {
            line.checked_sub(top)
                .and_then(|row| self.lines.get(row as usize))
                .is_some_and(|new| new.row.runs != old.runs)
        });
        if renumbered || changed {
            self.selection = None;
        }
        if renumbered {
            self.matches.clear();
        }
    }

    pub fn selected(&self) -> Option<TextRange> {
        self.selection?.range(self.cols)
    }

    /// The column and row of the button for each command that failed, and the command's number.
    pub fn asks(&self) -> impl Iterator<Item = (u16, u16, u64)> {
        (0..).zip(&self.lines).filter_map(|(row, line)| {
            let end = line.row.command?;
            Some((place_ask(&line.row, end, self.cols)?, row, end.number))
        })
    }

    /// Number of the first visible line, counted from the oldest one in the scrollback.
    fn top_line(&self) -> u32 {
        self.scroll.history.saturating_sub(self.scroll.offset)
    }

    /// The bottom right corner of the screen.
    pub fn end(&self) -> TextPoint {
        TextPoint {
            line: self.top_line() + (self.lines.len() as u32).saturating_sub(1),
            col: self.cols.saturating_sub(1),
        }
    }

    /// Where the visible lines of `range` are.
    fn bounds_of(
        &self,
        range: &TextRange,
        origin: Point<Pixels>,
        cell: Cell,
        scale: f32,
    ) -> impl Iterator<Item = Bounds<Pixels>> {
        let top = self.top_line();
        let lines = range.start.line.max(top)..=range.end.line.min(self.end().line);
        lines.filter_map(move |line| {
            let (first, last) = selection::columns(range, line, self.cols)?;
            let at = (first, (line - top) as u16);
            Some(cell.bounds(origin, at, last - first + 1, scale))
        })
    }

    fn paint_range(
        &self,
        range: &TextRange,
        color: Hsla,
        origin: Point<Pixels>,
        cell: Cell,
        window: &mut Window,
    ) {
        for bounds in self.bounds_of(range, origin, cell, window.scale_factor()) {
            window.paint_quad(fill(bounds, color));
        }
    }

    pub fn paint_link(
        &self,
        range: &TextRange,
        origin: Point<Pixels>,
        cell: Cell,
        window: &mut Window,
    ) {
        let color = rgb(self.appearance.colors.link);
        for bounds in self.bounds_of(range, origin, cell, window.scale_factor()) {
            let start = point(bounds.left(), bounds.bottom() - px(1.));
            let line = Bounds::new(start, size(bounds.size.width, px(1.)));
            window.paint_quad(fill(line, color));
        }
    }

    /// The cell at `(x, y)`, measured in cells from the top left corner.
    pub fn point_at(&self, (x, y): (f32, f32)) -> TextPoint {
        let end = self.end();
        TextPoint {
            line: (self.top_line() + y.max(0.) as u32).min(end.line),
            col: (x.max(0.) as u16).min(end.col),
        }
    }

    /// What a click at `(x, y)`, measured in cells from the top left corner, covers.
    pub fn span_at(&self, (x, y): (f32, f32), unit: Unit) -> Span {
        let row = (y.max(0.) as usize).min(self.lines.len().saturating_sub(1));
        let x = x.clamp(0., self.cols as f32);
        let col = (x as u16).min(self.cols.saturating_sub(1));
        let character = |row: usize, col| character_at(&self.lines.get(row)?.row, col);
        let wraps_at = |row: usize| self.lines.get(row)?.row.wraps_at;
        // shortcut: a wrapped line counts only as far as it is in view.
        let (first, last) = match unit {
            Unit::Line => {
                let (mut first, mut last) = (row, row);
                while first > 0 && wraps_at(first - 1).is_some() {
                    first -= 1;
                }
                while last + 1 < self.lines.len() && wraps_at(last).is_some() {
                    last += 1;
                }
                ((first, 0), (last, self.cols))
            }
            Unit::Cell | Unit::Block => {
                let (start, cols) = character(row, col).map_or((col, 1), |c| (c.col, c.cols));
                let past_middle = x - start as f32 >= cols as f32 / 2.;
                let edge = if past_middle { start + cols } else { start };
                ((row, edge), (row, edge))
            }
            Unit::Word => {
                let word = |(row, col): (usize, u16)| {
                    character(row, col)
                        .filter(|c| !c.text.starts_with(char::is_whitespace))
                        .filter(|c| !c.text.starts_with(|c| WORD_SEPARATORS.contains(c)))
                        .map(|c| (row, c))
                };
                let before = |(row, col): (usize, u16)| match col.checked_sub(1) {
                    Some(col) => Some((row, col)),
                    None => {
                        let row = row.checked_sub(1)?;
                        Some((row, wraps_at(row)?.checked_sub(1)?))
                    }
                };
                let after = |(row, col): (usize, u16)| match wraps_at(row) {
                    Some(end) if end == col => (row + 1, 0),
                    _ => (row, col),
                };
                let (start, cols) = character(row, col).map_or((col, 1), |c| (c.col, c.cols));
                let (mut first, mut last) = ((row, start), (row, start + cols));
                if word(first).is_some() {
                    while let Some((row, c)) = before(first).and_then(word) {
                        first = (row, c.col);
                    }
                    while let Some((row, c)) = word(after(last)) {
                        last = (row, c.col + c.cols);
                    }
                }
                (first, last)
            }
        };
        let at = |(row, col): (usize, u16)| TextPoint {
            line: self.top_line() + row as u32,
            col,
        };
        (at(first), at(last))
    }

    /// Whether the cursor blinks while its pane has the keyboard focus.
    pub fn blinks(&self) -> bool {
        self.cursor.is_some_and(|cursor| {
            cursor.shape != CursorShape::Hidden
                && cursor.blink.unwrap_or(self.appearance.cursor.blink)
        })
    }

    /// Call before painting.
    pub fn set_appearance(&mut self, appearance: Arc<Appearance>) {
        if !Arc::ptr_eq(&appearance, &self.appearance) {
            for line in &mut self.lines {
                line.layout = None;
            }
            self.appearance = appearance;
        }
    }

    pub fn paint(
        &mut self,
        origin: Point<Pixels>,
        cell: Cell,
        focused: bool,
        preedit: Option<&str>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let appearance = self.appearance.clone();
        let colors = &appearance.colors;
        let scale = window.scale_factor();
        let cols = self.cols;
        let layouts: Vec<_> = self
            .lines
            .iter_mut()
            .map(|line| {
                line.layout
                    .get_or_insert_with(|| {
                        Rc::new(shape_row(&line.row, cols, cell, &appearance, window))
                    })
                    .clone()
            })
            .collect();
        // The protocol of kitty puts the lowest ones behind colored cells too.
        let (lowest, highest) = (i64::from(i32::MIN), i64::from(i32::MAX) + 1);
        self.paint_images(lowest..BEHIND_CELLS, origin, cell, window);
        for (row, layout) in layouts.iter().enumerate() {
            for (col, cols, color) in &layout.backgrounds {
                let bounds = cell.bounds(origin, (*col, row as u16), *cols, scale);
                window.paint_quad(fill(bounds, *color));
            }
        }
        self.paint_images(BEHIND_CELLS..0, origin, cell, window);
        // In the padding next to the prompts, as far as there is any.
        let padding = appearance.window.padding[1];
        let blocks = &appearance.command_blocks;
        let failed = blocks.failed_color.unwrap_or(colors.palette[1]);
        for (row, line) in self.lines.iter().enumerate() {
            let Some(end) = line.row.command else {
                continue;
            };
            if end.first_row && blocks.separator > 0. {
                let row = cell.bounds(origin, (0, row as u16), cols, scale);
                let line = Bounds::new(row.origin, size(row.size.width, px(blocks.separator)));
                let color = blocks.separator_color.unwrap_or(colors.border);
                window.paint_quad(fill(line, rgb(color)));
            }
            let color = match end.exit_code {
                None => continue,
                Some(0) => colors.palette[2],
                Some(_) => failed,
            };
            let row = cell.bounds(origin, (0, row as u16), 1, scale);
            if let Some((bounds, radius)) = place_marker(blocks.marker, end.first_row, row, padding)
            {
                window.paint_quad(fill(bounds, rgb(color)).corner_radii(radius));
            }
        }
        for (index, range) in self.matches.iter().enumerate() {
            let color = if index == self.current_match {
                colors.current_match
            } else {
                colors.search_match
            };
            self.paint_range(range, rgb(color).into(), origin, cell, window);
        }
        if let Some(range) = self.selected() {
            self.paint_range(&range, rgb(colors.selection).into(), origin, cell, window);
        }
        for (row, layout) in layouts.iter().enumerate() {
            for (col, text) in &layout.texts {
                paint_text(text, origin, (*col, row as u16), cell, window, cx);
            }
            for (col, cols, style, color) in &layout.decorations {
                let bounds = cell.bounds(origin, (*col, row as u16), *cols, scale);
                paint_decorations(style, *color, bounds, window);
            }
        }
        self.paint_images(0..highest, origin, cell, window);
        let Some(cursor) = self.cursor else { return };
        match preedit {
            Some(text) => {
                self.slide = None;
                self.paint_preedit(text, cursor, origin, cell, window, cx);
            }
            None => self.paint_cursor(cursor, origin, cell, focused, window, cx),
        }
    }

    fn paint_cursor(
        &mut self,
        cursor: Cursor,
        origin: Point<Pixels>,
        cell: Cell,
        focused: bool,
        window: &mut Window,
        cx: &mut App,
    ) {
        let under = self
            .lines
            .get(cursor.row as usize)
            .and_then(|line| character_at(&line.row, cursor.col));
        let (col, cols) = under
            .as_ref()
            .map_or((cursor.col, 1), |under| (under.col, under.cols));
        let place = cell.bounds(origin, (col, cursor.row), cols, window.scale_factor());
        let mut bounds = place;
        let smooth = self.appearance.cursor.smooth && focused && !cx.reduce_motion();
        if smooth && cursor.shape != CursorShape::Hidden {
            let left = Slide::follow(&mut self.slide, (col, cursor.row), Instant::now());
            if left != (0., 0.) {
                bounds.origin += point(cell.width * left.0, cell.height * left.1);
                window.request_animation_frame();
            }
        } else {
            self.slide = None;
        }
        let colors = &self.appearance.colors;
        let color = Hsla::from(rgb(colors.cursor));
        let text_color = rgb(colors.cursor_text).into();
        let settings = &self.appearance.cursor;
        let thickness = px(settings.thickness);
        let shape = match cursor.shape {
            CursorShape::Hidden => return,
            _ if self.blinked_off => return,
            _ if !focused => settings.inactive_shape,
            CursorShape::Default => settings.shape,
            CursorShape::Block => config::CursorShape::Block,
            CursorShape::Underline => config::CursorShape::Underline,
            CursorShape::Beam => config::CursorShape::Bar,
        };
        match shape {
            config::CursorShape::Block => {
                window.paint_quad(fill(bounds, color));
                if let Some(under) = under.filter(|under| !under.style.hidden) {
                    let width = cell.width * cols as f32;
                    let text = shape_text(
                        under.text,
                        &font_style(&under.style, &self.appearance),
                        text_color,
                        Some(width),
                        &self.appearance.font,
                        window,
                    );
                    // On its way, the block covers only a part of the character or none.
                    window.with_content_mask(Some(ContentMask { bounds }), |window| {
                        paint_text(&text, origin, (col, cursor.row), cell, window, cx);
                        paint_decorations(&under.style, text_color, place, window);
                    });
                }
            }
            config::CursorShape::Bar => {
                let bar = Bounds::new(bounds.origin, size(thickness, bounds.size.height));
                window.paint_quad(fill(bar, color));
            }
            config::CursorShape::Underline => {
                let top = point(bounds.left(), bounds.bottom() - thickness);
                let line = Bounds::new(top, size(bounds.size.width, thickness));
                window.paint_quad(fill(line, color));
            }
            config::CursorShape::HollowBlock => {
                window.paint_quad(outline(bounds, color, BorderStyle::Solid));
            }
        }
    }

    fn paint_preedit(
        &self,
        text: &str,
        cursor: Cursor,
        origin: Point<Pixels>,
        cell: Cell,
        window: &mut Window,
        cx: &mut App,
    ) {
        let Appearance {
            font,
            cursor: settings,
            colors,
            ..
        } = &*self.appearance;
        let foreground = rgb(colors.foreground).into();
        let characters = split_columns(text);
        let width = characters.iter().map(|(_, cols)| cols).sum();
        let mut col = cursor.col.min(self.cols.saturating_sub(width));
        let bounds = cell.bounds(origin, (col, cursor.row), width, window.scale_factor());
        window.paint_quad(fill(bounds, rgb(colors.background)));
        let style = Style {
            underline: true,
            ..Style::default()
        };
        paint_decorations(&style, foreground, bounds, window);
        for (text, cols) in characters {
            let width = cell.width * cols as f32;
            let text = shape_text(text, &style, foreground, Some(width), font, window);
            paint_text(&text, origin, (col, cursor.row), cell, window, cx);
            col += cols;
        }
        let end = cell.bounds(origin, (col, cursor.row), 1, window.scale_factor());
        let bar = Bounds::new(end.origin, size(px(settings.thickness), end.size.height));
        window.paint_quad(fill(bar, rgb(colors.cursor)));
    }
}

/// Splits text into characters with the columns they take. Combining characters stay attached.
fn split_columns(text: &str) -> Vec<(String, u16)> {
    let mut characters: Vec<(String, u16)> = Vec::new();
    for c in text.chars().filter(|c| !c.is_control()) {
        match (c.width().unwrap_or(0), characters.last_mut()) {
            (0, Some((last, _))) => last.push(c),
            (width, _) => characters.push((c.into(), width.max(1) as u16)),
        }
    }
    characters
}

struct Character {
    text: String,
    col: u16,
    cols: u16,
    style: Style,
}

fn character_at(row: &Row, col: u16) -> Option<Character> {
    let run = row
        .runs
        .iter()
        .find(|run| (run.col..run.col + run.cols).contains(&col))?;
    let offset = col - run.col;
    let nth = |n: u16| run.text.chars().nth(n as usize).map(String::from);
    let (text, col, cols) = match run.kind {
        RunKind::Narrow => (nth(offset)?, col, 1),
        RunKind::Wide => (nth(offset / 2)?, run.col + offset / 2 * 2, 2),
        RunKind::Cluster => (run.text.clone(), run.col, run.cols),
    };
    Some(Character {
        text,
        col,
        cols,
        style: run.style,
    })
}

fn shape_row(
    row: &Row,
    cols: u16,
    cell: Cell,
    appearance: &Appearance,
    window: &Window,
) -> LineLayout {
    let mut layout = LineLayout {
        backgrounds: Vec::new(),
        texts: Vec::new(),
        decorations: Vec::new(),
    };
    for run in &row.runs {
        // Shapes continue the background of a neighbouring cell, so their color has to stay.
        let contrast = if run.text.chars().all(|c| c == ' ' || is_shape(c)) {
            1.
        } else {
            appearance.text.minimum_contrast
        };
        let (color, background) = theme::colors(&run.style, appearance, contrast);
        if let Some(background) = background {
            match layout.backgrounds.last_mut() {
                Some((col, cols, last)) if *last == background && *col + *cols == run.col => {
                    *cols += run.cols;
                }
                _ => layout.backgrounds.push((run.col, run.cols, background)),
            }
        }
        if run.style.hidden {
            continue;
        }
        if run.style.underline || run.style.strikeout {
            layout
                .decorations
                .push((run.col, run.cols, run.style, color));
        }
        if run.text.chars().all(|c| c == ' ') {
            continue;
        }
        let width = match run.kind {
            RunKind::Narrow => cell.width,
            RunKind::Wide => cell.width * 2.,
            RunKind::Cluster => cell.width * run.cols as f32,
        };
        let text = shape_text(
            run.text.clone(),
            &font_style(&run.style, appearance),
            color,
            Some(width),
            &appearance.font,
            window,
        );
        layout.texts.push((run.col, text));
    }
    if let Some((col, text)) = row.command.and_then(|end| place_end(row, end, cols)) {
        let colors = &appearance.colors;
        let color = if row.command.is_some_and(|end| end.failed()) {
            let color = appearance.command_blocks.failed_color;
            color.unwrap_or(colors.palette[1])
        } else {
            colors.palette[8]
        };
        let color = theme::readable(color, colors.background, appearance.text.minimum_contrast);
        let (style, color) = (Style::default(), rgb(color).into());
        let text = shape_text(
            text,
            &style,
            color,
            Some(cell.width),
            &appearance.font,
            window,
        );
        layout.texts.push((col, text));
    }
    layout
}

/// `style` without bold if only colors are to show it.
fn font_style(style: &Style, appearance: &Appearance) -> Style {
    Style {
        bold: style.bold && appearance.text.bold != config::Bold::Bright,
        ..*style
    }
}

/// Lines, blocks, and the separators of Powerline prompts.
fn is_shape(c: char) -> bool {
    matches!(c, '\u{2500}'..='\u{259f}' | '\u{e0b0}'..='\u{e0d7}')
}

/// What to show at the right edge about a command that ended, and its column. `None` if the prompt
/// leaves no room.
fn place_end(row: &Row, end: CommandEnd, cols: u16) -> Option<(u16, String)> {
    if !end.first_row {
        return None;
    }
    let time = duration(end.duration_ms);
    let text = match end.exit_code {
        None => time,
        Some(0) => format!("✓ 0 · {time}"),
        Some(code) => format!("✗ {code} · {time}"),
    };
    let used = row.runs.last().map_or(0, |run| run.col + run.cols);
    let col = cols.checked_sub(text.chars().count() as u16)?;
    (col >= used + 2).then_some((col, text))
}

/// The column of the button that asks an agent about a command that failed. It is left of what
/// `place_end` shows. `None` if there is no room.
fn place_ask(row: &Row, end: CommandEnd, cols: u16) -> Option<u16> {
    let (col, _) = place_end(row, end, cols).filter(|_| end.failed())?;
    let used = row.runs.last().map_or(0, |run| run.col + run.cols);
    let col = col.checked_sub(ASK_COLS + 1)?;
    (col > used).then_some(col)
}

/// Where the marker of a command goes next to `row`, and the radius of its corners.
fn place_marker(
    marker: config::Marker,
    first_row: bool,
    row: Bounds<Pixels>,
    padding: f32,
) -> Option<(Bounds<Pixels>, Pixels)> {
    let left = row.left() - px(padding.min(8.));
    match marker {
        config::Marker::Bar => {
            let bar = size(px(padding.min(3.)), row.size.height);
            Some((Bounds::new(point(left, row.top()), bar), px(0.)))
        }
        config::Marker::Dot if first_row => {
            let width = px(padding.min(6.));
            let top = row.top() + (row.size.height - width) / 2.;
            Some((
                Bounds::new(point(left, top), size(width, width)),
                width / 2.,
            ))
        }
        config::Marker::Dot | config::Marker::None => None,
    }
}

/// How long something took, in a few characters.
pub fn duration(ms: u64) -> String {
    let secs = ms / 1000;
    match secs {
        0 => format!("{ms}ms"),
        1..60 => format!("{secs}.{}s", ms % 1000 / 100),
        60..3600 => format!("{}m {:02}s", secs / 60, secs % 60),
        _ => format!("{}h {:02}m", secs / 3600, secs % 3600 / 60),
    }
}

pub fn shape_text(
    text: impl Into<SharedString>,
    style: &Style,
    color: Hsla,
    character_width: Option<Pixels>,
    font: &config::Font,
    window: &Window,
) -> ShapedLine {
    let text = text.into();
    let run = TextRun {
        len: text.len(),
        font: terminal_font(style, font),
        color,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    window
        .text_system()
        .shape_line(text, px(font.size), &[run], character_width)
}

/// Glyphs can be narrower than their cells, so text-based lines would leave gaps.
fn paint_decorations(style: &Style, color: Hsla, bounds: Bounds<Pixels>, window: &mut Window) {
    let mut line = |top: Pixels| {
        let origin = point(bounds.left(), top);
        window.paint_quad(fill(
            Bounds::new(origin, size(bounds.size.width, px(1.))),
            color,
        ));
    };
    if style.underline {
        line(bounds.bottom() - px(2.));
    }
    if style.strikeout {
        line(bounds.top() + (bounds.size.height * 0.56).round());
    }
}

fn paint_text(
    text: &ShapedLine,
    origin: Point<Pixels>,
    (col, row): (u16, u16),
    cell: Cell,
    window: &mut Window,
    cx: &mut App,
) {
    let position = point(
        origin.x + cell.width * col as f32,
        origin.y + cell.height * row as f32 + cell.text_offset,
    );
    // A glyph that fails to rasterize is left blank. The rest of the screen is still useful.
    let _ = text.paint(position, cell.height, TextAlign::Left, None, window, cx);
}

/// `liga` and `clig` can merge characters into one glyph, which moves the rest of the run out of its
/// cells. They stay off unless asked for by name. Fonts for code use `calt`, which keeps one glyph
/// for each character.
fn features(settings: &config::Font) -> FontFeatures {
    let defaults = [
        ("calt", settings.ligatures as u32),
        ("liga", 0),
        ("clig", 0),
    ];
    let asked = settings.features.iter().map(|tag| (tag.clone(), 1));
    let rest = defaults
        .into_iter()
        .filter(|(tag, _)| !settings.features.iter().any(|asked| asked == tag))
        .map(|(tag, value)| (tag.into(), value));
    FontFeatures(Arc::new(rest.chain(asked).collect()))
}

pub fn terminal_font(style: &Style, settings: &config::Font) -> Font {
    let family = match (style.bold, style.italic) {
        (false, false) => None,
        (true, false) => settings.bold_family.as_ref(),
        (false, true) => settings.italic_family.as_ref(),
        (true, true) => settings.bold_italic_family.as_ref(),
    };
    let mut font = font(family.unwrap_or(&settings.family).clone());
    if !settings.fallback.is_empty() {
        font.fallbacks = Some(FontFallbacks::from_fonts(settings.fallback.clone()));
    }
    font.features = features(settings);
    font.weight = FontWeight(if style.bold {
        settings.bold_weight
    } else {
        settings.weight
    });
    if style.italic {
        font = font.italic();
    }
    font
}

#[cfg(test)]
mod tests {
    use super::*;
    use mux_protocol::Run;

    fn run(col: u16, cols: u16, text: &str, kind: RunKind) -> Run {
        Run {
            col,
            cols,
            text: text.into(),
            kind,
            style: Style::default(),
        }
    }

    #[test]
    fn features_asked_for_win_over_the_defaults() {
        let tags = |ligatures, asked: &[&str]| {
            let settings = config::Font {
                ligatures,
                features: asked.iter().map(|tag| tag.to_string()).collect(),
                ..config::Font::default()
            };
            let features = features(&settings);
            let mut tags = features.tag_value_list().to_vec();
            tags.sort();
            tags
        };
        let expected = |tags: &[(&str, u32)]| -> Vec<(String, u32)> {
            tags.iter()
                .map(|(tag, on)| (tag.to_string(), *on))
                .collect()
        };
        assert_eq!(
            tags(false, &[]),
            expected(&[("calt", 0), ("clig", 0), ("liga", 0)])
        );
        assert_eq!(
            tags(true, &["zero"]),
            expected(&[("calt", 1), ("clig", 0), ("liga", 0), ("zero", 1)])
        );
        assert_eq!(
            tags(false, &["calt", "liga"]),
            expected(&[("calt", 1), ("clig", 0), ("liga", 1)])
        );
    }

    #[gpui::test]
    fn spacing_widens_cells_and_the_offset_only_moves_text(cx: &mut gpui::TestAppContext) {
        let cx = cx.add_empty_window();
        let mut measure = |letter_spacing, offset| {
            let font = config::Font {
                size: 4.,
                letter_spacing,
                offset,
                ..config::Font::default()
            };
            cx.update(|window, _| Cell::measure(&font, window))
        };
        let plain = measure(0., 0.);
        let changed = measure(2., -1.);
        assert_eq!(changed.width, plain.width + px(2.));
        assert_eq!(changed.height, plain.height);
        assert_eq!((plain.text_offset, changed.text_offset), (px(0.), px(-1.)));
        // The number of columns is the window's width divided by this.
        assert_eq!(measure(-5., 0.).width, px(1.));
    }

    #[test]
    fn each_style_has_its_own_font() {
        let mut settings = config::Font {
            family: "Mono".into(),
            weight: 300.,
            bold_weight: 600.,
            ..config::Font::default()
        };
        let look = |settings: &config::Font, bold, italic| {
            let style = Style {
                bold,
                italic,
                ..Style::default()
            };
            let font = terminal_font(&style, settings);
            (font.family.to_string(), font.weight.0)
        };
        let styles = [(false, false), (true, false), (false, true), (true, true)];
        let looks =
            |settings: &config::Font| styles.map(|(bold, italic)| look(settings, bold, italic));
        let expected = |families: [&str; 4]| {
            let [plain, bold, italic, both] = families.map(String::from);
            [(plain, 300.), (bold, 600.), (italic, 300.), (both, 600.)]
        };
        assert_eq!(looks(&settings), expected(["Mono"; 4]));
        settings.bold_family = Some("B".into());
        settings.italic_family = Some("I".into());
        settings.bold_italic_family = Some("BI".into());
        assert_eq!(looks(&settings), expected(["Mono", "B", "I", "BI"]));
    }

    #[test]
    fn text_keeps_columns_and_drops_blank_ends() {
        let line = |runs| Line {
            row: Row {
                runs,
                ..Row::default()
            },
            layout: None,
        };
        let grid = Grid {
            lines: vec![
                line(vec![
                    run(0, 2, "ab", RunKind::Narrow),
                    run(4, 2, "한", RunKind::Wide),
                    run(6, 3, "   ", RunKind::Narrow),
                ]),
                line(Vec::new()),
                line(vec![run(1, 1, "c", RunKind::Narrow)]),
                line(Vec::new()),
            ],
            ..Grid::default()
        };
        assert_eq!(grid.text(), "ab  한\n\n c");
    }

    #[test]
    fn cursor_finds_the_character_under_it() {
        let row = Row {
            runs: vec![
                run(0, 2, "ab", RunKind::Narrow),
                run(2, 4, "한글", RunKind::Wide),
                run(6, 1, "e\u{301}", RunKind::Cluster),
            ],
            ..Row::default()
        };
        let at = |col| character_at(&row, col).map(|c| (c.text, c.col, c.cols));
        assert_eq!(at(1), Some(("b".into(), 1, 1)));
        assert_eq!(at(4), Some(("글".into(), 4, 2)));
        assert_eq!(at(5), Some(("글".into(), 4, 2)));
        assert_eq!(at(6), Some(("e\u{301}".into(), 6, 1)));
        assert_eq!(at(7), None);
    }

    #[test]
    fn command_markers_stay_in_the_padding() {
        use config::Marker;
        let row = Bounds::new(point(px(12.), px(20.)), size(px(8.), px(16.)));
        let place = |marker, first_row, padding| place_marker(marker, first_row, row, padding);
        let at =
            |x, y, width, height| Bounds::new(point(px(x), px(y)), size(px(width), px(height)));
        for first_row in [true, false] {
            let bar = place(Marker::Bar, first_row, 12.);
            assert_eq!(bar, Some((at(4., 20., 3., 16.), px(0.))));
            assert_eq!(place(Marker::None, first_row, 12.), None);
        }
        let dot = place(Marker::Dot, true, 12.);
        assert_eq!(dot, Some((at(4., 25., 6., 6.), px(3.))));
        let dot = place(Marker::Dot, true, 4.);
        assert_eq!(dot, Some((at(8., 26., 4., 4.), px(2.))));
        assert_eq!(place(Marker::Dot, false, 12.), None);
    }

    #[test]
    fn command_ends_stay_clear_of_the_prompt() {
        let place = |text: &str, exit_code, first_row, cols| {
            let end = CommandEnd {
                exit_code,
                duration_ms: 2_790,
                first_row,
                number: 1,
            };
            let ask = place_ask(&line(text), end, cols);
            (place_end(&line(text), end, cols), ask)
        };
        let ask = |text, exit_code, first_row, cols| place(text, exit_code, first_row, cols).1;
        assert_eq!(ask("$ x", Some(101), true, 28), Some(4));
        assert_eq!(ask("$ x", Some(101), true, 27), None);
        assert_eq!(ask("$ x", Some(101), false, 80), None);
        assert_eq!(ask("$ x", Some(0), true, 80), None);
        assert_eq!(ask("$ x", None, true, 80), None);
        let place = |text, exit_code, first_row, cols| place(text, exit_code, first_row, cols).0;
        let failed = Some((9, "✗ 101 · 2.7s".into()));
        assert_eq!(place("$ x", Some(101), true, 21), failed);
        assert_eq!(
            place("$ make", Some(0), true, 18),
            Some((8, "✓ 0 · 2.7s".into()))
        );
        assert_eq!(place("$ make", Some(0), true, 17), None);
        assert_eq!(place("", Some(0), true, 5), None);
        assert_eq!(place("$ x", Some(0), false, 40), None);
        assert_eq!(place("$ x", None, true, 40), Some((36, "2.7s".into())));
        let times = [999, 1_000, 59_999, 60_000, 3_599_999, 3_660_000].map(duration);
        assert_eq!(
            times,
            ["999ms", "1.0s", "59.9s", "1m 00s", "59m 59s", "1h 01m"]
        );
    }

    #[test]
    fn preedit_columns_match_the_grid() {
        let columns = split_columns("ㅎ하ne\u{301}");
        let widths: Vec<_> = columns.iter().map(|(_, cols)| *cols).collect();
        assert_eq!(widths, [2, 2, 1, 1]);
    }

    fn screen(history: u32, offset: u32, rows: Vec<Row>) -> Frame {
        Frame {
            version: 1,
            cols: 12,
            rows: rows.len() as u16,
            changed: (0..).zip(rows).collect(),
            cursor: None,
            modes: Modes::default(),
            scroll: ScrollInfo { offset, history },
        }
    }

    fn line(text: &str) -> Row {
        Row {
            runs: vec![run(0, text.len() as u16, text, RunKind::Narrow)],
            ..Row::default()
        }
    }

    #[test]
    fn clicks_cover_characters_words_and_lines() {
        let mut grid = Grid::default();
        let mixed = Row {
            runs: vec![
                run(0, 4, "a (b", RunKind::Narrow),
                run(4, 4, "한글", RunKind::Wide),
                run(8, 1, ")", RunKind::Narrow),
            ],
            ..Row::default()
        };
        grid.apply(screen(5, 2, vec![line("x"), mixed]));
        let span = |x, unit| {
            let (start, end) = grid.span_at((x, 1.5), unit);
            assert_eq!((start.line, end.line), (4, 4));
            (start.col, end.col)
        };
        assert_eq!(span(0.4, Unit::Cell), (0, 0));
        assert_eq!(span(0.6, Unit::Cell), (1, 1));
        // The edge of a double-width character is never in its middle.
        assert_eq!(span(4.9, Unit::Cell), (4, 4));
        assert_eq!(span(5.1, Unit::Cell), (6, 6));
        assert_eq!(span(99., Unit::Cell), (12, 12));
        assert_eq!(span(7.5, Unit::Word), (3, 8));
        assert_eq!(span(2.5, Unit::Word), (2, 3));
        assert_eq!(span(10.5, Unit::Word), (10, 11));
        assert_eq!(span(3., Unit::Line), (0, 12));
    }

    #[test]
    fn clicks_follow_lines_that_the_terminal_wrapped() {
        let wrapped = |text: &str, wraps_at| Row {
            wraps_at: Some(wraps_at),
            ..line(text)
        };
        let wide = Row {
            runs: vec![run(0, 4, "한글", RunKind::Wide)],
            ..Row::default()
        };
        let mut grid = Grid::default();
        grid.apply(screen(
            5,
            0,
            vec![
                wrapped("see long-nam", 12),
                // The blank at its end is there because the next character is too wide.
                wrapped("e-and-more.", 11),
                wide,
                // Here the blank is part of the text.
                wrapped("one two", 12),
                line("three"),
            ],
        ));
        let span = |x, y, unit| {
            let (start, end) = grid.span_at((x, y), unit);
            ((start.line, start.col), (end.line, end.col))
        };
        for (x, y) in [(6., 0.5), (3., 1.5), (2.5, 2.5)] {
            assert_eq!(span(x, y, Unit::Word), ((5, 4), (7, 4)), "{x} {y}");
            assert_eq!(span(x, y, Unit::Line), ((5, 0), (7, 12)), "{x} {y}");
        }
        assert_eq!(span(5., 3.5, Unit::Word), ((8, 4), (8, 7)));
        assert_eq!(span(1., 4.5, Unit::Word), ((9, 0), (9, 5)));
        assert_eq!(span(1., 4.5, Unit::Line), ((8, 0), (9, 12)));
    }

    #[test]
    fn a_smooth_cursor_slides_from_where_it_is() {
        let start = Instant::now();
        let mut slide = None;
        let mut follow = |to, time| Slide::follow(&mut slide, to, start + time);
        assert_eq!(follow((2, 1), Duration::ZERO), (0., 0.));
        assert_eq!(follow((12, 1), SLIDE_TIME), (-10., 0.));
        let (left, _) = follow((12, 1), SLIDE_TIME * 3 / 2);
        assert!(-10. < left && left < 0., "{left}");
        // Another move in between goes on from there.
        let (turned, down) = follow((2, 2), SLIDE_TIME * 3 / 2);
        assert!((turned - (10. + left)).abs() < 0.001, "{turned}");
        assert_eq!(down, -1.);
        assert_eq!(follow((2, 2), SLIDE_TIME * 5 / 2), (0., 0.));
    }

    #[test]
    fn a_smooth_cursor_does_not_slide_when_the_text_scrolls() {
        let mut grid = Grid::default();
        grid.apply(screen(5, 0, vec![line("a"), line("b")]));
        Slide::follow(&mut grid.slide, (0, 0), Instant::now());
        grid.apply(screen(5, 0, vec![line("a"), line("c")]));
        assert!(grid.slide.is_some());
        grid.apply(screen(5, 1, vec![line("a"), line("c")]));
        assert!(grid.slide.is_none());
    }

    #[test]
    fn programs_overrule_the_setting_for_blinking() {
        let mut grid = Grid::default();
        assert!(!grid.blinks());
        let mut blinks = |setting, shape, blink| {
            let mut appearance = Appearance::clone(&grid.appearance);
            appearance.cursor.blink = setting;
            grid.set_appearance(Arc::new(appearance));
            grid.cursor = Some(Cursor {
                row: 0,
                col: 0,
                shape,
                blink,
            });
            grid.blinks()
        };
        assert!(blinks(true, CursorShape::Default, None));
        assert!(!blinks(false, CursorShape::Default, None));
        assert!(!blinks(true, CursorShape::Block, Some(false)));
        assert!(blinks(false, CursorShape::Block, Some(true)));
        assert!(!blinks(true, CursorShape::Hidden, None));
    }

    #[test]
    fn selection_lasts_until_its_text_changes() {
        let mut grid = Grid::default();
        grid.apply(screen(0, 0, vec![line("a"), line("b")]));
        let select = |grid: &mut Grid| {
            let span = grid.span_at((0., 1.), Unit::Line);
            grid.selection = Some(Selection {
                unit: Unit::Line,
                anchor: span,
                head: span,
            });
        };
        select(&mut grid);
        // The selected line moves up as output is added below it.
        grid.apply(screen(1, 0, vec![line("b"), line("c")]));
        assert!(grid.selection.is_some());
        grid.apply(screen(1, 0, vec![line("b"), line("d")]));
        assert!(grid.selection.is_some());
        grid.apply(screen(1, 0, vec![line("x"), line("d")]));
        assert!(grid.selection.is_none());

        select(&mut grid);
        let mut other = screen(1, 0, vec![line("x"), line("d")]);
        other.modes.alt_screen = true;
        grid.apply(other);
        assert!(grid.selection.is_none());
    }

    #[test]
    fn frames_update_only_their_rows() {
        let row = |text: &str| Row {
            runs: vec![run(0, text.len() as u16, text, RunKind::Narrow)],
            ..Row::default()
        };
        let frame = |rows, changed| Frame {
            version: 1,
            cols: 10,
            rows,
            changed,
            cursor: None,
            modes: Modes::default(),
            scroll: ScrollInfo::default(),
        };
        let mut grid = Grid::default();
        grid.apply(frame(2, vec![(0, row("a")), (1, row("b"))]));
        grid.apply(frame(2, vec![(1, row("c"))]));
        let rows: Vec<_> = grid.lines.iter().map(|line| line.row.clone()).collect();
        assert_eq!(rows, [row("a"), row("c")]);
        grid.apply(frame(1, vec![(0, row("d")), (5, row("x"))]));
        assert_eq!(grid.lines.len(), 1);
    }
}
