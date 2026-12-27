//! Several lines of text to change, with input methods.

use crate::{Paste, grid, theme, utf16_len};
use gpui::{
    App, Bounds, ContentMask, Context, ElementInputHandler, EntityInputHandler, FocusHandle,
    Focusable, InteractiveElement, IntoElement, KeyDownEvent, MouseButton, MouseDownEvent,
    ParentElement, Pixels, Point, Render, Role, ScrollEvent, StatefulInteractiveElement, Styled,
    TextAlign, TextRun, UTF16Selection, UnderlineStyle, Window, WrappedLine, canvas, div, fill,
    point, px, rgb, size,
};
use mux_protocol::Style;
use std::ops::Range;

/// In pixels.
const FONT_SIZE: f32 = 12.;
const LINE_HEIGHT: Pixels = px(18.);
const CARET_WIDTH: Pixels = px(2.);
/// It grows with its text up to this, and scrolls from there.
const MAX_LINES: usize = 9;

/// As wide as its parent. Keys that do not edit go on to the parent.
// shortcut: there is no selection and no undo. They need a real text editor.
pub struct TextArea {
    focus: FocusHandle,
    /// What screen readers call it.
    name: &'static str,
    text: String,
    /// The byte in `text` that typing goes in front of.
    caret: usize,
    preedit: Option<String>,
    /// As last laid out, with the preedit in it.
    lines: Vec<WrappedLine>,
    /// Where it was last painted.
    bounds: Bounds<Pixels>,
    /// How much of the text is above the top.
    scroll: Pixels,
    /// The caret moved, and has to come into view.
    follow: bool,
}

impl TextArea {
    pub fn new(name: &'static str, cx: &mut Context<Self>) -> Self {
        Self {
            focus: cx.focus_handle(),
            name,
            text: String::new(),
            caret: 0,
            preedit: None,
            lines: Vec::new(),
            bounds: Bounds::default(),
            scroll: px(0.),
            follow: false,
        }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// Shows the start of the text.
    pub fn set_text(&mut self, text: String, cx: &mut Context<Self>) {
        self.text = text;
        self.preedit = None;
        self.move_to(0, cx);
    }

    fn move_to(&mut self, caret: usize, cx: &mut Context<Self>) {
        self.caret = caret;
        self.follow = true;
        cx.notify();
    }

    fn insert(&mut self, text: &str, cx: &mut Context<Self>) {
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        let is_kept = |c: &char| !c.is_control() || matches!(c, '\n' | '\t');
        let text: String = text.chars().filter(is_kept).collect();
        self.text.insert_str(self.caret, &text);
        self.move_to(self.caret + text.len(), cx);
    }

    fn previous(&self) -> usize {
        let last = self.text[..self.caret].chars().next_back();
        self.caret - last.map_or(0, char::len_utf8)
    }

    fn next(&self) -> usize {
        let first = self.text[self.caret..].chars().next();
        self.caret + first.map_or(0, char::len_utf8)
    }

    fn line_start(&self) -> usize {
        self.text[..self.caret].rfind('\n').map_or(0, |at| at + 1)
    }

    fn line_end(&self) -> usize {
        let rest = &self.text[self.caret..];
        self.caret + rest.find('\n').unwrap_or(rest.len())
    }

    fn remove(&mut self, range: Range<usize>, cx: &mut Context<Self>) {
        let start = range.start;
        self.text.replace_range(range, "");
        self.move_to(start, cx);
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let mods = event.keystroke.modifiers;
        let command = mods.platform || mods.control;
        match event.keystroke.key.as_str() {
            "enter" if !command => self.insert("\n", cx),
            "backspace" if command => self.remove(self.line_start()..self.caret, cx),
            "backspace" => self.remove(self.previous()..self.caret, cx),
            "delete" => self.remove(self.caret..self.next(), cx),
            "left" if !command => self.move_to(self.previous(), cx),
            "right" if !command => self.move_to(self.next(), cx),
            "home" => self.move_to(self.line_start(), cx),
            "end" => self.move_to(self.line_end(), cx),
            "up" if !command => self.move_rows(-1., window, cx),
            "down" if !command => self.move_rows(1., window, cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    fn move_rows(&mut self, rows: f32, window: &Window, cx: &mut Context<Self>) {
        // The text may have changed since the last frame.
        self.lay_out(window, cx);
        let from = self.position(self.caret);
        let to = point(from.x, from.y + LINE_HEIGHT * (rows + 0.5));
        self.move_to(self.index(to), cx);
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The input method knows only what it is composing.
        if self.preedit.is_some() {
            return;
        }
        self.lay_out(window, cx);
        let at = event.position - self.bounds.origin;
        self.move_to(self.index(point(at.x, at.y + self.scroll)), cx);
    }

    fn on_scroll(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        // Painting keeps it within the text.
        self.scroll -= event.delta.pixel_delta(LINE_HEIGHT).y;
        cx.stop_propagation();
        cx.notify();
    }

    fn paste(&mut self, _: &Paste, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            self.insert(&text, cx);
        }
    }

    /// Where the byte is, from the start of the text.
    fn position(&self, index: usize) -> Point<Pixels> {
        let (mut start, mut top) = (0, px(0.));
        for line in &self.lines {
            if index <= start + line.len() {
                let at = line.position_for_index(index - start, LINE_HEIGHT);
                let at = at.unwrap_or_default();
                return point(at.x, top + at.y);
            }
            start += line.len() + 1;
            top += line.size(LINE_HEIGHT).height;
        }
        Point::default()
    }

    /// The opposite of `position`, for the closest character.
    fn index(&self, at: Point<Pixels>) -> usize {
        if at.y < px(0.) {
            return 0;
        }
        let (mut start, mut top) = (0, px(0.));
        for line in &self.lines {
            let height = line.size(LINE_HEIGHT).height;
            if at.y < top + height {
                let at = point(at.x, at.y - top);
                let (Ok(index) | Err(index)) = line.closest_index_for_position(at, LINE_HEIGHT);
                return start + index;
            }
            start += line.len() + 1;
            top += height;
        }
        self.text.len()
    }

    fn lay_out(&mut self, window: &Window, cx: &App) {
        let appearance = theme::appearance(cx);
        let color = rgb(appearance.colors.foreground).into();
        let preedit = self.preedit.as_deref().unwrap_or_default();
        let (before, after) = self.text.split_at(self.caret);
        let run = |text: &str, underline| TextRun {
            len: text.len(),
            font: grid::terminal_font(&Style::default(), &appearance.font),
            color,
            background_color: None,
            underline,
            strikethrough: None,
        };
        let composing = UnderlineStyle {
            thickness: px(1.),
            color: Some(color),
            wavy: false,
        };
        let runs = [
            run(before, None),
            run(preedit, Some(composing)),
            run(after, None),
        ];
        let text = format!("{before}{preedit}{after}");
        let width = (self.bounds.size.width - CARET_WIDTH).max(px(1.));
        let lines =
            window
                .text_system()
                .shape_text(text.into(), px(FONT_SIZE), &runs, Some(width), None);
        self.lines = lines.unwrap_or_default().into_iter().collect();
    }

    fn paint(&mut self, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
        self.bounds = bounds;
        self.lay_out(window, cx);
        let caret = self.position(self.caret + self.preedit.as_ref().map_or(0, String::len));
        let height = bounds.size.height;
        if std::mem::take(&mut self.follow) {
            let lowest = caret.y + LINE_HEIGHT - height;
            self.scroll = self.scroll.max(lowest).min(caret.y);
        }
        let heights = self.lines.iter().map(|line| line.size(LINE_HEIGHT).height);
        let total = heights.fold(px(0.), |total, height| total + height);
        self.scroll = self.scroll.min(total - height).max(px(0.));

        let cursor = rgb(theme::appearance(cx).colors.cursor);
        let focused = self.focus.is_focused(window) && window.is_window_active();
        let mut origin = point(bounds.left(), bounds.top() - self.scroll);
        let caret = Bounds::new(origin + caret, size(CARET_WIDTH, LINE_HEIGHT));
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            for line in &self.lines {
                let height = line.size(LINE_HEIGHT).height;
                if origin.y < bounds.bottom() && origin.y + height > bounds.top() {
                    // As in the grid, a glyph that fails to rasterize is left blank.
                    let _ = line.paint(origin, LINE_HEIGHT, TextAlign::Left, None, window, cx);
                }
                origin.y += height;
            }
            if focused {
                window.paint_quad(fill(caret, cursor));
            }
        });
    }
}

impl Focusable for TextArea {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for TextArea {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let painted = cx.entity();
        let text = canvas(
            |_, _, _| {},
            move |bounds, _, window, cx| {
                let focus = painted.read(cx).focus.clone();
                let handler = ElementInputHandler::new(bounds, painted.clone());
                window.handle_input(&focus, handler, cx);
                painted.update(cx, |this, cx| this.paint(bounds, window, cx));
            },
        );
        let lines = self.text.split('\n').count().min(MAX_LINES);
        div()
            .id("text-area")
            .role(Role::MultilineTextInput)
            .aria_label(self.name)
            .aria_value(self.text.clone())
            .w_full()
            .h(LINE_HEIGHT * lines as f32)
            .cursor_text()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key_down))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_scroll(cx.listener(Self::on_scroll))
            .on_action(cx.listener(Self::paste))
            .child(text.size_full())
    }
}

/// Like the terminal, shows the input method only what it is composing.
impl EntityInputHandler for TextArea {
    fn text_for_range(
        &mut self,
        _: Range<usize>,
        _: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        None
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let end = self.preedit.as_deref().map_or(0, utf16_len);
        Some(UTF16Selection {
            range: end..end,
            reversed: false,
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.preedit.as_deref().map(|text| 0..utf16_len(text))
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.preedit = None;
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.preedit = None;
        self.insert(text, cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        _: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.preedit = (!text.is_empty()).then(|| text.to_owned());
        self.follow = true;
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        _: Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let end = self.caret + self.preedit.as_ref().map_or(0, String::len);
        let at = self.position(end) + self.bounds.origin;
        let at = point(at.x, at.y - self.scroll);
        Some(Bounds::new(at, size(CARET_WIDTH, LINE_HEIGHT)))
    }

    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}
