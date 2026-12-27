//! A line of text to type into, with input methods.

use crate::{Paste, grid, theme, utf16_len};
use gpui::{
    App, Bounds, ContentMask, Context, ElementInputHandler, EntityInputHandler, EventEmitter,
    FocusHandle, Focusable, InteractiveElement, IntoElement, KeyDownEvent, ParentElement, Pixels,
    Point, Render, Role, StatefulInteractiveElement, Styled, TextAlign, UTF16Selection, Window,
    canvas, div, fill, point, px, rgb, size,
};
use mux_protocol::Style;
use std::ops::Range;

/// The text is different now.
pub struct TextChanged;

/// In pixels.
const FONT_SIZE: f32 = 13.;

/// Fills its parent. Keys that do not edit go on to the parent.
pub struct TextInput {
    focus: FocusHandle,
    text: String,
    /// Shown while there is no text.
    placeholder: &'static str,
    /// Shows dots in place of the text.
    masked: bool,
    preedit: Option<String>,
    /// Where the caret was last painted.
    caret: Option<Bounds<Pixels>>,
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
            caret: None,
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

    pub fn set_text(&mut self, text: String, cx: &mut Context<Self>) {
        self.text = text;
        self.changed(cx);
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        cx.emit(TextChanged);
        cx.notify();
    }

    fn insert(&mut self, text: &str, cx: &mut Context<Self>) {
        self.text.extend(text.chars().filter(|c| !c.is_control()));
        self.changed(cx);
    }

    // shortcut: edits only at the end of the text. Moving the caret needs a real text field.
    fn on_key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.key != "backspace" {
            return;
        }
        let mods = event.keystroke.modifiers;
        if mods.platform || mods.control {
            self.text.clear();
        } else {
            self.text.pop();
        }
        self.changed(cx);
        cx.stop_propagation();
    }

    fn paste(&mut self, _: &Paste, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            self.insert(&text, cx);
        }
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
        let shape = |text: String, color| {
            grid::shape_text(
                text,
                &Style::default(),
                rgb(color).into(),
                None,
                &font,
                window,
            )
        };
        let shown = |text: &str| match self.masked {
            true => "•".repeat(text.chars().count()),
            false => text.to_owned(),
        };
        let text = if empty {
            shape(self.placeholder.into(), colors.muted)
        } else {
            shape(shown(&self.text), colors.foreground)
        };
        let composing = shape(shown(preedit), colors.foreground);
        let typed = if empty { px(0.) } else { text.width };
        let caret_width = px(2.);
        // The end of a long text stays in view.
        let hidden = (typed + composing.width + caret_width - bounds.size.width).max(px(0.));
        let start = point(bounds.left() - hidden, bounds.top());
        let middle = point(start.x + typed, start.y);
        let end = point(middle.x + composing.width, start.y);
        let height = bounds.size.height;
        let caret = Bounds::new(end, size(caret_width, height));
        self.caret = Some(caret);
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            // As in the grid, a glyph that fails to rasterize is left blank.
            let _ = text.paint(start, height, TextAlign::Left, None, window, cx);
            let _ = composing.paint(middle, height, TextAlign::Left, None, window, cx);
            let line = Bounds::new(
                point(middle.x, bounds.bottom() - px(1.)),
                size(composing.width, px(1.)),
            );
            window.paint_quad(fill(line, rgb(colors.foreground)));
            if focused {
                window.paint_quad(fill(caret, rgb(colors.cursor)));
            }
        });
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
            (Role::PasswordInput, "•".repeat(self.text.chars().count()))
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
            .on_action(cx.listener(Self::paste))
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
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        _: Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        self.caret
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
