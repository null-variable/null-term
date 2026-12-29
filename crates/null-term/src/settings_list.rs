//! Edits a list in the settings, such as the snippets.

use crate::{
    chrome::{Shades, button, card, field, main_button, text},
    settings::{self, Settings},
};
use config::{Entry, FieldKind, List, ListField};
use gpui::{
    AnyElement, AppContext, Context, Entity, FocusHandle, Focusable, FontWeight,
    InteractiveElement, IntoElement, KeyDownEvent, ParentElement, Render, Role, SharedString,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
};
use terminal_view::TextInput;

/// A list with what the form says about it.
pub struct Shown {
    /// Part of the names of its buttons.
    id: &'static str,
    title: &'static str,
    help: &'static str,
    list: List,
    /// The label and the hint of each field.
    labels: &'static [(&'static str, &'static str)],
}

const fn of(path: &'static [&'static str], kind: FieldKind) -> ListField {
    ListField { path, kind }
}

pub static AGENTS: Shown = Shown {
    id: "agents",
    title: "Agents of the Agent Panel",
    help: "Programs that speak the Agent Client Protocol. The first one also suggests commands.",
    list: List {
        path: &["acp_agents"],
        having: None,
        fields: &[
            of(&["name"], FieldKind::Text),
            of(&["command"], FieldKind::Words),
            of(&["resume"], FieldKind::Text),
        ],
    },
    labels: &[
        ("Name", "Claude"),
        ("Command", "npx -y some-agent --acp"),
        ("Resume", "claude --resume {{session}}"),
    ],
};

pub static SNIPPETS: Shown = Shown {
    id: "snippets",
    title: "Snippets",
    help: "Commands that snippet: in the command palette types at the prompt.",
    list: List {
        path: &["snippets"],
        having: None,
        fields: &[
            of(&["name"], FieldKind::Text),
            of(&["command"], FieldKind::Text),
        ],
    },
    labels: &[("Name", "Disk usage"), ("Command", "ssh {{host}} df -h")],
};

pub static TEXTS: Shown = Shown {
    id: "texts",
    title: "Text Shortcuts",
    help: "Keys that type text in the terminal. \\r is Enter, \\e is Escape, and \\\\ is a backslash.",
    list: List {
        path: &["keybindings"],
        having: Some("send_text"),
        fields: &[
            of(&["key"], FieldKind::Text),
            of(&["send_text"], FieldKind::Escaped),
        ],
    },
    labels: &[
        ("Key", "ctrl-shift-g, or ctrl-a g"),
        ("Text", "git status\\r"),
    ],
};

pub static RULES: Shown = Shown {
    id: "rules",
    title: "Rules",
    help: "Change how a pane looks while all that is set here matches. Later rules win.",
    list: List {
        path: &["appearance", "rules"],
        having: None,
        fields: &[
            of(&["when", "host"], FieldKind::Text),
            of(&["when", "host_tag"], FieldKind::Text),
            of(&["when", "process"], FieldKind::Text),
            of(&["when", "workspace"], FieldKind::Text),
            of(&["when", "os_appearance"], FieldKind::Text),
            of(&["when", "focused"], FieldKind::Flag),
            of(&["profile", "theme"], FieldKind::Text),
            of(&["profile", "inherits"], FieldKind::Text),
        ],
    },
    labels: &[
        ("Host", "prod-web-1"),
        ("Host tag", "prod"),
        ("Program", "vim"),
        ("Folder", "~/work/*"),
        ("System", "dark or light"),
        ("Focused", ""),
        ("Use theme", "null-light"),
        ("Use profile", "default"),
    ],
};

pub static NOTIFICATIONS: Shown = Shown {
    id: "folders",
    title: "Notifications by Folder",
    help: "Other choices for the panes in some folders. Later ones win.",
    list: List {
        path: &["notifications", "workspaces"],
        having: None,
        fields: &[
            of(&["path"], FieldKind::Text),
            of(&["agents"], FieldKind::Flag),
            of(&["long_commands"], FieldKind::Flag),
            of(&["connections"], FieldKind::Flag),
            of(&["programs"], FieldKind::Flag),
            of(&["bell"], FieldKind::Flag),
        ],
    },
    labels: &[
        ("Folder", "~/work/*"),
        ("Agents", ""),
        ("Long commands", ""),
        ("Connections", ""),
        ("Programs", ""),
        ("Bell", ""),
    ],
};

pub struct ListEditor {
    shown: &'static Shown,
    entries: Vec<Entry>,
    draft: Option<Draft>,
    problem: Option<SharedString>,
    /// Has the keyboard while no field does.
    home: FocusHandle,
}

/// The entry that the user is changing or adding.
struct Draft {
    old: Option<(usize, Entry)>,
    fields: Vec<DraftField>,
}

enum DraftField {
    Text(Entity<TextInput>),
    /// `true`, `false` or nothing.
    Flag(String),
    /// Only the file can change it.
    Locked,
}

impl ListEditor {
    pub fn new(shown: &'static Shown, home: FocusHandle, cx: &mut Context<Self>) -> Self {
        cx.observe_global::<Settings>(Self::read).detach();
        let mut this = Self {
            shown,
            entries: Vec::new(),
            draft: None,
            problem: None,
            home,
        };
        this.read(cx);
        this
    }

    fn read(&mut self, cx: &mut Context<Self>) {
        // The form above tells about a mistake in the file.
        if let Ok(entries) = settings::entries(&self.shown.list, cx) {
            self.entries = entries;
        }
        cx.notify();
    }

    fn open(&mut self, index: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        if !self.save(cx) {
            return;
        }
        let old = index.and_then(|index| Some((index, self.entries.get(index)?.clone())));
        let fields = self.shown.list.fields.iter().enumerate();
        let fields: Vec<_> = fields
            .map(|(at, field)| {
                let text = match &old {
                    Some((_, entry)) => entry[at].clone(),
                    None => Some(String::new()),
                };
                match (text, field.kind) {
                    (None, _) => DraftField::Locked,
                    (Some(text), FieldKind::Flag) => DraftField::Flag(text),
                    (Some(text), _) => DraftField::Text(cx.new(|cx| {
                        let mut input = TextInput::new(self.shown.labels[at].1, cx);
                        input.set_text(text, cx);
                        input
                    })),
                }
            })
            .collect();
        let first = fields.iter().find_map(|field| match field {
            DraftField::Text(input) => Some(input.focus_handle(cx)),
            _ => None,
        });
        if let Some(first) = first {
            window.focus(&first, cx);
        }
        self.draft = Some(Draft { old, fields });
        cx.notify();
    }

    /// Saves the entry that is open, if it is different. Returns whether nothing is left to fix.
    pub fn save(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(draft) = &self.draft else {
            return true;
        };
        let fields = draft.fields.iter().zip(self.shown.list.fields);
        let new: Entry = fields
            .map(|(field, of)| match field {
                DraftField::Text(input) => {
                    let text = input.read(cx).text();
                    let is_exact = of.kind == FieldKind::Escaped;
                    Some(if is_exact { text } else { text.trim() }.to_owned())
                }
                DraftField::Flag(text) => Some(text.clone()),
                DraftField::Locked => None,
            })
            .collect();
        let is_same = match &draft.old {
            Some((_, old)) => *old == new,
            None => new.iter().flatten().all(String::is_empty),
        };
        if !is_same {
            let old = draft.old.as_ref().map(|(index, entry)| (*index, entry));
            let result = settings::save_entry(&self.shown.list, old, Some(&new), cx);
            if !self.tell(result, cx) {
                return false;
            }
        }
        self.draft = None;
        self.problem = None;
        cx.notify();
        true
    }

    /// Returns whether it worked.
    fn tell(&mut self, result: Result<(), String>, cx: &mut Context<Self>) -> bool {
        let is_done = result.is_ok();
        self.problem = result.err().map(|problem| {
            problem
                .trim_start_matches("config.toml: ")
                .to_owned()
                .into()
        });
        cx.notify();
        is_done
    }

    fn remove(&mut self, index: usize, cx: &mut Context<Self>) {
        // The places of the others change.
        if !self.save(cx) {
            return;
        }
        let Some(entry) = self.entries.get(index).cloned() else {
            return;
        };
        let result = settings::save_entry(&self.shown.list, Some((index, &entry)), None, cx);
        self.tell(result, cx);
    }

    fn cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.draft = None;
        self.problem = None;
        window.focus(&self.home, cx);
        cx.notify();
    }

    /// What is set, such as "Host: db · Use theme: null-light".
    fn summary(&self, entry: &Entry) -> String {
        let fields = self.shown.labels.iter().zip(entry);
        let set = fields.filter_map(|((label, _), text)| match text.as_deref() {
            Some("") => None,
            Some("true") => Some(format!("{label}: on")),
            Some("false") => Some(format!("{label}: off")),
            Some(text) => Some(format!("{label}: {text}")),
            None => Some(format!("{label}: in config.toml")),
        });
        let set: Vec<_> = set.collect();
        match set.is_empty() {
            true => "Nothing set".into(),
            false => set.join(" · "),
        }
    }

    fn form(&self, draft: &Draft, shades: &Shades, cx: &mut Context<Self>) -> AnyElement {
        let id = self.shown.id;
        let fields = draft.fields.iter().zip(self.shown.labels).enumerate();
        let fields = fields.map(|(at, (value, (label, _)))| match value {
            DraftField::Text(input) => field(label, input.clone(), shades)
                .debug_selector(move || format!("{id}-field-{at}"))
                .into_any_element(),
            DraftField::Locked => div()
                .flex()
                .gap(px(10.))
                .child(text(12.5, shades.muted, *label).flex_none().w(px(90.)))
                .child(text(12.5, shades.muted, "Set in config.toml"))
                .into_any_element(),
            DraftField::Flag(chosen) => {
                let choices = [("", "Not set"), ("true", "On"), ("false", "Off")];
                let choices = choices.map(|(value, name)| {
                    let is_chosen = chosen == value;
                    let selector = SharedString::from(format!("{id}-field-{at}-{name}"));
                    button(selector.clone(), name, shades)
                        .role(Role::RadioButton)
                        .aria_label(format!("{label}: {name}"))
                        .aria_selected(is_chosen)
                        .debug_selector(move || selector.to_string())
                        .when(is_chosen, |button| {
                            button
                                .bg(shades.accent)
                                .border_color(shades.accent)
                                .text_color(shades.background)
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(draft) = &mut this.draft {
                                draft.fields[at] = DraftField::Flag(value.into());
                            }
                            cx.notify();
                        }))
                });
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(text(12.5, shades.muted, *label).flex_none().w(px(94.)))
                    .children(choices)
                    .into_any_element()
            }
        });
        let fields: Vec<_> = fields.collect();
        let problem = self.problem.clone().map(|problem| {
            text(11.5, shades.red, problem)
                .debug_selector(|| "entry-problem".into())
                .whitespace_normal()
        });
        let keys = cx.listener(|this, event: &KeyDownEvent, window, cx| {
            match event.keystroke.key.as_str() {
                "enter" => {
                    if this.save(cx) {
                        window.focus(&this.home, cx);
                    }
                }
                "escape" => this.cancel(window, cx),
                _ => return,
            }
            // Escape would close the settings.
            cx.stop_propagation();
        });
        card(shades)
            .flex_none()
            .gap(px(8.))
            .on_key_down(keys)
            .children(fields)
            .children(problem)
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap(px(8.))
                    .child(
                        button("entry-cancel", "Cancel", shades)
                            .on_click(cx.listener(|this, _, window, cx| this.cancel(window, cx))),
                    )
                    .child(
                        main_button("entry-save", "Save", shades)
                            .debug_selector(|| "entry-save".into())
                            .on_click(cx.listener(|this, _, window, cx| {
                                if this.save(cx) {
                                    window.focus(&this.home, cx);
                                }
                            })),
                    ),
            )
            .into_any_element()
    }
}

impl Render for ListEditor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let shades = Shades::new(&terminal_view::appearance(cx).colors);
        let id = self.shown.id;
        let open = self.draft.as_ref();
        let open_at = open.and_then(|draft| draft.old.as_ref().map(|(index, _)| *index));
        let mut rows = Vec::new();
        for (index, entry) in self.entries.iter().enumerate() {
            if let Some(draft) = open.filter(|_| open_at == Some(index)) {
                rows.push(self.form(draft, &shades, cx));
                continue;
            }
            let summary = self.summary(entry);
            let edit = button((id, index), "Edit", &shades)
                .aria_label(format!("Edit {summary}"))
                .debug_selector(move || format!("{id}-edit-{index}"))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.open(Some(index), window, cx);
                }));
            let remove = button(
                SharedString::from(format!("{id}-remove-{index}")),
                "Remove",
                &shades,
            )
            .aria_label(format!("Remove {summary}"))
            .debug_selector(move || format!("{id}-remove-{index}"))
            .on_click(cx.listener(move |this, _, _, cx| this.remove(index, cx)));
            let row = div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(8.))
                .py(px(8.))
                .border_b_1()
                .border_color(shades.border)
                .child(
                    text(12.5, shades.foreground, summary)
                        .flex_1()
                        .min_w_0()
                        .whitespace_normal(),
                )
                .child(edit)
                .child(remove);
            rows.push(row.into_any_element());
        }
        let is_new = open.is_some() && open_at.is_none();
        if let Some(draft) = open.filter(|_| is_new) {
            rows.push(self.form(draft, &shades, cx));
        }
        let none = rows
            .is_empty()
            .then(|| text(12., shades.muted, "None yet").py(px(4.)));
        // With a form open, that one shows it.
        let problem = self.problem.clone().filter(|_| open.is_none());
        let problem = problem.map(|problem| text(11.5, shades.red, problem).whitespace_normal());
        div()
            .flex()
            .flex_col()
            .flex_none()
            .gap(px(6.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .child(
                        text(14., shades.foreground, self.shown.title)
                            .font_weight(FontWeight::SEMIBOLD),
                    )
                    .child(
                        button(id, "Add", &shades)
                            .aria_label(format!("Add to {}", self.shown.title))
                            .debug_selector(move || format!("{id}-add"))
                            .ml_auto()
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open(None, window, cx);
                            })),
                    ),
            )
            .child(text(11.5, shades.muted, self.shown.help).whitespace_normal())
            .children(rows)
            .children(none)
            .children(problem)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_field_has_a_label() {
        for shown in [&AGENTS, &SNIPPETS, &TEXTS, &RULES, &NOTIFICATIONS] {
            assert_eq!(shown.labels.len(), shown.list.fields.len(), "{}", shown.id);
        }
    }
}
