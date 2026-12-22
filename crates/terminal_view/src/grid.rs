//! The client's copy of the screen and how it is drawn.

use crate::theme;
use gpui::{
    App, BorderStyle, Bounds, Font, FontFeatures, Hsla, Pixels, Point, ShapedLine, SharedString,
    TextAlign, TextRun, Window, fill, font, outline, point, px, size,
};
use mux_protocol::{
    Cursor, CursorShape, Frame, FrameVersion, Modes, Row, RunKind, ScrollInfo, Style,
};
use std::rc::Rc;
use unicode_width::UnicodeWidthChar;

const FONT_FAMILY: &str = if cfg!(target_os = "macos") {
    "Menlo"
} else if cfg!(windows) {
    "Consolas"
} else {
    "DejaVu Sans Mono"
};
const FONT_SIZE: Pixels = px(13.);
const LINE_HEIGHT: Pixels = px(16.);

#[derive(Clone, Copy)]
pub struct Cell {
    pub width: Pixels,
    pub height: Pixels,
}

impl Cell {
    pub fn measure(window: &Window) -> Self {
        let text = window.text_system();
        let id = text.resolve_font(&terminal_font(&Style::default()));
        Self {
            width: text.em_advance(id, FONT_SIZE).unwrap_or(FONT_SIZE * 0.6),
            height: LINE_HEIGHT,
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

#[derive(Default)]
pub struct Grid {
    pub version: FrameVersion,
    pub cursor: Option<Cursor>,
    pub modes: Modes,
    pub scroll: ScrollInfo,
    cols: u16,
    lines: Vec<Line>,
}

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
    pub fn apply(&mut self, frame: Frame) {
        self.version = frame.version;
        self.cursor = frame.cursor;
        self.modes = frame.modes;
        self.scroll = frame.scroll;
        self.cols = frame.cols;
        self.lines.resize(frame.rows as usize, Line::default());
        for (index, row) in frame.changed {
            if let Some(line) = self.lines.get_mut(index as usize)
                && line.row != row
            {
                *line = Line { row, layout: None };
            }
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
        let scale = window.scale_factor();
        let layouts: Vec<_> = self
            .lines
            .iter_mut()
            .map(|line| {
                line.layout
                    .get_or_insert_with(|| Rc::new(shape_row(&line.row, cell, window)))
                    .clone()
            })
            .collect();
        for (row, layout) in layouts.iter().enumerate() {
            for (col, cols, color) in &layout.backgrounds {
                let bounds = cell.bounds(origin, (*col, row as u16), *cols, scale);
                window.paint_quad(fill(bounds, *color));
            }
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
        let Some(cursor) = self.cursor else { return };
        match preedit {
            Some(text) => self.paint_preedit(text, cursor, origin, cell, window, cx),
            None => self.paint_cursor(cursor, origin, cell, focused, window, cx),
        }
    }

    fn paint_cursor(
        &self,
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
        let bounds = cell.bounds(origin, (col, cursor.row), cols, window.scale_factor());
        let color = theme::cursor();
        let shape = match cursor.shape {
            CursorShape::Hidden => return,
            _ if !focused => CursorShape::HollowBlock,
            shape => shape,
        };
        match shape {
            CursorShape::Block => {
                window.paint_quad(fill(bounds, color));
                if let Some(under) = under.filter(|under| !under.style.hidden) {
                    let width = cell.width * cols as f32;
                    let text = shape_text(
                        under.text,
                        &under.style,
                        theme::background(),
                        Some(width),
                        window,
                    );
                    paint_text(&text, origin, (col, cursor.row), cell, window, cx);
                    paint_decorations(&under.style, theme::background(), bounds, window);
                }
            }
            CursorShape::Beam => {
                let bar = Bounds::new(bounds.origin, size(px(2.), bounds.size.height));
                window.paint_quad(fill(bar, color));
            }
            CursorShape::Underline => {
                let top = point(bounds.left(), bounds.bottom() - px(2.));
                let line = Bounds::new(top, size(bounds.size.width, px(2.)));
                window.paint_quad(fill(line, color));
            }
            CursorShape::HollowBlock | CursorShape::Hidden => {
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
        let characters = split_columns(text);
        let width = characters.iter().map(|(_, cols)| cols).sum();
        let mut col = cursor.col.min(self.cols.saturating_sub(width));
        let bounds = cell.bounds(origin, (col, cursor.row), width, window.scale_factor());
        window.paint_quad(fill(bounds, theme::background()));
        let style = Style {
            underline: true,
            ..Style::default()
        };
        paint_decorations(&style, theme::foreground(), bounds, window);
        for (text, cols) in characters {
            let width = cell.width * cols as f32;
            let text = shape_text(text, &style, theme::foreground(), Some(width), window);
            paint_text(&text, origin, (col, cursor.row), cell, window, cx);
            col += cols;
        }
        let end = cell.bounds(origin, (col, cursor.row), 1, window.scale_factor());
        let bar = Bounds::new(end.origin, size(px(2.), end.size.height));
        window.paint_quad(fill(bar, theme::cursor()));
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

fn shape_row(row: &Row, cell: Cell, window: &Window) -> LineLayout {
    let mut layout = LineLayout {
        backgrounds: Vec::new(),
        texts: Vec::new(),
        decorations: Vec::new(),
    };
    for run in &row.runs {
        let (color, background) = theme::colors(&run.style);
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
        let text = shape_text(run.text.clone(), &run.style, color, Some(width), window);
        layout.texts.push((run.col, text));
    }
    layout
}

fn shape_text(
    text: impl Into<SharedString>,
    style: &Style,
    color: Hsla,
    character_width: Option<Pixels>,
    window: &Window,
) -> ShapedLine {
    let text = text.into();
    let run = TextRun {
        len: text.len(),
        font: terminal_font(style),
        color,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    window
        .text_system()
        .shape_line(text, FONT_SIZE, &[run], character_width)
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
        line(bounds.top() + px(9.));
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
        origin.y + cell.height * row as f32,
    );
    // A glyph that fails to rasterize is left blank. The rest of the screen is still useful.
    let _ = text.paint(position, cell.height, TextAlign::Left, None, window, cx);
}

/// Ligatures would merge glyphs that have to stay in their own cells.
fn terminal_font(style: &Style) -> Font {
    let mut font = font(FONT_FAMILY);
    font.features = FontFeatures::disable_ligatures();
    if style.bold {
        font = font.bold();
    }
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
    fn cursor_finds_the_character_under_it() {
        let row = Row {
            runs: vec![
                run(0, 2, "ab", RunKind::Narrow),
                run(2, 4, "한글", RunKind::Wide),
                run(6, 1, "e\u{301}", RunKind::Cluster),
            ],
        };
        let at = |col| character_at(&row, col).map(|c| (c.text, c.col, c.cols));
        assert_eq!(at(1), Some(("b".into(), 1, 1)));
        assert_eq!(at(4), Some(("글".into(), 4, 2)));
        assert_eq!(at(5), Some(("글".into(), 4, 2)));
        assert_eq!(at(6), Some(("e\u{301}".into(), 6, 1)));
        assert_eq!(at(7), None);
    }

    #[test]
    fn preedit_columns_match_the_grid() {
        let columns = split_columns("ㅎ하ne\u{301}");
        let widths: Vec<_> = columns.iter().map(|(_, cols)| *cols).collect();
        assert_eq!(widths, [2, 2, 1, 1]);
    }

    #[test]
    fn frames_update_only_their_rows() {
        let row = |text: &str| Row {
            runs: vec![run(0, text.len() as u16, text, RunKind::Narrow)],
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
