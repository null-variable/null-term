//! Several lines of text to change, with input methods.

use crate::{Copy, Paste, grid, theme, undo::History, utf16_len};
use gpui::{
    App, Bounds, ClipboardItem, ContentMask, Context, ElementInputHandler, EntityInputHandler,
    FocusHandle, Focusable, InteractiveElement, IntoElement, KeyDownEvent, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement, Pixels, Point, Render, Role,
    ScrollEvent, StatefulInteractiveElement, Styled, TextAlign, TextRun, UTF16Selection,
    UnderlineStyle, Window, WrappedLine, canvas, div, fill, point, px, rgb, size,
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
pub struct TextArea {
    focus: FocusHandle,
    /// What screen readers call it.
    name: &'static str,
    text: String,
    /// The byte in `text` that typing goes in front of.
    caret: usize,
    /// The other end of the selection, or the same as `caret`.
    anchor: usize,
    /// The mouse button went down in the text and is still down.
    dragging: bool,
    history: History,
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
            anchor: 0,
            dragging: false,
            history: History::default(),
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
        self.history = History::default();
        self.preedit = None;
        self.move_to(0, false, cx);
    }

    fn selection(&self) -> Range<usize> {
        self.caret.min(self.anchor)..self.caret.max(self.anchor)
    }

    fn move_to(&mut self, caret: usize, selects: bool, cx: &mut Context<Self>) {
        self.caret = caret;
        if !selects {
            self.anchor = caret;
        }
        self.follow = true;
        cx.notify();
    }

    /// Takes the place of the selection.
    fn insert(&mut self, text: &str, cx: &mut Context<Self>) {
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        let is_kept = |c: &char| !c.is_control() || matches!(c, '\n' | '\t');
        let text: String = text.chars().filter(is_kept).collect();
        self.replace(self.selection(), &text, cx);
    }

    fn replace(&mut self, range: Range<usize>, text: &str, cx: &mut Context<Self>) {
        self.history.record(&self.text, self.caret, &range, text);
        let caret = range.start + text.len();
        self.text.replace_range(range, text);
        self.move_to(caret, false, cx);
    }

    fn step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let state = if forward {
            self.history.redo(&self.text, self.caret)
        } else {
            self.history.undo(&self.text, self.caret)
        };
        if let Some((text, caret)) = state {
            self.text = text;
            self.move_to(caret, false, cx);
        }
    }

    fn previous(&self, by_word: bool) -> usize {
        let before = &self.text[..self.caret];
        if !by_word {
            let last = before.chars().next_back();
            return self.caret - last.map_or(0, char::len_utf8);
        }
        let word = before.trim_end_matches(|c: char| !c.is_alphanumeric());
        word.trim_end_matches(char::is_alphanumeric).len()
    }

    fn next(&self, by_word: bool) -> usize {
        let after = &self.text[self.caret..];
        if !by_word {
            return self.caret + after.chars().next().map_or(0, char::len_utf8);
        }
        let word = after.trim_start_matches(|c: char| !c.is_alphanumeric());
        self.text.len() - word.trim_start_matches(char::is_alphanumeric).len()
    }

    fn line_start(&self) -> usize {
        self.text[..self.caret].rfind('\n').map_or(0, |at| at + 1)
    }

    fn line_end(&self) -> usize {
        let rest = &self.text[self.caret..];
        self.caret + rest.find('\n').unwrap_or(rest.len())
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let mods = event.keystroke.modifiers;
        let by_word = mods.alt || mods.control;
        let command = mods.secondary(cx) && !mods.alt;
        let selected = self.selection();
        let previous = if mods.platform {
            self.line_start()
        } else {
            self.previous(by_word)
        };
        let next = if mods.platform {
            self.line_end()
        } else {
            self.next(by_word)
        };
        // Without a modifier, the arrows leave a selection at its ends.
        let leaves = !selected.is_empty() && !mods.modified();
        match event.keystroke.key.as_str() {
            "enter" if !mods.platform && !mods.control => self.insert("\n", cx),
            "left" if leaves => self.move_to(selected.start, false, cx),
            "right" if leaves => self.move_to(selected.end, false, cx),
            "left" => self.move_to(previous, mods.shift, cx),
            "right" => self.move_to(next, mods.shift, cx),
            "up" if mods.platform => self.move_to(0, mods.shift, cx),
            "down" if mods.platform => self.move_to(self.text.len(), mods.shift, cx),
            "up" if !by_word => self.move_rows(-1., mods.shift, window, cx),
            "down" if !by_word => self.move_rows(1., mods.shift, window, cx),
            "home" if mods.control => self.move_to(0, mods.shift, cx),
            "end" if mods.control => self.move_to(self.text.len(), mods.shift, cx),
            "home" => self.move_to(self.line_start(), mods.shift, cx),
            "end" => self.move_to(self.line_end(), mods.shift, cx),
            "backspace" | "delete" if !selected.is_empty() => self.replace(selected, "", cx),
            "backspace" => self.replace(previous..self.caret, "", cx),
            "delete" => self.replace(self.caret..next, "", cx),
            "a" if command => {
                self.anchor = 0;
                self.move_to(self.text.len(), true, cx);
            }
            "c" if command => {
                self.copy_selected(cx);
            }
            "x" if command => {
                if self.copy_selected(cx) {
                    self.replace(selected, "", cx);
                }
            }
            "v" if command => self.paste(cx),
            "z" if command => self.step(mods.shift, cx),
            "y" if command && !mods.platform => self.step(true, cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    /// Whether there was something to copy.
    fn copy_selected(&self, cx: &mut Context<Self>) -> bool {
        let text = &self.text[self.selection()];
        if text.is_empty() {
            return false;
        }
        cx.write_to_clipboard(ClipboardItem::new_string(text.to_owned()));
        true
    }

    fn move_rows(&mut self, rows: f32, selects: bool, window: &Window, cx: &mut Context<Self>) {
        // The text may have changed since the last frame.
        self.lay_out(window, cx);
        let from = self.position(self.caret);
        let to = point(from.x, from.y + LINE_HEIGHT * (rows + 0.5));
        self.move_to(self.index(to), selects, cx);
    }

    /// The place in the text that is closest to `at` in the window.
    fn index_in_window(
        &mut self,
        at: Point<Pixels>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> usize {
        self.lay_out(window, cx);
        let at = at - self.bounds.origin;
        self.index(point(at.x, at.y + self.scroll))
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
        let at = self.index_in_window(event.position, window, cx);
        match event.click_count {
            1 => {
                self.dragging = true;
                self.move_to(at, event.modifiers.shift, cx);
            }
            2 => {
                self.caret = at;
                self.anchor = self.previous(true);
                self.caret = self.anchor;
                self.move_to(self.next(true).max(at), true, cx);
            }
            _ => {
                self.caret = at;
                self.anchor = self.line_start();
                self.move_to(self.line_end(), true, cx);
            }
        }
    }

    fn on_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.dragging && event.dragging() && self.preedit.is_none() {
            let at = self.index_in_window(event.position, window, cx);
            self.move_to(at, true, cx);
        }
    }

    fn on_mouse_up(&mut self, _: &MouseUpEvent, _: &mut Window, _: &mut Context<Self>) {
        self.dragging = false;
    }

    fn on_scroll(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        // Painting keeps it within the text.
        self.scroll -= event.delta.pixel_delta(LINE_HEIGHT).y;
        cx.stop_propagation();
        cx.notify();
    }

    fn paste(&mut self, cx: &mut Context<Self>) {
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

    /// What the selection covers, from the start of the text.
    fn selected_parts(&self) -> Vec<Bounds<Pixels>> {
        let selected = self.selection();
        // Composing starts by removing what is selected.
        if selected.is_empty() || self.preedit.is_some() {
            return Vec::new();
        }
        let (from, to) = (self.position(selected.start), self.position(selected.end));
        let right = self.bounds.size.width;
        let part = |left: Pixels, top: Pixels, right: Pixels, bottom: Pixels| {
            Bounds::new(point(left, top), size(right - left, bottom - top))
        };
        if from.y == to.y {
            return vec![part(from.x, from.y, to.x, from.y + LINE_HEIGHT)];
        }
        let second = from.y + LINE_HEIGHT;
        vec![
            part(from.x, from.y, right, second),
            part(px(0.), second, right, to.y),
            part(px(0.), to.y, to.x, to.y + LINE_HEIGHT),
        ]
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

        let colors = &theme::appearance(cx).colors;
        let (cursor, selection) = (rgb(colors.cursor), rgb(colors.selection));
        let selected = self.selected_parts();
        let focused = self.focus.is_focused(window) && window.is_window_active();
        let mut origin = point(bounds.left(), bounds.top() - self.scroll);
        let caret = Bounds::new(origin + caret, size(CARET_WIDTH, LINE_HEIGHT));
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            for part in selected {
                let part = Bounds::new(origin + part.origin, part.size);
                window.paint_quad(fill(part, selection));
            }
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
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_scroll(cx.listener(Self::on_scroll))
            .on_action(cx.listener(|this, _: &Paste, _, cx| this.paste(cx)))
            .on_action(cx.listener(|this, _: &Copy, _, cx| {
                if !this.copy_selected(cx) {
                    cx.propagate();
                }
            }))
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
        cx.notify();
        if !text.is_empty() {
            self.insert(text, cx);
        }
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
        if self.preedit.is_some() {
            self.replace(self.selection(), "", cx);
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Entity, Modifiers, TestAppContext, VisualTestContext};

    fn open<'a>(
        text: &str,
        cx: &'a mut TestAppContext,
    ) -> (Entity<TextArea>, &'a mut VisualTestContext) {
        cx.update(crate::init);
        let (area, cx) = cx.add_window_view(|_, cx| TextArea::new("Text", cx));
        cx.update(|window, cx| {
            window.activate_window();
            window.focus(&area.focus_handle(cx), cx);
            area.update(cx, |area, cx| area.set_text(text.into(), cx));
        });
        cx.run_until_parked();
        (area, cx)
    }

    fn text(area: &Entity<TextArea>, cx: &mut VisualTestContext) -> String {
        area.read_with(cx, |area, _| area.text.clone())
    }

    #[gpui::test]
    fn typing_replaces_what_the_keys_select(cx: &mut TestAppContext) {
        let (area, cx) = open("one two\n한글 name\nend", cx);
        for (keys, typed, expected) in [
            ("down", "-", "one two\n-한글 name\nend"),
            ("end", "!", "one two\n-한글 name!\nend"),
            ("shift-home backspace", "", "one two\n\nend"),
            ("shift-up", "x", "x\nend"),
            ("alt-right", "1", "x\nend1"),
            ("alt-backspace", "", "x\n"),
            ("secondary-a", "new", "new"),
            ("enter", "b", "new\nb"),
            ("secondary-a left", "a", "anew\nb"),
            ("secondary-a right", "c", "anew\nbc"),
        ] {
            cx.simulate_keystrokes(keys);
            cx.simulate_input(typed);
            assert_eq!(text(&area, cx), expected, "{keys}");
        }
    }

    #[gpui::test]
    fn several_lines_are_cut_and_pasted(cx: &mut TestAppContext) {
        let (area, cx) = open("one\ntwo\nthree", cx);
        cx.simulate_keystrokes("shift-down shift-end secondary-c");
        let copied = cx.read_from_clipboard().and_then(|item| item.text());
        assert_eq!(copied.as_deref(), Some("one\ntwo"));
        assert_eq!(text(&area, cx), "one\ntwo\nthree");
        cx.simulate_keystrokes("secondary-x");
        assert_eq!(text(&area, cx), "\nthree");
        cx.simulate_keystrokes("secondary-v secondary-v");
        assert_eq!(text(&area, cx), "one\ntwoone\ntwo\nthree");
    }

    #[gpui::test]
    fn changes_are_taken_back(cx: &mut TestAppContext) {
        let (area, cx) = open("one\ntwo", cx);
        for (keys, typed, expected) in [
            ("secondary-z", "", "one\ntwo"),
            ("secondary-a", "x", "x"),
            ("enter", "y", "x\ny"),
            ("secondary-z", "", "x"),
            ("secondary-z", "", "one\ntwo"),
            ("secondary-shift-z secondary-shift-z", "", "x\ny"),
        ] {
            cx.simulate_keystrokes(keys);
            cx.simulate_input(typed);
            assert_eq!(text(&area, cx), expected, "{keys}");
        }
    }

    #[gpui::test]
    fn the_mouse_selects(cx: &mut TestAppContext) {
        let (area, cx) = open("abc\nde fg", cx);
        let at = |index: usize, cx: &mut VisualTestContext| {
            area.read_with(cx, |area, _| {
                area.bounds.origin + area.position(index) + point(px(1.), LINE_HEIGHT / 2.)
            })
        };
        let selection = |cx: &mut VisualTestContext| area.read_with(cx, |area, _| area.selection());
        let (first, second) = (at(1, cx), at(5, cx));
        cx.simulate_mouse_down(first, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_move(second, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_up(second, MouseButton::Left, Modifiers::none());
        assert_eq!(selection(cx), 1..5);
        cx.simulate_mouse_move(first, None, Modifiers::none());
        assert_eq!(selection(cx), 1..5);
        for (click_count, expected) in [(2, 4..6), (3, 4..9), (1, 5..5)] {
            cx.simulate_event(MouseDownEvent {
                button: MouseButton::Left,
                position: second,
                modifiers: Modifiers::none(),
                click_count,
                first_mouse: false,
            });
            assert_eq!(selection(cx), expected, "{click_count} clicks");
        }
    }

    #[gpui::test]
    fn composing_replaces_the_selection(cx: &mut TestAppContext) {
        let (area, cx) = open("a\nb", cx);
        cx.simulate_keystrokes("shift-down");
        cx.update(|window, cx| {
            area.update(cx, |area, cx| {
                area.replace_and_mark_text_in_range(None, "하", None, window, cx);
                assert_eq!((&*area.text, area.caret), ("b", 0));
                area.replace_text_in_range(None, "한", window, cx);
                assert_eq!((&*area.text, area.caret), ("한b", 3));
            });
        });
    }
}
