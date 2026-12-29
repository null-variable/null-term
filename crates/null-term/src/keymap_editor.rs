//! The page of the settings that shows every action with its keys and changes them.

use crate::{
    chrome::{RADIUS, Shades, button, text},
    keymap,
    palette::matches,
    settings::{self, Settings},
};
use config::{Command, Config, KeyBinding};
use gpui::{
    App, AppContext, Context, Entity, FontWeight, InteractiveElement, IntoElement, Keystroke,
    ParentElement, Render, Role, SharedString, StatefulInteractiveElement, Styled, Subscription,
    Task, Window, div, px,
};
use std::time::Duration;
use terminal_view::{TextChanged, TextInput};

/// Leaves the key to the program.
const NONE: &str = "none";
/// How long another key can follow, which is also how long GPUI waits for one.
pub const NEXT_KEY: Duration = Duration::from_secs(1);

pub struct KeymapEditor {
    search: Entity<TextInput>,
    rows: Vec<Row>,
    recording: Option<Recording>,
    /// Why the key of the action was not changed.
    problem: Option<(&'static str, SharedString)>,
}

/// Listens for the new keys of an action.
struct Recording {
    action: &'static str,
    /// More than one for a sequence, such as `ctrl-a c`.
    keys: Vec<Keystroke>,
    _listener: Subscription,
    /// Saves the keys once no other follows.
    _end: Option<Task<()>>,
}

struct Row {
    action: &'static str,
    title: &'static str,
    keys: Vec<String>,
    /// Whether the file changes something about it.
    is_changed: bool,
}

impl KeymapEditor {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| TextInput::new("Search actions and keys", cx));
        cx.subscribe(&search, |_, _, _: &TextChanged, cx| cx.notify())
            .detach();
        cx.observe_global::<Settings>(|this, cx| {
            this.rows = rows(cx);
            cx.notify();
        })
        .detach();
        Self {
            search,
            rows: rows(cx),
            recording: None,
            problem: None,
        }
    }

    fn record(&mut self, action: &'static str, window: &Window, cx: &mut Context<Self>) {
        if !self.finish(cx) {
            return;
        }
        self.problem = None;
        let (this, here) = (cx.weak_entity(), window.window_handle());
        // Before the shortcuts, as the key may be one already.
        let keys = cx.intercept_keystrokes(move |event, window, cx| {
            if window.window_handle() != here || event.keystroke.is_modifier_key() {
                return;
            }
            cx.stop_propagation();
            let keystroke = event.keystroke.clone();
            let _ = this.update(cx, |this, cx| this.take(keystroke, cx));
        });
        self.recording = Some(Recording {
            action,
            keys: Vec::new(),
            _listener: keys,
            _end: None,
        });
        cx.notify();
    }

    fn take(&mut self, keystroke: Keystroke, cx: &mut Context<Self>) {
        let Some(recording) = &mut self.recording else {
            return;
        };
        let action = recording.action;
        let is_first = recording.keys.is_empty();
        let has_modifier = keystroke.modifiers.modified();
        let result = match keystroke.key.as_str() {
            "escape" if !has_modifier => Ok(()),
            "backspace" | "delete" if is_first && !has_modifier => change(action, None, cx),
            // After the first key, the program does not get the next one anyway.
            _ if is_first && types(&keystroke) => {
                Err("Use a key with a modifier, or one like F5".into())
            }
            _ => {
                recording.keys.push(keystroke);
                recording._end = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(NEXT_KEY).await;
                    let _ = this.update(cx, |this, cx| this.finish(cx));
                }));
                cx.notify();
                return;
            }
        };
        self.recording = None;
        self.tell(action, result, cx);
    }

    /// Saves the keys pressed so far without waiting for more. Returns whether that worked.
    pub fn finish(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(recording) = self.recording.take() else {
            return true;
        };
        cx.notify();
        if recording.keys.is_empty() {
            return true;
        }
        let os = cx.platform_info().os;
        let keys: Vec<_> = recording.keys.iter().map(|key| key.unparse(os)).collect();
        let result = change(recording.action, Some(keys.join(" ")), cx);
        let is_saved = result.is_ok();
        self.tell(recording.action, result, cx);
        is_saved
    }

    fn tell(&mut self, action: &'static str, result: Result<(), String>, cx: &mut Context<Self>) {
        self.problem = result.err().map(|problem| {
            let problem = problem.trim_start_matches("config.toml: ").to_owned();
            (action, problem.into())
        });
        cx.notify();
    }
}

/// Whether the key would no longer type or edit text in the terminal.
fn types(keystroke: &Keystroke) -> bool {
    let modifiers = keystroke.modifiers;
    if modifiers.control || modifiers.alt || modifiers.platform {
        return false;
    }
    let key = keystroke.key.as_str();
    let is_function_key =
        key.len() > 1 && (key.strip_prefix('f')).is_some_and(|number| number.parse::<u8>().is_ok());
    // Shift+Insert and the like are free, but Shift+A is not.
    let is_free = modifiers.shift && key.chars().count() > 1 && key != "space";
    !is_function_key && !is_free
}

/// As GPUI writes it, so that `shift-cmd-d` is the same as `cmd-shift-d`.
fn normal(key: &str, cx: &App) -> String {
    let os = cx.platform_info().os;
    let parts = key.split_whitespace().map(|part| {
        let parsed = Keystroke::parse_with_os(part, os);
        parsed.map_or_else(|_| part.to_owned(), |parsed| parsed.unparse(os))
    });
    parts.collect::<Vec<_>>().join(" ")
}

/// The default bindings and those of the user, with their keys written the same way.
fn bindings(cx: &App) -> (Vec<KeyBinding>, Vec<KeyBinding>) {
    let default = Config::default().keybindings;
    let mut all = settings::key_bindings(cx).unwrap_or_else(|| default.clone());
    for binding in &mut all {
        binding.key = normal(&binding.key, cx);
    }
    let own = all.split_off(default.len());
    (all, own)
}

fn runs(binding: &KeyBinding, action: &str) -> bool {
    matches!(&binding.command, Command::Action(name) if name == action)
}

/// What the key does. The last binding wins.
fn at<'a>(key: &str, default: &'a [KeyBinding], own: &'a [KeyBinding]) -> Option<&'a KeyBinding> {
    own.iter()
        .rev()
        .chain(default.iter().rev())
        .find(|binding| binding.key == key)
}

fn rows(cx: &App) -> Vec<Row> {
    let (default, own) = bindings(cx);
    let row = |(action, title)| {
        let mut keys: Vec<String> = Vec::new();
        for binding in default.iter().chain(&own) {
            let wins = at(&binding.key, &default, &own).is_some_and(|it| runs(it, action));
            if wins && !keys.contains(&binding.key) {
                keys.push(binding.key.clone());
            }
        }
        let is_changed = own
            .iter()
            .any(|binding| runs(binding, action) || frees(binding, action, &default));
        Row {
            action,
            title,
            keys,
            is_changed,
        }
    };
    keymap::titles().map(row).collect()
}

/// Whether the binding only takes a default key away from the action.
fn frees(binding: &KeyBinding, action: &str, default: &[KeyBinding]) -> bool {
    let mut default = default.iter();
    runs(binding, NONE) && default.any(|it| it.key == binding.key && runs(it, action))
}

/// Gives the action this key instead of all others, or none at all.
fn change(action: &str, key: Option<String>, cx: &mut App) -> Result<(), String> {
    let (default, own) = bindings(cx);
    let key = key.map(|key| normal(&key, cx));
    let mut adds = Vec::new();
    for binding in default.iter().filter(|binding| runs(binding, action)) {
        // Another action that has the key by now keeps it.
        let now = at(&binding.key, &default, &own);
        let is_ours = now.is_some_and(|now| runs(now, action) || runs(now, NONE));
        if is_ours && key.as_ref() != Some(&binding.key) {
            adds.push((binding.key.clone(), NONE.to_owned()));
        }
    }
    if let Some(key) = key {
        let others: Vec<_> = own
            .iter()
            .filter(|binding| !runs(binding, action) && !frees(binding, action, &default))
            .cloned()
            .collect();
        // A default key only has to be free again.
        if !at(&key, &default, &others).is_some_and(|binding| runs(binding, action)) {
            adds.push((key, action.to_owned()));
        }
    }
    save(action, &default, &adds, cx)
}

fn reset(action: &str, cx: &mut App) -> Result<(), String> {
    let (default, _) = bindings(cx);
    save(action, &default, &[], cx)
}

/// Takes out what the file says about the keys of the action, and then adds these.
fn save(
    action: &str,
    default: &[KeyBinding],
    adds: &[(String, String)],
    cx: &mut App,
) -> Result<(), String> {
    let freed = default.iter().filter(|binding| runs(binding, action));
    let freed: Vec<_> = freed.map(|binding| binding.key.clone()).collect();
    settings::save_keys(
        |key, name, cx| name == action || name == NONE && freed.contains(&normal(key, cx)),
        adds,
        cx,
    )
}

impl Render for KeymapEditor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let shades = Shades::new(&terminal_view::appearance(cx).colors);
        let os = cx.platform_info().os;
        let shown = |key: &str| {
            let parts = key.split_whitespace().map(|part| {
                let parsed = Keystroke::parse_with_os(part, os);
                parsed.map_or_else(|_| part.to_owned(), |it| it.display(os).to_string())
            });
            parts.collect::<Vec<_>>().join(" ")
        };
        let query = self.search.read(cx).text().to_owned();
        let mut rows = Vec::new();
        for row in &self.rows {
            let keys: Vec<_> = row.keys.iter().map(|key| shown(key)).collect();
            let searched = format!("{} {} {}", row.title, row.keys.join(" "), keys.join(" "));
            if !matches(&searched, &query) {
                continue;
            }
            let action = row.action;
            let recording = self.recording.as_ref().filter(|it| it.action == action);
            let is_recorded = recording.is_some();
            let hint = recording.map(|recording| {
                let pressed = recording.keys.iter().map(|key| key.display(os).to_string());
                let pressed: Vec<_> = pressed.collect();
                let hint = match pressed.is_empty() {
                    true => "Press a key · Esc cancels · Backspace removes".to_owned(),
                    false => format!("{} · Add a key or wait", pressed.join(" ")),
                };
                text(11.5, shades.accent, hint).debug_selector(|| "key-hint".into())
            });
            let keys = keys.into_iter().filter(|_| !is_recorded).map(|key| {
                text(11.5, shades.foreground, key)
                    .px(px(6.))
                    .py(px(1.))
                    .rounded(px(RADIUS))
                    .border_1()
                    .border_color(shades.border)
                    .bg(shades.raised)
            });
            let accent = shades.accent;
            let reset = row.is_changed.then(|| {
                text(11.5, shades.muted, "Reset")
                    .id(SharedString::from(format!("key-reset-{action}")))
                    .role(Role::Button)
                    .aria_label(format!("Reset {}", row.title))
                    .debug_selector(move || format!("key-reset-{action}"))
                    .cursor_pointer()
                    .hover(move |reset| reset.text_color(accent))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !this.finish(cx) {
                            return;
                        }
                        let result = reset(action, cx);
                        this.tell(action, result, cx);
                    }))
            });
            let problem = self.problem.as_ref().filter(|(at, _)| *at == action);
            let problem = problem.map(|(_, problem)| {
                text(11.5, shades.red, problem.clone())
                    .debug_selector(|| "key-problem".into())
                    .whitespace_normal()
            });
            let change = button(
                SharedString::from(format!("key-{action}")),
                "Change",
                &shades,
            )
            .aria_label(format!("Change the key of {}", row.title))
            .debug_selector(move || format!("key-{action}"))
            .on_click(cx.listener(move |this, _, window, cx| this.record(action, window, cx)));
            rows.push(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(8.))
                    .py(px(6.))
                    .border_b_1()
                    .border_color(shades.border)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .child(text(12.5, shades.foreground, row.title))
                            .children(problem),
                    )
                    .children(reset)
                    .children(hint)
                    .children(keys)
                    .child(change),
            );
        }
        let none = rows
            .is_empty()
            .then(|| text(12., shades.muted, "No matches"));
        div()
            .flex()
            .flex_col()
            .flex_none()
            .child(
                text(14., shades.foreground, "Shortcuts")
                    .pb(px(8.))
                    .font_weight(FontWeight::SEMIBOLD),
            )
            .child(
                div()
                    .debug_selector(|| "key-search".into())
                    .flex_none()
                    .h(px(28.))
                    .mb(px(6.))
                    .px(px(8.))
                    .py(px(4.))
                    .rounded(px(RADIUS))
                    .border_1()
                    .border_color(shades.border)
                    .bg(shades.background)
                    .child(self.search.clone()),
            )
            .children(rows)
            .children(none)
    }
}
