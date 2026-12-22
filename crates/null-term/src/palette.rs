//! The command palette: finds an action by its title. The workspace runs it.

use crate::keymap;
use gpui::{
    Action, App, AppContext, Context, Entity, EventEmitter, FocusHandle, Focusable,
    InteractiveElement, IntoElement, KeyDownEvent, ParentElement, Render, ScrollHandle,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px, relative, rgb,
};
use terminal_view::{TextChanged, TextInput};

pub enum PaletteEvent {
    Run(Box<dyn Action>),
    Close,
}

pub struct Palette {
    input: Entity<TextInput>,
    /// The commands that match the input.
    found: Vec<(&'static str, Box<dyn Action>)>,
    /// Index into `found`.
    selected: usize,
    scroll: ScrollHandle,
}

impl EventEmitter<PaletteEvent> for Palette {}

impl Palette {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| TextInput::new("Run a command", cx));
        cx.subscribe(&input, |this, input, _: &TextChanged, cx| {
            this.found = find(input.read(cx).text());
            this.select(0, cx);
        })
        .detach();
        Self {
            input,
            found: find(""),
            selected: 0,
            scroll: ScrollHandle::new(),
        }
    }

    fn select(&mut self, index: usize, cx: &mut Context<Self>) {
        self.selected = index;
        self.scroll.scroll_to_item(index);
        cx.notify();
    }

    /// Wraps around at both ends.
    fn step(&mut self, step: isize, cx: &mut Context<Self>) {
        if !self.found.is_empty() {
            let next = self.selected as isize + step;
            self.select(next.rem_euclid(self.found.len() as isize) as usize, cx);
        }
    }

    fn run(&self, index: usize, cx: &mut Context<Self>) {
        if let Some((_, action)) = self.found.get(index) {
            cx.emit(PaletteEvent::Run(action.boxed_clone()));
        }
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        match event.keystroke.key.as_str() {
            "escape" => cx.emit(PaletteEvent::Close),
            "enter" => self.run(self.selected, cx),
            "up" => self.step(-1, cx),
            "down" => self.step(1, cx),
            _ => return,
        }
        cx.stop_propagation();
    }
}

/// Finds the commands whose title has every word of `query`, in any order.
fn find(query: &str) -> Vec<(&'static str, Box<dyn Action>)> {
    let query = query.to_lowercase();
    keymap::commands()
        .filter(|(title, _)| {
            let title = title.to_lowercase();
            query.split_whitespace().all(|word| title.contains(word))
        })
        .collect()
}

/// The key that runs `action` now, as the platform writes it.
pub fn shortcut(action: &dyn Action, window: &Window, cx: &App) -> Option<String> {
    let os = cx.platform_info().os;
    let binding = window.highest_precedence_binding_for_action(action)?;
    let keys = binding.keystrokes().iter();
    let keys: Vec<_> = keys.map(|key| key.display(os).to_string()).collect();
    Some(keys.join(" "))
}

impl Focusable for Palette {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.input.focus_handle(cx)
    }
}

impl Render for Palette {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let appearance = terminal_view::appearance(cx);
        let colors = &appearance.colors;
        let commands = self.found.iter().enumerate().map(|(index, command)| {
            let (title, action) = command;
            div()
                .id(("command", index))
                .flex()
                .flex_none()
                .justify_between()
                .gap_3()
                .px_3()
                .py_1()
                .when(index == self.selected, |row| {
                    row.bg(rgb(colors.active_tab))
                        .text_color(rgb(colors.accent))
                })
                .hover(|row| row.text_color(rgb(colors.accent)))
                .on_click(cx.listener(move |this, _, _, cx| this.run(index, cx)))
                .child(*title)
                .children(
                    shortcut(action.as_ref(), window, cx)
                        .map(|keys| div().flex_none().text_color(rgb(colors.muted)).child(keys)),
                )
        });
        let commands = div()
            .id("commands")
            .flex()
            .flex_col()
            .max_h(px(320.))
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .children(commands);
        let nothing = self.found.is_empty().then(|| {
            div()
                .px_3()
                .py_1()
                .text_color(rgb(colors.muted))
                .child("No matching commands")
        });
        let palette = div()
            .w(px(520.))
            .max_w(relative(0.95))
            .flex()
            .flex_col()
            .pb_1()
            .rounded(px(6.))
            .border_1()
            .border_color(rgb(colors.border))
            .bg(rgb(colors.tab_bar))
            .text_size(px(13.))
            .text_color(rgb(colors.foreground))
            .on_any_mouse_down(|_, _, cx| cx.stop_propagation())
            .on_key_down(cx.listener(Self::on_key_down))
            .child(
                div()
                    .px_3()
                    .py_2()
                    .mb_1()
                    .border_b_1()
                    .border_color(rgb(colors.border))
                    .child(div().h(px(18.)).child(self.input.clone())),
            )
            .child(commands)
            .children(nothing);
        // Covers the window, so that a click outside only closes the palette.
        div()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .occlude()
            .flex()
            .flex_col()
            .items_center()
            .pt(px(48.))
            .on_any_mouse_down(cx.listener(|_, _, _, cx| cx.emit(PaletteEvent::Close)))
            .child(palette)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_word_has_to_match() {
        let titles = |query| {
            let found = find(query).into_iter();
            found.map(|(title, _)| title).collect::<Vec<_>>()
        };
        assert_eq!(titles("SPLIT"), ["Pane: Split Right", "Pane: Split Down"]);
        assert_eq!(titles(" down  split "), ["Pane: Split Down"]);
        assert!(titles("split sideways").is_empty());
        assert_eq!(titles("").len(), keymap::commands().count());
    }
}
