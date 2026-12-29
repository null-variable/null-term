//! The installed fonts, to pick one for a setting.

use crate::{
    chrome::{RADIUS, Shades, text},
    palette::matches,
};
use gpui::{
    App, AppContext, Context, Entity, EventEmitter, Focusable, InteractiveElement, IntoElement,
    KeyDownEvent, ParentElement, Render, Role, ScrollStrategy, SharedString,
    StatefulInteractiveElement, Styled, UniformListScrollHandle, Window, div, font,
    prelude::FluentBuilder, px, uniform_list,
};
use std::ops::Range;
use terminal_view::{TextChanged, TextInput};

const SAMPLE: &str = "Il1 0O {} => 123";

pub enum FontPickerEvent {
    Chosen(SharedString),
    Close,
}

pub struct FontPicker {
    search: Entity<TextInput>,
    names: Vec<SharedString>,
    /// Those of `names` that match the search.
    found: Vec<SharedString>,
    /// In `found`.
    selected: usize,
    scroll: UniformListScrollHandle,
}

impl EventEmitter<FontPickerEvent> for FontPicker {}

impl FontPicker {
    /// Starts at the font named `current`.
    pub fn new(current: &str, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| TextInput::new("Search fonts", cx));
        cx.subscribe(&search, |this, search, _: &TextChanged, cx| {
            let query = search.read(cx).text();
            let names = this.names.iter();
            this.found = names.filter(|it| matches(it, query)).cloned().collect();
            this.select(0, ScrollStrategy::Top, cx);
        })
        .detach();
        window.focus(&search.focus_handle(cx), cx);
        let names = installed(cx);
        let mut this = Self {
            search,
            found: names.clone(),
            names,
            selected: 0,
            scroll: UniformListScrollHandle::new(),
        };
        let current = this.found.iter().position(|name| name == current);
        this.select(current.unwrap_or(0), ScrollStrategy::Center, cx);
        this
    }

    fn select(&mut self, index: usize, strategy: ScrollStrategy, cx: &mut Context<Self>) {
        self.selected = index;
        self.scroll.scroll_to_item(index, strategy);
        cx.notify();
    }

    fn choose(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(name) = self.found.get(index) {
            cx.emit(FontPickerEvent::Chosen(name.clone()));
        }
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let last = self.found.len().saturating_sub(1);
        match event.keystroke.key.as_str() {
            "escape" => cx.emit(FontPickerEvent::Close),
            "enter" => self.choose(self.selected, cx),
            "up" => self.select(self.selected.saturating_sub(1), ScrollStrategy::Nearest, cx),
            "down" => self.select((self.selected + 1).min(last), ScrollStrategy::Nearest, cx),
            _ => return,
        }
        // Escape would close the settings.
        cx.stop_propagation();
    }

    fn rows(
        &mut self,
        range: Range<usize>,
        shades: &Shades,
        cx: &mut Context<Self>,
    ) -> Vec<impl IntoElement + use<>> {
        let names = self.found.iter().enumerate();
        let names: Vec<_> = names.skip(range.start).take(range.len()).collect();
        names
            .into_iter()
            .map(|(index, name)| {
                let is_selected = index == self.selected;
                let selector = format!("font-{name}");
                let uneven = is_uneven(name, cx).then(|| text(11., shades.muted, "Not monospace"));
                div()
                    .id(("font", index))
                    .role(Role::ListBoxOption)
                    .aria_label(name.clone())
                    .aria_selected(is_selected)
                    .debug_selector(move || selector)
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .w_full()
                    .h(px(28.))
                    .px(px(8.))
                    .cursor_pointer()
                    .when(is_selected, |row| row.bg(shades.accent.opacity(0.12)))
                    .hover(|row| row.text_color(shades.accent))
                    .on_click(cx.listener(move |this, _, _, cx| this.choose(index, cx)))
                    .child(div().flex_1().min_w_0().truncate().child(name.clone()))
                    .children(uneven)
                    .child(
                        text(12.5, shades.foreground, SAMPLE)
                            .flex_none()
                            .font_family(name.clone()),
                    )
            })
            .collect()
    }
}

fn installed(cx: &App) -> Vec<SharedString> {
    // Tests have no fonts.
    if cfg!(test) {
        return ["Test Mono", "Test Sans"].map(SharedString::from).into();
    }
    let names = cx.text_system().all_font_names();
    // macOS starts the names of its own hidden fonts with a dot.
    let names = names.into_iter().filter(|name| !name.starts_with('.'));
    names.map(SharedString::from).collect()
}

/// Whether the characters differ in width, which leaves gaps in a terminal.
fn is_uneven(name: &SharedString, cx: &App) -> bool {
    let system = cx.text_system();
    let id = system.resolve_font(&font(name.clone()));
    let width = |char| system.advance(id, px(16.), char).map(|size| size.width);
    match (width('i'), width('m')) {
        (Ok(narrow), Ok(wide)) => (wide - narrow).abs() > px(0.1),
        _ => false,
    }
}

impl Render for FontPicker {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let shades = Shades::new(&terminal_view::appearance(cx).colors);
        let count = self.found.len();
        let none = (count == 0).then(|| text(12., shades.muted, "No matches").p(px(8.)));
        let rows = cx.processor(move |this, range, _, cx| this.rows(range, &shades, cx));
        div()
            .debug_selector(|| "font-picker".into())
            .flex()
            .flex_col()
            .flex_none()
            .h(px(260.))
            .my(px(6.))
            .rounded(px(RADIUS))
            .border_1()
            .border_color(shades.border)
            .bg(shades.background)
            .on_key_down(cx.listener(Self::on_key_down))
            .child(
                div()
                    .flex_none()
                    .h(px(28.))
                    .px(px(8.))
                    .py(px(4.))
                    .border_b_1()
                    .border_color(shades.border)
                    .child(self.search.clone()),
            )
            .children(none)
            .child(
                uniform_list("fonts", count, rows)
                    .track_scroll(&self.scroll)
                    .flex_1()
                    .min_h_0(),
            )
    }
}
