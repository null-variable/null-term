//! The bar that asks what to find. The terminal view does the searching.

use crate::{Paste, grid, theme, utf16_len};
use gpui::{
    App, Bounds, ContentMask, Context, ElementInputHandler, EntityInputHandler, EventEmitter,
    FocusHandle, Focusable, InteractiveElement, IntoElement, KeyDownEvent, ParentElement, Pixels,
    Point, Render, SharedString, StatefulInteractiveElement, Styled, TextAlign, UTF16Selection,
    Window, canvas, div, fill, point, px, relative, rgb, size,
};
use mux_protocol::{Style, TextPoint, TextRange};
use std::ops::Range;

pub enum FindEvent {
    /// The query or an option is different now.
    Changed,
    Older,
    Newer,
    Close,
}

/// In pixels.
const FONT_SIZE: f32 = 13.;

pub struct FindBar {
    focus: FocusHandle,
    pub query: String,
    pub regex: bool,
    pub case: bool,
    /// How the search went, shown next to the query.
    pub status: SharedString,
    preedit: Option<String>,
    /// Where the caret was last painted.
    caret: Option<Bounds<Pixels>>,
}

impl EventEmitter<FindEvent> for FindBar {}

impl FindBar {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            focus: cx.focus_handle(),
            query: String::new(),
            regex: false,
            case: false,
            status: SharedString::default(),
            preedit: None,
            caret: None,
        }
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        cx.emit(FindEvent::Changed);
        cx.notify();
    }

    fn insert(&mut self, text: &str, cx: &mut Context<Self>) {
        self.query.extend(text.chars().filter(|c| !c.is_control()));
        self.changed(cx);
    }

    // shortcut: edits only at the end of the query. Moving the caret needs a real text field.
    fn on_key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let mods = event.keystroke.modifiers;
        match event.keystroke.key.as_str() {
            "escape" => cx.emit(FindEvent::Close),
            "enter" if mods.shift => cx.emit(FindEvent::Newer),
            "enter" | "up" => cx.emit(FindEvent::Older),
            "down" => cx.emit(FindEvent::Newer),
            "backspace" => {
                if mods.platform || mods.control {
                    self.query.clear();
                } else {
                    self.query.pop();
                }
                self.changed(cx);
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    fn paste(&mut self, _: &Paste, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            self.insert(&text, cx);
        }
    }

    fn paint_query(&mut self, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
        let focused = self.focus.is_focused(window) && window.is_window_active();
        let preedit = self.preedit.as_deref().unwrap_or_default();
        let empty = self.query.is_empty() && preedit.is_empty();
        let appearance = theme::appearance(cx);
        let colors = &appearance.colors;
        // The bar keeps its size, whatever the terminal's font size is.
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
        let query = if empty {
            shape("Find".into(), colors.muted)
        } else {
            shape(self.query.clone(), colors.foreground)
        };
        let composing = shape(preedit.to_owned(), colors.foreground);
        let typed = if empty { px(0.) } else { query.width };
        let caret_width = px(2.);
        // The end of a long query stays in view.
        let hidden = (typed + composing.width + caret_width - bounds.size.width).max(px(0.));
        let start = point(bounds.left() - hidden, bounds.top());
        let middle = point(start.x + typed, start.y);
        let end = point(middle.x + composing.width, start.y);
        let height = bounds.size.height;
        let caret = Bounds::new(end, size(caret_width, height));
        self.caret = Some(caret);
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            // As in the grid, a glyph that fails to rasterize is left blank.
            let _ = query.paint(start, height, TextAlign::Left, None, window, cx);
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

    fn option(
        &self,
        label: &'static str,
        on: bool,
        toggle: fn(&mut Self),
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let colors = &theme::appearance(cx).colors;
        let color = rgb(if on { colors.cursor } else { colors.muted });
        div()
            .id(label)
            .flex_none()
            .text_color(color)
            .on_click(cx.listener(move |this, _, _, cx| {
                toggle(this);
                this.changed(cx);
            }))
            .child(label)
    }
}

impl Focusable for FindBar {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for FindBar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = &theme::appearance(cx).colors;
        let painted = cx.entity();
        let query = canvas(
            |_, _, _| {},
            move |bounds, _, window, cx| {
                let focus = painted.read(cx).focus.clone();
                let handler = ElementInputHandler::new(bounds, painted.clone());
                window.handle_input(&focus, handler, cx);
                painted.update(cx, |this, cx| this.paint_query(bounds, window, cx));
            },
        );
        div()
            .absolute()
            .top(px(8.))
            .right(px(8.))
            .w(px(340.))
            .max_w(relative(0.95))
            .occlude()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key_down))
            .on_action(cx.listener(Self::paste))
            .flex()
            .items_center()
            .gap_2()
            .px_2()
            .py_1()
            .rounded(px(4.))
            .border_1()
            .border_color(rgb(colors.selection))
            .bg(rgb(colors.background))
            .text_size(px(12.))
            .text_color(rgb(colors.muted))
            .child(query.flex_1().min_w_0().h(px(16.)))
            .child(div().flex_none().child(self.status.clone()))
            .child(self.option("Aa", self.case, |this| this.case = !this.case, cx))
            .child(self.option(".*", self.regex, |this| this.regex = !this.regex, cx))
            .child(
                div()
                    .id("close-find")
                    .flex_none()
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(FindEvent::Close)))
                    .child("×"),
            )
    }
}

/// Like the terminal, shows the input method only what it is composing.
impl EntityInputHandler for FindBar {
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

/// Index of the match at `from`, or else the next older one. `matches` run from new to old.
pub fn nearest(matches: &[TextRange], from: TextPoint) -> usize {
    matches
        .iter()
        .position(|found| found.start <= from)
        .unwrap_or(matches.len().saturating_sub(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_nearest_match_is_the_same_or_an_older_one() {
        let at = |line, col| TextPoint { line, col };
        let matches = [at(9, 4), at(5, 0), at(2, 3)].map(|start| TextRange {
            start,
            end: start,
            block: false,
        });
        for (from, expected) in [
            (at(20, 0), 0),
            (at(9, 4), 0),
            (at(9, 3), 1),
            (at(5, 0), 1),
            (at(4, 9), 2),
            (at(0, 0), 2),
        ] {
            assert_eq!(nearest(&matches, from), expected, "from {from:?}");
        }
    }
}
