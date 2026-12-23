//! The command palette: finds an action by its title. The workspace runs it. Also finds hosts and
//! themes.

use crate::{keymap, settings, workspace::Connect};
use config::Host;
use gpui::{
    Action, App, AppContext, Context, Entity, EventEmitter, FocusHandle, Focusable,
    InteractiveElement, IntoElement, KeyDownEvent, ParentElement, Render, ScrollHandle,
    SharedString, StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
    relative, rgb,
};
use terminal_view::{TextChanged, TextInput};

pub enum PaletteEvent {
    Run(Box<dyn Action>),
    Close,
}

struct Entry {
    title: SharedString,
    /// `None` for a theme, which has its name as the title.
    action: Option<Box<dyn Action>>,
}

pub struct Palette {
    input: Entity<TextInput>,
    entries: Vec<Entry>,
    /// Indexes of the entries that match the input.
    found: Vec<usize>,
    /// Index into `found`.
    selected: usize,
    scroll: ScrollHandle,
}

impl EventEmitter<PaletteEvent> for Palette {}

impl Palette {
    pub fn commands(cx: &mut Context<Self>) -> Self {
        let mut entries = commands();
        entries.extend(settings::hosts(cx).into_iter().map(connect));
        Self::new("Run a command", entries, 0, cx)
    }

    /// Shows the selected theme until the palette is gone.
    pub fn themes(cx: &mut Context<Self>) -> Self {
        cx.on_release(|_, cx| settings::end_preview(cx)).detach();
        let (names, current) = settings::themes(cx);
        let selected = names.iter().position(|name| *name == current);
        let entries = names.into_iter().map(|name| Entry {
            title: name.into(),
            action: None,
        });
        let entries = entries.collect();
        Self::new("Select a theme", entries, selected.unwrap_or(0), cx)
    }

    fn new(
        hint: &'static str,
        entries: Vec<Entry>,
        selected: usize,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| TextInput::new(hint, cx));
        cx.subscribe(&input, |this, input, _: &TextChanged, cx| {
            this.found = find(&this.entries, input.read(cx).text());
            this.select(0, cx);
        })
        .detach();
        let scroll = ScrollHandle::new();
        scroll.scroll_to_item(selected);
        Self {
            input,
            found: find(&entries, ""),
            entries,
            selected,
            scroll,
        }
    }

    fn select(&mut self, index: usize, cx: &mut Context<Self>) {
        self.selected = index;
        self.scroll.scroll_to_item(index);
        if let Some(Entry {
            title,
            action: None,
        }) = self.entry(index)
        {
            settings::preview_theme(title, cx);
        }
        cx.notify();
    }

    fn entry(&self, index: usize) -> Option<&Entry> {
        self.found.get(index).map(|entry| &self.entries[*entry])
    }

    /// Wraps around at both ends.
    fn step(&mut self, step: isize, cx: &mut Context<Self>) {
        if !self.found.is_empty() {
            let next = self.selected as isize + step;
            self.select(next.rem_euclid(self.found.len() as isize) as usize, cx);
        }
    }

    fn run(&self, index: usize, cx: &mut Context<Self>) {
        let Some(Entry { title, action }) = self.entry(index) else {
            return;
        };
        match action {
            Some(action) => cx.emit(PaletteEvent::Run(action.boxed_clone())),
            // Stays open if that failed, to choose another one.
            None if settings::save_theme(title, cx) => cx.emit(PaletteEvent::Close),
            None => cx.notify(),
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

fn commands() -> Vec<Entry> {
    let commands = keymap::commands().map(|(title, action)| Entry {
        title: title.into(),
        action: Some(action),
    });
    commands.collect()
}

/// The title has the tags too, to find the host by them.
fn connect(host: Host) -> Entry {
    let mut title = format!("ssh: {}", host.name);
    if !host.tags.is_empty() {
        title += &format!(" ({})", host.tags.join(", "));
    }
    Entry {
        title: title.into(),
        action: Some(Box::new(Connect(host))),
    }
}

/// Finds the entries whose title has every word of `query`, in any order.
fn find(entries: &[Entry], query: &str) -> Vec<usize> {
    let query = query.to_lowercase();
    let matches = |entry: &Entry| {
        let title = entry.title.to_lowercase();
        query.split_whitespace().all(|word| title.contains(word))
    };
    let entries = entries.iter().enumerate();
    entries
        .filter(|(_, entry)| matches(entry))
        .map(|(index, _)| index)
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
        let entries = self.found.iter().enumerate().map(|(index, entry)| {
            let Entry { title, action } = &self.entries[*entry];
            let keys = action.as_ref();
            let keys = keys.and_then(|action| shortcut(action.as_ref(), window, cx));
            div()
                .id(("entry", index))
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
                .child(title.clone())
                .children(
                    keys.map(|keys| div().flex_none().text_color(rgb(colors.muted)).child(keys)),
                )
        });
        let entries = div()
            .id("entries")
            .flex()
            .flex_col()
            .max_h(px(320.))
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .children(entries);
        let nothing = self.found.is_empty().then(|| {
            div()
                .px_3()
                .py_1()
                .text_color(rgb(colors.muted))
                .child("No matches")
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
            .child(entries)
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
        let entries = commands();
        let titles = |query| {
            let found = find(&entries, query).into_iter();
            let titles = found.map(|index| entries[index].title.as_ref());
            titles.collect::<Vec<&str>>()
        };
        assert_eq!(titles("SPLIT"), ["Pane: Split Right", "Pane: Split Down"]);
        assert_eq!(titles(" down  split "), ["Pane: Split Down"]);
        assert!(titles("split sideways").is_empty());
        assert_eq!(titles("").len(), keymap::commands().count());
    }

    #[test]
    fn hosts_are_found_by_name_and_tag() {
        let host = |name: &str, tags: &[&str]| Host {
            name: name.into(),
            kind: config::HostKind::Ssh,
            target: None,
            port: None,
            identity_file: None,
            directory: None,
            command: None,
            danger: false,
            tags: tags.iter().map(|tag| tag.to_string()).collect(),
        };
        let entries = [host("web", &["prod", "eu"]), host("db", &[])].map(connect);
        assert_eq!(entries[0].title, "ssh: web (prod, eu)");
        assert_eq!(entries[1].title, "ssh: db");
        assert_eq!(find(&entries, "ssh: prod"), [0]);
        assert_eq!(find(&entries, "ssh:"), [0, 1]);
    }
}
