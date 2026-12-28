//! The bar that asks what to find. The terminal view does the searching.

use crate::{TextChanged, TextInput, theme};
use gpui::{
    App, AppContext, Context, Entity, EventEmitter, FocusHandle, Focusable, InteractiveElement,
    IntoElement, KeyDownEvent, ParentElement, Render, Role, SharedString,
    StatefulInteractiveElement, Styled, Window, div, px, relative, rgb,
};
use mux_protocol::{TextPoint, TextRange};

pub enum FindEvent {
    /// The query or an option is different now.
    Changed,
    Older,
    Newer,
    Close,
}

pub struct FindBar {
    input: Entity<TextInput>,
    pub regex: bool,
    pub case: bool,
    /// How the search went, shown next to the query.
    pub status: SharedString,
}

impl EventEmitter<FindEvent> for FindBar {}

impl FindBar {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| TextInput::new("Find", cx));
        cx.subscribe(&input, |_, _, _: &TextChanged, cx| {
            cx.emit(FindEvent::Changed);
        })
        .detach();
        Self {
            input,
            regex: false,
            case: false,
            status: SharedString::default(),
        }
    }

    pub fn query<'a>(&self, cx: &'a App) -> &'a str {
        self.input.read(cx).text()
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(match event.keystroke.key.as_str() {
            "escape" => FindEvent::Close,
            "enter" if event.keystroke.modifiers.shift => FindEvent::Newer,
            "enter" | "up" => FindEvent::Older,
            "down" => FindEvent::Newer,
            _ => return,
        });
        cx.stop_propagation();
    }

    fn option(
        &self,
        label: &'static str,
        name: &'static str,
        on: bool,
        toggle: fn(&mut Self),
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let colors = &theme::appearance(cx).colors;
        let color = rgb(if on { colors.cursor } else { colors.muted });
        div()
            .id(label)
            .role(Role::CheckBox)
            .aria_label(name)
            .aria_toggled(on.into())
            .flex_none()
            .text_color(color)
            .on_click(cx.listener(move |this, _, _, cx| {
                toggle(this);
                cx.emit(FindEvent::Changed);
                cx.notify();
            }))
            .child(label)
    }
}

impl Focusable for FindBar {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.input.focus_handle(cx)
    }
}

impl Render for FindBar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = &theme::appearance(cx).colors;
        div()
            .absolute()
            .top(px(8.))
            .right(px(8.))
            .w(px(340.))
            .max_w(relative(0.95))
            .occlude()
            .on_any_mouse_down(cx.listener(|this, _, window, cx| {
                window.focus(&this.focus_handle(cx), cx);
            }))
            .on_key_down(cx.listener(Self::on_key_down))
            .flex()
            .items_center()
            .gap_2()
            .px_2()
            .py_1()
            .rounded(px(3.))
            .border_1()
            .border_color(rgb(colors.selection))
            .bg(rgb(colors.background))
            .text_size(px(12.))
            .text_color(rgb(colors.muted))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h(px(16.))
                    .child(self.input.clone()),
            )
            .child(div().flex_none().child(self.status.clone()))
            .child(self.option(
                "Aa",
                "Match Case",
                self.case,
                |this| this.case = !this.case,
                cx,
            ))
            .child(self.option(
                ".*",
                "Regular Expression",
                self.regex,
                |this| this.regex = !this.regex,
                cx,
            ))
            .child(
                div()
                    .id("close-find")
                    .role(Role::Button)
                    .aria_label("Close")
                    .flex_none()
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(FindEvent::Close)))
                    .child("×"),
            )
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
