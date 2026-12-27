//! A line of text to type into, with input methods.

use crate::{Copy, Paste, grid, theme, undo::History, utf16_len};
use gpui::{
    App, Bounds, ClipboardItem, ContentMask, Context, ElementInputHandler, EntityInputHandler,
    EventEmitter, FocusHandle, Focusable, InteractiveElement, IntoElement, KeyDownEvent,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement, Pixels, Point,
    Render, Role, ShapedLine, StatefulInteractiveElement, Styled, TextAlign, UTF16Selection,
    Window, canvas, div, fill, point, px, rgb, size,
};
use mux_protocol::Style;
use std::ops::Range;

/// The text is different now.
pub struct TextChanged;

/// In pixels.
const FONT_SIZE: f32 = 13.;
const CARET_WIDTH: Pixels = px(2.);
const DOT: &str = "•";

/// Fills its parent. Keys that do not edit go on to the parent.
pub struct TextInput {
    focus: FocusHandle,
    text: String,
    /// Shown while there is no text.
    placeholder: &'static str,
    /// Shows dots in place of the text.
    masked: bool,
    preedit: Option<String>,
    /// The byte in `text` that typing goes in front of.
    caret: usize,
    /// The other end of the selection, which is empty if this is `caret`.
    anchor: usize,
    /// The mouse button went down here and is still held.
    dragging: bool,
    /// Empty for a password.
    history: History,
    /// How much of the start is out of view.
    scroll: Pixels,
    /// The text as last painted and where it starts, until it changes.
    line: Option<(ShapedLine, Pixels)>,
    /// Where the caret was last painted.
    caret_bounds: Option<Bounds<Pixels>>,
}

impl EventEmitter<TextChanged> for TextInput {}

impl TextInput {
    pub fn new(placeholder: &'static str, cx: &mut Context<Self>) -> Self {
        Self {
            focus: cx.focus_handle(),
            text: String::new(),
            placeholder,
            masked: false,
            preedit: None,
            caret: 0,
            anchor: 0,
            dragging: false,
            history: History::default(),
            scroll: px(0.),
            line: None,
            caret_bounds: None,
        }
    }

    /// For passwords.
    pub fn masked(mut self) -> Self {
        self.masked = true;
        self
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// Leaves the caret at the end.
    pub fn set_text(&mut self, text: String, cx: &mut Context<Self>) {
        self.caret = text.len();
        self.anchor = self.caret;
        self.text = text;
        self.history = History::default();
        self.changed(cx);
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        self.line = None;
        cx.emit(TextChanged);
        cx.notify();
    }

    fn selection(&self) -> Range<usize> {
        self.caret.min(self.anchor)..self.caret.max(self.anchor)
    }

    /// Takes the place of the selection.
    fn insert(&mut self, text: &str, cx: &mut Context<Self>) {
        let text: String = text.chars().filter(|c| !c.is_control()).collect();
        self.replace(self.selection(), &text, cx);
    }

    fn replace(&mut self, range: Range<usize>, text: &str, cx: &mut Context<Self>) {
        if !self.masked {
            self.history.record(&self.text, self.caret, &range, text);
        }
        self.caret = range.start + text.len();
        self.anchor = self.caret;
        if !range.is_empty() || !text.is_empty() {
            self.text.replace_range(range, text);
            self.changed(cx);
        }
    }

    fn step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let state = if forward {
            self.history.redo(&self.text, self.caret)
        } else {
            self.history.undo(&self.text, self.caret)
        };
        if let Some((text, caret)) = state {
            self.text = text;
            self.caret = caret;
            self.anchor = caret;
            self.changed(cx);
        }
    }

    fn move_to(&mut self, caret: usize, selects: bool, cx: &mut Context<Self>) {
        self.caret = caret;
        if !selects {
            self.anchor = caret;
        }
        cx.notify();
    }

    fn previous(&self, by_word: bool) -> usize {
        let before = &self.text[..self.caret];
        if !by_word {
            let last = before.chars().next_back();
            return self.caret - last.map_or(0, char::len_utf8);
        }
        // Nobody should learn where the words of a password are.
        if self.masked {
            return 0;
        }
        let word = before.trim_end_matches(|c: char| !c.is_alphanumeric());
        word.trim_end_matches(char::is_alphanumeric).len()
    }

    fn next(&self, by_word: bool) -> usize {
        let after = &self.text[self.caret..];
        if !by_word {
            return self.caret + after.chars().next().map_or(0, char::len_utf8);
        }
        if self.masked {
            return self.text.len();
        }
        let word = after.trim_start_matches(|c: char| !c.is_alphanumeric());
        self.text.len() - word.trim_start_matches(char::is_alphanumeric).len()
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let mods = event.keystroke.modifiers;
        let by_word = mods.alt || mods.control;
        let command = mods.secondary(cx) && !mods.alt;
        let selected = self.selection();
        let previous = if mods.platform {
            0
        } else {
            self.previous(by_word)
        };
        let next = if mods.platform {
            self.text.len()
        } else {
            self.next(by_word)
        };
        // Without a modifier, the arrows leave a selection at its ends.
        let leaves = !selected.is_empty() && !mods.modified();
        match event.keystroke.key.as_str() {
            "left" if leaves => self.move_to(selected.start, false, cx),
            "right" if leaves => self.move_to(selected.end, false, cx),
            "left" => self.move_to(previous, mods.shift, cx),
            "right" => self.move_to(next, mods.shift, cx),
            "home" => self.move_to(0, mods.shift, cx),
            "end" => self.move_to(self.text.len(), mods.shift, cx),
            "backspace" | "delete" if !selected.is_empty() => self.replace(selected, "", cx),
            "backspace" => self.replace(previous..self.caret, "", cx),
            "delete" => self.replace(self.caret..next, "", cx),
            "a" if command => self.select_all(cx),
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

    fn select_all(&mut self, cx: &mut Context<Self>) {
        self.anchor = 0;
        self.move_to(self.text.len(), true, cx);
    }

    /// Whether there was something to copy. A password stays here.
    fn copy_selected(&self, cx: &mut Context<Self>) -> bool {
        let text = &self.text[self.selection()];
        if text.is_empty() || self.masked {
            return false;
        }
        cx.write_to_clipboard(ClipboardItem::new_string(text.to_owned()));
        true
    }

    fn paste(&mut self, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            self.insert(&text, cx);
        }
    }

    /// The place in the text that is closest to `x` in the window.
    fn index(&self, x: Pixels) -> usize {
        let Some((line, start)) = &self.line else {
            return self.caret;
        };
        let shown = line.closest_index_for_x(x - *start);
        if !self.masked {
            return shown.min(self.text.len());
        }
        let mut starts = self.text.char_indices().map(|(at, _)| at);
        starts.nth(shown / DOT.len()).unwrap_or(self.text.len())
    }

    fn on_mouse_down(&mut self, event: &MouseDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        // The input method knows only what it is composing.
        if self.preedit.is_some() {
            return;
        }
        let at = self.index(event.position.x);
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
            _ => self.select_all(cx),
        }
    }

    fn on_mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.dragging && event.dragging() && self.preedit.is_none() {
            self.move_to(self.index(event.position.x), true, cx);
        }
    }

    fn on_mouse_up(&mut self, _: &MouseUpEvent, _: &mut Window, _: &mut Context<Self>) {
        self.dragging = false;
    }

    fn paint(&mut self, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
        let focused = self.focus.is_focused(window) && window.is_window_active();
        let preedit = self.preedit.as_deref().unwrap_or_default();
        let empty = self.text.is_empty() && preedit.is_empty();
        let appearance = theme::appearance(cx);
        let colors = &appearance.colors;
        // It keeps its size, whatever the terminal's font size is.
        let font = config::Font {
            size: FONT_SIZE,
            ..appearance.font.clone()
        };
        let shown = |text: &str| match self.masked {
            true => DOT.repeat(text.chars().count()),
            false => text.to_owned(),
        };
        let (before, after) = self.text.split_at(self.caret);
        let (before, composing) = (shown(before), shown(preedit));
        let middle = before.len();
        let end = middle + composing.len();
        let anchor = shown(&self.text[..self.anchor]).len();
        let (text, color) = if empty {
            (self.placeholder.to_owned(), colors.muted)
        } else {
            (before + &composing + &shown(after), colors.foreground)
        };
        let color = rgb(color).into();
        let line = grid::shape_text(text, &Style::default(), color, None, &font, window);
        let total = if empty { px(0.) } else { line.width };
        let caret = line.x_for_index(end);
        // The caret stays in view, and no room is left behind a long text.
        let width = bounds.size.width;
        self.scroll = (self.scroll.max(caret + CARET_WIDTH - width))
            .min(caret)
            .min((total + CARET_WIDTH - width).max(px(0.)));
        let start = bounds.left() - self.scroll;
        let height = bounds.size.height;
        let part = |from: usize, to: usize, top: Pixels, height: Pixels| {
            let (from, to) = (line.x_for_index(from), line.x_for_index(to));
            Bounds::new(point(start + from, top), size(to - from, height))
        };
        let caret = Bounds::new(
            point(start + caret, bounds.top()),
            size(CARET_WIDTH, height),
        );
        self.caret_bounds = Some(caret);
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            // Composing starts by removing what is selected.
            if anchor != middle && composing.is_empty() {
                let (from, to) = (anchor.min(middle), anchor.max(middle));
                let selected = part(from, to, bounds.top(), height);
                window.paint_quad(fill(selected, rgb(colors.selection)));
            }
            // As in the grid, a glyph that fails to rasterize is left blank.
            let origin = point(start, bounds.top());
            let _ = line.paint(origin, height, TextAlign::Left, None, window, cx);
            let underline = part(middle, end, bounds.bottom() - px(1.), px(1.));
            window.paint_quad(fill(underline, rgb(colors.foreground)));
            if focused {
                window.paint_quad(fill(caret, rgb(colors.cursor)));
            }
        });
        // The placeholder has no place for the caret.
        self.line = (!empty).then_some((line, start));
    }
}

impl Focusable for TextInput {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for TextInput {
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
        // A password is never told, only how long it is.
        let (role, value) = if self.masked {
            (Role::PasswordInput, DOT.repeat(self.text.chars().count()))
        } else {
            (Role::TextInput, self.text.clone())
        };
        div()
            .id("text-input")
            .role(role)
            .aria_value(value)
            .aria_placeholder(self.placeholder)
            .size_full()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key_down))
            .cursor_text()
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_action(cx.listener(|this, _: &Paste, _, cx| this.paste(cx)))
            .on_action(cx.listener(|this, _: &Copy, _, cx| {
                // The terminal around the find bar may have a selection.
                if !this.copy_selected(cx) {
                    cx.propagate();
                }
            }))
            .child(text.size_full())
    }
}

/// Like the terminal, shows the input method only what it is composing.
impl EntityInputHandler for TextInput {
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
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        _: Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        self.caret_bounds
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

    fn open(masked: bool, cx: &mut TestAppContext) -> (Entity<TextInput>, &mut VisualTestContext) {
        cx.update(crate::init);
        let (input, cx) = cx.add_window_view(|_, cx| {
            let input = TextInput::new("Name", cx);
            if masked { input.masked() } else { input }
        });
        cx.update(|window, cx| {
            window.activate_window();
            window.focus(&input.focus_handle(cx), cx);
        });
        cx.run_until_parked();
        (input, cx)
    }

    fn copied(cx: &mut VisualTestContext) -> Option<String> {
        cx.read_from_clipboard().and_then(|item| item.text())
    }

    #[gpui::test]
    fn text_is_edited_where_the_caret_is(cx: &mut TestAppContext) {
        let (input, cx) = open(false, cx);
        cx.simulate_input("한글 name");
        for (keys, typed, expected) in [
            ("left left", "-", "한글 na-me"),
            ("backspace", "", "한글 name"),
            ("delete", "", "한글 nae"),
            ("home right", "x", "한x글 nae"),
            ("end", "!", "한x글 nae!"),
            ("alt-left", "1", "한x글 1nae!"),
            ("alt-backspace", "", "한x글 nae!"),
            ("home delete delete", "", "글 nae!"),
            ("backspace", "", "글 nae!"),
            ("shift-right", "가", "가 nae!"),
            ("shift-end", "", "가 nae!"),
            ("backspace", "", "가"),
            ("secondary-a", "new", "new"),
            ("secondary-a left", "a ", "a new"),
            ("secondary-a right", " b", "a new b"),
        ] {
            cx.simulate_keystrokes(keys);
            cx.simulate_input(typed);
            let text = input.read_with(cx, |input, _| input.text.clone());
            assert_eq!(text, expected, "{keys} {typed}");
        }
    }

    #[gpui::test]
    fn the_selection_is_copied_and_cut_unless_it_is_a_password(cx: &mut TestAppContext) {
        let (input, cx) = open(false, cx);
        cx.simulate_input("one two");
        cx.simulate_keystrokes("shift-alt-left secondary-c");
        assert_eq!(copied(cx).as_deref(), Some("two"));
        cx.simulate_keystrokes("secondary-a secondary-x");
        assert_eq!(copied(cx).as_deref(), Some("one two"));
        assert_eq!(input.read_with(cx, |input, _| input.text.clone()), "");
        cx.simulate_keystrokes("secondary-v secondary-v");
        let text = input.read_with(cx, |input, _| input.text.clone());
        assert_eq!(text, "one twoone two");

        input.update(cx, |input, cx| {
            input.masked = true;
            input.set_text("hunter 2".into(), cx);
        });
        cx.simulate_keystrokes("secondary-a secondary-c secondary-x");
        assert_eq!(copied(cx).as_deref(), Some("one two"));
        cx.simulate_keystrokes("end alt-backspace");
        assert_eq!(input.read_with(cx, |input, _| input.text.clone()), "");
        cx.simulate_keystrokes("secondary-z");
        assert_eq!(input.read_with(cx, |input, _| input.text.clone()), "");
    }

    #[gpui::test]
    fn changes_are_taken_back_by_word(cx: &mut TestAppContext) {
        let (input, cx) = open(false, cx);
        cx.simulate_input("one 두울");
        for (keys, typed, expected) in [
            ("secondary-z", "", "one"),
            ("secondary-z", "", ""),
            ("secondary-z", "", ""),
            ("secondary-shift-z", "", "one"),
            ("secondary-shift-z", "", "one 두울"),
            ("secondary-z", "!", "one!"),
            // Typing leaves nothing to bring back.
            ("secondary-shift-z", "", "one!"),
            ("secondary-a backspace", "", ""),
            ("secondary-z", "", "one!"),
            ("home", "a", "aone!"),
            ("secondary-z", "b", "bone!"),
        ] {
            cx.simulate_keystrokes(keys);
            cx.simulate_input(typed);
            let text = input.read_with(cx, |input, _| input.text.clone());
            assert_eq!(text, expected, "{keys} {typed}");
        }
    }

    #[gpui::test]
    fn the_mouse_places_the_caret_and_selects(cx: &mut TestAppContext) {
        for masked in [false, true] {
            let (input, cx) = open(masked, cx);
            cx.simulate_input("가나 word");
            cx.run_until_parked();
            let at = |index: usize, cx: &mut VisualTestContext| {
                input.read_with(cx, |input, _| {
                    let (line, start) = input.line.as_ref().unwrap();
                    let shown = match masked {
                        true => input.text[..index].chars().count() * DOT.len(),
                        false => index,
                    };
                    point(*start + line.x_for_index(shown), px(5.))
                })
            };
            let selection =
                |cx: &mut VisualTestContext| input.read_with(cx, |input, _| input.selection());
            let (first, second) = (at(3, cx), at(7, cx));
            cx.simulate_click(first, Modifiers::none());
            assert_eq!(selection(cx), 3..3, "{masked}");
            cx.simulate_mouse_down(first, MouseButton::Left, Modifiers::none());
            cx.simulate_mouse_move(second, MouseButton::Left, Modifiers::none());
            cx.simulate_mouse_up(second, MouseButton::Left, Modifiers::none());
            assert_eq!(selection(cx), 3..7, "{masked}");
            cx.simulate_mouse_move(first, None, Modifiers::none());
            assert_eq!(selection(cx), 3..7, "{masked}");
        }
    }

    #[gpui::test]
    fn composing_happens_at_the_caret(cx: &mut TestAppContext) {
        let (input, cx) = open(false, cx);
        cx.simulate_input("ab");
        cx.simulate_keystrokes("left shift-left");
        cx.update(|window, cx| {
            input.update(cx, |input, cx| {
                input.replace_and_mark_text_in_range(None, "하", None, window, cx);
                assert_eq!((&*input.text, input.caret), ("b", 0));
                input.replace_text_in_range(None, "한", window, cx);
                assert_eq!((&*input.text, input.caret), ("한b", 3));
            });
        });
    }
}
