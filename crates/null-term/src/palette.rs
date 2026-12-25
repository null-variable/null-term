//! The command palette: finds an action by its title. The workspace runs it. Also finds hosts and
//! themes.

use crate::{
    chrome::{Shades, badge, button, main_button, not_ready, section, text},
    keymap, settings,
    teleport::{self, Node},
    workspace::{Connect, ConnectNode, InsertSnippet, ToggleForward},
};
use config::{Host, HostKind};
use gpui::{
    Action, App, AppContext, Context, Entity, EventEmitter, FocusHandle, Focusable,
    InteractiveElement, IntoElement, KeyDownEvent, ParentElement, Render, ScrollHandle,
    SharedString, StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
    relative,
};
use terminal_view::{TextChanged, TextInput};

pub enum PaletteEvent {
    Run(Box<dyn Action>),
    Close,
}

const COMMANDS: &str = "Commands";

struct Entry {
    title: SharedString,
    /// `None` for a theme, which has its name as the title.
    action: Option<Box<dyn Action>>,
}

pub struct Palette {
    /// Above the entries.
    heading: &'static str,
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
        entries.extend(settings::snippets(cx).iter().map(|snippet| Entry {
            title: format!("snippet: {}", snippet.name).into(),
            action: Some(Box::new(InsertSnippet(snippet.command.clone()))),
        }));
        let hosts = settings::hosts(cx);
        let forwards: Vec<_> = hosts.iter().flat_map(toggle_forwards).collect();
        entries.extend(hosts.into_iter().map(connect));
        entries.extend(forwards);
        entries.extend(teleport::get(cx).nodes.into_iter().map(connect_node));
        Self::new("Run a command", COMMANDS, entries, 0, cx)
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
        Self::new(
            "Select a theme",
            "Themes",
            entries,
            selected.unwrap_or(0),
            cx,
        )
    }

    /// Runs the action of the title that the user chooses.
    pub fn choose(
        hint: &'static str,
        heading: &'static str,
        choices: Vec<(String, Box<dyn Action>)>,
        cx: &mut Context<Self>,
    ) -> Self {
        let entries = choices.into_iter().map(|(title, action)| Entry {
            title: title.into(),
            action: Some(action),
        });
        Self::new(hint, heading, entries.collect(), 0, cx)
    }

    fn new(
        hint: &'static str,
        heading: &'static str,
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
            heading,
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
    let scheme = match host.kind {
        HostKind::Ssh => "ssh",
        HostKind::Ftp => "ftp",
    };
    let mut title = format!("{scheme}: {}", host.name);
    if !host.tags.is_empty() {
        title += &format!(" ({})", host.tags.join(", "));
    }
    Entry {
        title: title.into(),
        action: Some(Box::new(Connect(host))),
    }
}

/// One for each port that the host forwards.
fn toggle_forwards(host: &Host) -> Vec<Entry> {
    let entries = host.forwards.iter().map(|forward| Entry {
        title: format!("forward: {} {forward}", host.name).into(),
        action: Some(Box::new(ToggleForward {
            host: host.clone(),
            forward: forward.clone(),
        })),
    });
    entries.collect()
}

/// Like `connect`, with the labels.
fn connect_node(node: Node) -> Entry {
    let mut title = format!("tsh: {}", node.name);
    if !node.labels.is_empty() {
        title += &format!(" ({})", node.labels.join(", "));
    }
    Entry {
        title: title.into(),
        action: Some(Box::new(ConnectNode {
            node: node.name,
            login: None,
        })),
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
        let shades = Shades::new(&appearance.colors);
        let entries = self.found.iter().enumerate().map(|(index, entry)| {
            let Entry { title, action } = &self.entries[*entry];
            let keys = action.as_ref();
            let keys = keys.and_then(|action| shortcut(action.as_ref(), window, cx));
            let is_selected = index == self.selected;
            let line = div().absolute().left_0().top_0().bottom_0().w(px(2.));
            div()
                .id(("entry", index))
                .relative()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(10.))
                .h(px(34.))
                .px(px(16.))
                .when(is_selected, |row| {
                    row.bg(shades.accent.opacity(0.12))
                        .child(line.bg(shades.accent))
                })
                .hover(|row| row.text_color(shades.accent))
                .on_click(cx.listener(move |this, _, _, cx| this.run(index, cx)))
                .child(div().flex_1().min_w_0().truncate().child(title.clone()))
                .children(keys.map(|keys| {
                    text(10.5, shades.muted, keys)
                        .flex_none()
                        .px(px(5.))
                        .rounded(px(4.))
                        .border_1()
                        .border_color(shades.border)
                        .bg(shades.bar)
                }))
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
                .px(px(16.))
                .py(px(6.))
                .text_color(shades.muted)
                .child("No matches")
        });
        let query = self.input.read(cx).text().trim().to_owned();
        let suggestion = (self.heading == COMMANDS && !query.is_empty()).then(|| {
            let feature = "Suggesting commands";
            div()
                .debug_selector(|| "suggestion".into())
                .flex()
                .flex_col()
                .gap(px(8.))
                .mx(px(12.))
                .mt(px(10.))
                .px(px(12.))
                .py(px(10.))
                .rounded(px(8.))
                .border_1()
                .border_color(shades.border)
                .bg(shades.background)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(text(11.5, shades.muted, "Suggested command from an agent"))
                        .child(badge("Soon", shades.yellow)),
                )
                .child(
                    div()
                        .flex()
                        .gap(px(6.))
                        .child(not_ready(
                            main_button("suggest-insert", "Insert at Prompt", &shades),
                            feature,
                        ))
                        .child(not_ready(
                            button("suggest-run", "Run Now", &shades),
                            feature,
                        ))
                        .child(not_ready(
                            button("suggest-other", "Another Suggestion", &shades),
                            feature,
                        )),
                )
        });
        let palette = div()
            .w(px(640.))
            .max_w(relative(0.95))
            .flex()
            .flex_col()
            .pb(px(6.))
            .overflow_hidden()
            .rounded(px(10.))
            .border_1()
            .border_color(shades.border)
            .bg(shades.panel)
            .shadow_2xl()
            .text_size(px(13.))
            .text_color(shades.foreground)
            .on_any_mouse_down(|_, _, cx| cx.stop_propagation())
            .on_key_down(cx.listener(Self::on_key_down))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .px(px(16.))
                    .py(px(12.))
                    .border_b_1()
                    .border_color(shades.border)
                    .text_size(px(14.))
                    .child(text(14., shades.muted, "›"))
                    .child(div().flex_1().h(px(20.)).child(self.input.clone())),
            )
            .children(suggestion)
            .child(section(self.heading, &shades))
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
            // Over the box in the title bar that opens it.
            .pt(px(6.))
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
            kind: HostKind::Ssh,
            target: None,
            port: None,
            identity_file: None,
            directory: None,
            command: None,
            danger: false,
            save_password: false,
            allow_plain_ftp: false,
            record: false,
            tags: tags.iter().map(|tag| tag.to_string()).collect(),
            forwards: Vec::new(),
            ssh_options: Vec::new(),
            sftp_command: None,
        };
        let entries = [host("web", &["prod", "eu"]), host("db", &[])].map(connect);
        assert_eq!(entries[0].title, "ssh: web (prod, eu)");
        assert_eq!(entries[1].title, "ssh: db");
        assert_eq!(find(&entries, "ssh: prod"), [0]);
        assert_eq!(find(&entries, "ssh:"), [0, 1]);
    }
}
