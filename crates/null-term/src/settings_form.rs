//! The pages of the settings that are made from the schema of `config.toml`.

use crate::{
    chrome::{RADIUS, Shades, button, group, rows_in_box, text},
    font_picker::{FontPicker, FontPickerEvent},
    keymap_editor::KeymapEditor,
    settings::{self, Settings},
    settings_list::ListEditor,
    settings_screen::{PAGE_WIDTH, Page},
};
use config::{Kind, Setting};
use gpui::{
    AppContext, Context, Div, Entity, FocusHandle, Focusable, InteractiveElement, IntoElement,
    KeyDownEvent, ParentElement, PathPromptOptions, Render, Role, SharedString,
    StatefulInteractiveElement, Styled, Subscription, Window, div, prelude::FluentBuilder, px, rgb,
};
use std::collections::HashMap;
use terminal_view::TextInput;

/// Settings that hold the path of a file.
const FILES: [&str; 3] = ["background.image", "teleport.tsh_path", "terminal.shell"];
/// Settings that hold the name of a font, or of several.
const FONTS: [&str; 5] = [
    "font.family",
    "font.bold_family",
    "font.italic_family",
    "font.bold_italic_family",
    "font.fallback",
];
const PROFILE: &str = "appearance.profile";
const CONTROL_WIDTH: f32 = 300.;

pub struct SettingsForm {
    page: Page,
    settings: Vec<Setting>,
    /// Why `settings` could not be read.
    broken: Option<SharedString>,
    /// For the settings that are typed, by their `id`.
    fields: HashMap<String, Field>,
    /// Why the setting with this `id` was not saved.
    problem: Option<(String, SharedString)>,
    /// Of the page, below its settings.
    list: Option<Entity<ListEditor>>,
    keymap: Option<Entity<KeymapEditor>>,
    /// The name for a new profile, or the new name of the one in use.
    profile_name: Entity<TextInput>,
    profile_step: ProfileStep,
    /// The fonts for the setting with this `id`.
    fonts: Option<(String, Entity<FontPicker>)>,
    /// Has the keyboard while no field does.
    home: FocusHandle,
}

#[derive(Clone, Copy, PartialEq)]
enum ProfileStep {
    /// Nothing but the field for a new one.
    Add,
    Rename,
    /// The next click deletes it.
    Delete,
}

struct Field {
    input: Entity<TextInput>,
    /// What the file has. The user typed something if `input` has another text.
    saved: String,
    _blur: Subscription,
}

impl SettingsForm {
    pub fn new(home: FocusHandle, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe_global_in::<Settings>(window, Self::read)
            .detach();
        let mut this = Self {
            page: Page::General,
            settings: Vec::new(),
            broken: None,
            fields: HashMap::new(),
            problem: None,
            list: None,
            keymap: None,
            profile_name: cx.new(|cx| TextInput::new("New profile", cx)),
            profile_step: ProfileStep::Add,
            fonts: None,
            home,
        };
        this.show(Page::General, window, cx);
        this
    }

    pub fn show(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        self.page = page;
        self.problem = None;
        self.fonts = None;
        self.reset_profile_step(cx);
        let home = self.home.clone();
        let list = page.list();
        self.list = list.map(|shown| cx.new(|cx| ListEditor::new(shown, home, cx)));
        self.keymap = (page == Page::Keymap).then(|| cx.new(KeymapEditor::new));
        self.read(window, cx);
    }

    /// Has the page follow the file. What the user is typing stays.
    fn read(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // The theme editor changes the settings with every move of the mouse.
        if self.page == Page::ThemeEditor {
            return;
        }
        match settings::all(cx) {
            Ok(settings) => {
                let was_in_use = self.profile_in_use().map(str::to_owned);
                self.settings = settings;
                // The step was about another profile.
                if self.profile_step != ProfileStep::Add
                    && self.profile_in_use() != was_in_use.as_deref()
                {
                    self.reset_profile_step(cx);
                }
                self.broken = None;
            }
            Err(problem) => self.broken = Some(problem.into()),
        }
        for setting in &self.settings {
            if matches!(setting.kind, Kind::Switch | Kind::Choice(_)) {
                continue;
            }
            let id = setting.id();
            if let Some(field) = self.fields.get_mut(&id) {
                let was_typed = field.input.read(cx).text() != field.saved;
                field.saved.clone_from(&setting.text);
                if !was_typed {
                    let text = setting.text.clone();
                    field.input.update(cx, |input, cx| input.set_text(text, cx));
                }
                continue;
            }
            let input = cx.new(|cx| {
                let mut input = TextInput::new("Not set", cx);
                input.set_text(setting.text.clone(), cx);
                input
            });
            let focus = input.focus_handle(cx);
            let blur = cx.on_blur(&focus, window, |this, _, cx| {
                this.save_typed(cx);
            });
            let field = Field {
                input,
                saved: setting.text.clone(),
                _blur: blur,
            };
            self.fields.insert(id, field);
        }
        cx.notify();
    }

    /// For going to another page or closing the settings. Returns whether nothing is left to fix.
    pub fn save_all(&mut self, cx: &mut Context<Self>) -> bool {
        let (list, keymap) = (self.list.clone(), self.keymap.clone());
        self.save_typed(cx)
            && keymap.is_none_or(|keymap| keymap.update(cx, KeymapEditor::finish))
            && list.is_none_or(|list| list.update(cx, ListEditor::save))
    }

    /// Saves what the user typed. Returns whether nothing is left that could not be saved.
    fn save_typed(&mut self, cx: &mut Context<Self>) -> bool {
        let typed: Vec<_> = self
            .settings
            .iter()
            .filter_map(|setting| {
                let field = self.fields.get(&setting.id())?;
                let text = field.input.read(cx).text();
                (text != field.saved).then(|| (setting.clone(), text.to_owned()))
            })
            .collect();
        typed
            .into_iter()
            .all(|(setting, text)| self.save(&setting, Some(&text), cx))
    }

    /// Without text, the default applies again.
    fn save(&mut self, setting: &Setting, text: Option<&str>, cx: &mut Context<Self>) -> bool {
        let result = settings::save_setting(setting, text, cx);
        let is_saved = result.is_ok();
        if is_saved {
            // Has the field show the value as it was read, like `4` for `4.0`.
            if let Some(field) = self.fields.get_mut(&setting.id()) {
                field.saved = field.input.read(cx).text().to_owned();
            }
        }
        self.tell(setting.id(), result, cx);
        is_saved
    }

    fn tell(&mut self, id: String, result: Result<(), String>, cx: &mut Context<Self>) {
        self.problem = result.err().map(|problem| {
            let problem = problem.trim_start_matches("config.toml: ").to_owned();
            (id, problem.into())
        });
        cx.notify();
    }

    fn profile_in_use(&self) -> Option<&str> {
        let setting = self.settings.iter().find(|it| it.id() == PROFILE)?;
        Some(&setting.text)
    }

    /// Adds a profile with the typed name, or gives that name to the one in use.
    fn save_profile_name(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // What was typed belongs to the profile in use until now.
        if !self.save_typed(cx) {
            return;
        }
        let name = self.profile_name.read(cx).text().to_owned();
        let result = match self.profile_step {
            ProfileStep::Rename if self.profile_in_use() == Some(name.trim()) => Ok(()),
            ProfileStep::Rename => settings::rename_profile(&name, cx),
            ProfileStep::Add | ProfileStep::Delete => settings::add_profile(&name, cx),
        };
        if result.is_ok() {
            self.leave_profile_name(window, cx);
        }
        self.tell(PROFILE.into(), result, cx);
    }

    fn start_renaming(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.profile_in_use().unwrap_or_default().to_owned();
        self.profile_name
            .update(cx, |input, cx| input.set_text(name, cx));
        self.profile_step = ProfileStep::Rename;
        self.problem.take_if(|(at, _)| at == PROFILE);
        window.focus(&self.profile_name.focus_handle(cx), cx);
        cx.notify();
    }

    /// The first click only asks.
    fn delete_profile(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.profile_step != ProfileStep::Delete {
            self.profile_step = ProfileStep::Delete;
            cx.notify();
            return;
        }
        // Otherwise, it would end up in the profile that is used next.
        if !self.save_typed(cx) {
            return;
        }
        let result = settings::remove_profile(cx);
        self.leave_profile_name(window, cx);
        self.tell(PROFILE.into(), result, cx);
    }

    fn reset_profile_step(&mut self, cx: &mut Context<Self>) {
        self.profile_step = ProfileStep::Add;
        self.profile_name
            .update(cx, |input, cx| input.set_text(String::new(), cx));
    }

    fn leave_profile_name(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.reset_profile_step(cx);
        self.problem.take_if(|(at, _)| at == PROFILE);
        window.focus(&self.home, cx);
        cx.notify();
    }

    /// Shows the fonts below the setting, or hides them again.
    fn toggle_fonts(&mut self, setting: &Setting, window: &mut Window, cx: &mut Context<Self>) {
        let id = setting.id();
        if self.fonts.take_if(|(at, _)| *at == id).is_some() {
            window.focus(&self.home, cx);
            cx.notify();
            return;
        }
        let current = setting.text.clone();
        let fonts = cx.new(|cx| FontPicker::new(&current, window, cx));
        cx.subscribe_in(&fonts, window, |this, _, event, window, cx| {
            let Some((id, _)) = this.fonts.take() else {
                return;
            };
            window.focus(&this.home, cx);
            cx.notify();
            let FontPickerEvent::Chosen(name) = event else {
                return;
            };
            let setting = this.settings.iter().find(|it| it.id() == id);
            let Some(setting) = setting.cloned() else {
                return;
            };
            let text = if setting.kind == Kind::Texts {
                let mut names = config::split_texts(&setting.text).unwrap_or_default();
                if names.iter().any(|it| it == name.as_ref()) {
                    return;
                }
                names.push(name.to_string());
                config::join_texts(names.iter().map(String::as_str))
            } else {
                name.to_string()
            };
            this.choose(&setting, Some(&text), cx);
        })
        .detach();
        self.fonts = Some((id, fonts));
        cx.notify();
    }

    /// For a click, which leaves the field that has the keyboard as it is.
    fn choose(&mut self, setting: &Setting, text: Option<&str>, cx: &mut Context<Self>) {
        if text.is_none() {
            self.take_back(&setting.id(), cx);
        }
        // Another profile would get what was typed for this one.
        if self.save_typed(cx) {
            self.save(setting, text, cx);
        }
    }

    fn take_back(&mut self, id: &str, cx: &mut Context<Self>) {
        self.problem.take_if(|(at, _)| at == id);
        if let Some(field) = self.fields.get(id) {
            let saved = field.saved.clone();
            field
                .input
                .update(cx, |input, cx| input.set_text(saved, cx));
        }
        cx.notify();
    }

    fn choose_file(&mut self, setting: Setting, cx: &mut Context<Self>) {
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Choose".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(files))) = chosen.await else {
                return;
            };
            let Some(file) = files.first().and_then(|file| file.to_str()) else {
                return;
            };
            let _ = this.update(cx, |this, cx| this.choose(&setting, Some(file), cx));
        })
        .detach();
    }

    fn row(&self, setting: &Setting, shades: &Shades, cx: &mut Context<Self>) -> Div {
        let id = setting.id();
        let label = title(&id, &setting.name);
        let problem = self.problem.as_ref().filter(|(at, _)| *at == id);
        let problem = problem.map(|(_, problem)| {
            text(11.5, shades.red, problem.clone())
                .debug_selector(|| "setting-problem".into())
                .whitespace_normal()
        });
        let reset = setting.is_set.then(|| {
            let (setting, selector) = (setting.clone(), format!("reset-{id}"));
            let accent = shades.accent;
            text(11.5, shades.muted, "Reset")
                .id(SharedString::from(selector.clone()))
                .role(Role::Button)
                .aria_label(format!("Reset {label}"))
                .debug_selector(move || selector)
                .flex_none()
                .cursor_pointer()
                .hover(move |reset| reset.text_color(accent))
                .on_click(cx.listener(move |this, _, _, cx| this.choose(&setting, None, cx)))
        });
        let help = (!setting.help.is_empty())
            .then(|| text(12., shades.muted, setting.help.clone()).whitespace_normal());
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(24.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap(px(4.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(10.))
                            .child(text(13., shades.foreground, label.clone()))
                            .children(reset),
                    )
                    .children(help)
                    .children(problem),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .flex_wrap()
                    .items_center()
                    .justify_end()
                    .gap(px(6.))
                    .w(px(CONTROL_WIDTH))
                    .children(self.control(setting, label, shades, cx)),
            )
    }

    fn control(
        &self,
        setting: &Setting,
        label: String,
        shades: &Shades,
        cx: &mut Context<Self>,
    ) -> Vec<gpui::AnyElement> {
        let id = setting.id();
        match &setting.kind {
            Kind::Switch => {
                let on = setting.text == "true";
                let (setting, selector) = (setting.clone(), format!("setting-{id}"));
                let knob = div().size(px(12.)).rounded(px(RADIUS)).bg(if on {
                    shades.background
                } else {
                    shades.muted
                });
                let switch = div()
                    .id(SharedString::from(selector.clone()))
                    .role(Role::Switch)
                    .aria_label(label)
                    .aria_toggled(on.into())
                    .debug_selector(move || selector)
                    .flex()
                    .items_center()
                    .w(px(32.))
                    .h(px(18.))
                    .px(px(2.))
                    .rounded(px(RADIUS))
                    .border_1()
                    .border_color(if on { shades.accent } else { shades.border })
                    .bg(if on { shades.accent } else { shades.background })
                    .when(on, |switch| switch.justify_end())
                    .cursor_pointer()
                    .child(knob)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let text = if on { "false" } else { "true" };
                        this.choose(&setting, Some(text), cx);
                    }));
                vec![switch.into_any_element()]
            }
            Kind::Choice(names) => {
                let mut choices: Vec<_> = names
                    .iter()
                    .map(|name| {
                        let is_chosen = *name == setting.text;
                        let (setting, name) = (setting.clone(), name.clone());
                        let selector = format!("setting-{id}-{name}");
                        // The names of profiles are the user's.
                        let shown = match self.page {
                            Page::Appearance if setting.name == "profile" => name.clone(),
                            _ => self::label(&name),
                        };
                        button(SharedString::from(selector.clone()), shown, shades)
                            .role(Role::RadioButton)
                            .aria_selected(is_chosen)
                            .debug_selector(move || selector)
                            .when(is_chosen, |button| {
                                button
                                    .bg(shades.accent)
                                    .border_color(shades.accent)
                                    .text_color(shades.background)
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.choose(&setting, Some(&name), cx);
                            }))
                            .into_any_element()
                    })
                    .collect();
                if id == PROFILE {
                    if setting.text != config::DEFAULT_PROFILE
                        && self.profile_step != ProfileStep::Rename
                    {
                        choices.push(self.profile_buttons(shades, cx));
                    }
                    choices.push(self.profile_name_field(shades, cx));
                }
                choices
            }
            kind => {
                let Some(field) = self.fields.get(&id) else {
                    return Vec::new();
                };
                let color = (*kind == Kind::Color)
                    .then(|| config::parse_color(field.input.read(cx).text()))
                    .flatten()
                    .map(|color| {
                        div()
                            .flex_none()
                            .size(px(18.))
                            .rounded(px(RADIUS))
                            .border_1()
                            .border_color(shades.border)
                            .bg(rgb(color))
                            .into_any_element()
                    });
                let file = FILES.contains(&&*id).then(|| {
                    let (setting, selector) = (setting.clone(), format!("choose-{id}"));
                    button(SharedString::from(selector.clone()), "Choose…", shades)
                        .debug_selector(move || selector)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.choose_file(setting.clone(), cx);
                        }))
                        .into_any_element()
                });
                let fonts = FONTS.contains(&&*id).then(|| {
                    let (setting, selector) = (setting.clone(), format!("choose-{id}"));
                    let is_open = self.fonts.as_ref().is_some_and(|(at, _)| *at == id);
                    button(SharedString::from(selector.clone()), "Choose…", shades)
                        .aria_label(format!("Choose {label}"))
                        .aria_expanded(is_open)
                        .debug_selector(move || selector)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.toggle_fonts(&setting, window, cx);
                        }))
                        .into_any_element()
                });
                let selector = format!("setting-{id}");
                let keys = cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                    match event.keystroke.key.as_str() {
                        "enter" => {
                            this.save_typed(cx);
                        }
                        "escape" => {
                            this.take_back(&id, cx);
                            window.focus(&this.home, cx);
                        }
                        _ => return,
                    }
                    // Escape would close the settings.
                    cx.stop_propagation();
                });
                let input = div()
                    .debug_selector(move || selector)
                    .flex_1()
                    .min_w_0()
                    .px(px(8.))
                    .py(px(4.))
                    .rounded(px(RADIUS))
                    .border_1()
                    .border_color(shades.border)
                    .bg(shades.background)
                    .on_key_down(keys)
                    .child(div().h(px(18.)).child(field.input.clone()));
                let input = Some(input.into_any_element());
                let input = color.into_iter().chain(input);
                input.chain(file).chain(fonts).collect()
            }
        }
    }

    /// For the profile in use.
    fn profile_buttons(&self, shades: &Shades, cx: &mut Context<Self>) -> gpui::AnyElement {
        let rename = button("profile-rename", "Rename", shades)
            .aria_label("Rename the profile in use")
            .debug_selector(|| "profile-rename".into())
            .on_click(cx.listener(|this, _, window, cx| this.start_renaming(window, cx)));
        let label = match self.profile_step {
            ProfileStep::Delete => "Really Delete",
            ProfileStep::Add | ProfileStep::Rename => "Delete",
        };
        let delete = button("profile-delete", label, shades)
            .aria_label(format!("{label} the profile in use"))
            .debug_selector(|| "profile-delete".into())
            .text_color(shades.red)
            .on_click(cx.listener(|this, _, window, cx| this.delete_profile(window, cx)));
        div()
            .flex()
            .justify_end()
            .gap(px(6.))
            .w_full()
            .child(rename)
            .child(delete)
            .into_any_element()
    }

    fn profile_name_field(&self, shades: &Shades, cx: &mut Context<Self>) -> gpui::AnyElement {
        let keys = cx.listener(|this, event: &KeyDownEvent, window, cx| {
            match event.keystroke.key.as_str() {
                "enter" => this.save_profile_name(window, cx),
                "escape" => this.leave_profile_name(window, cx),
                _ => return,
            }
            // Escape would close the settings.
            cx.stop_propagation();
        });
        let input = div()
            .debug_selector(|| "profile-name".into())
            .flex_1()
            .min_w_0()
            .px(px(8.))
            .py(px(4.))
            .rounded(px(RADIUS))
            .border_1()
            .border_color(shades.border)
            .bg(shades.background)
            .on_key_down(keys)
            .child(div().h(px(18.)).child(self.profile_name.clone()));
        let is_renaming = self.profile_step == ProfileStep::Rename;
        let (label, help) = match is_renaming {
            true => ("Save", "Save the new name of the profile"),
            false => ("Add", "Add the new profile"),
        };
        let save = button("profile-add", label, shades)
            .aria_label(help)
            .debug_selector(|| "profile-add".into())
            .on_click(cx.listener(|this, _, window, cx| this.save_profile_name(window, cx)));
        let cancel = is_renaming.then(|| {
            button("profile-cancel", "Cancel", shades)
                .debug_selector(|| "profile-cancel".into())
                .on_click(cx.listener(|this, _, window, cx| this.leave_profile_name(window, cx)))
        });
        div()
            .flex()
            .items_center()
            .gap(px(6.))
            .w_full()
            .child(input)
            .children(cancel)
            .child(save)
            .into_any_element()
    }
}

impl Render for SettingsForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let shades = Shades::new(&terminal_view::appearance(cx).colors);
        let parts: Vec<_> = self
            .page
            .tables()
            .iter()
            .map(|&(part, title, help)| {
                let settings = self.settings.iter().filter(|setting| {
                    let parts = self.page.tables().iter().map(|(part, ..)| *part);
                    part_of(&setting.id(), parts) == Some(part)
                });
                let mut rows = Vec::new();
                for setting in settings {
                    rows.push(self.row(setting, &shades, cx).into_any_element());
                    let fonts = self.fonts.as_ref().filter(|(at, _)| *at == setting.id());
                    rows.extend(fonts.map(|(_, fonts)| fonts.clone().into_any_element()));
                }
                group(title, help, &shades).child(rows_in_box(rows, &shades))
            })
            .collect();
        let broken = self.broken.clone().map(|problem| {
            text(12., shades.red, problem)
                .debug_selector(|| "settings-broken".into())
                .whitespace_normal()
        });
        let is_broken = broken.is_some();
        div()
            .flex()
            .flex_col()
            .flex_none()
            .w_full()
            .max_w(px(PAGE_WIDTH))
            .gap(px(28.))
            .children(broken)
            // They would not be the ones in use.
            .when(!is_broken, |form| {
                form.children(parts)
                    .children(self.list.clone())
                    .children(self.keymap.clone())
            })
    }
}

/// The longest of `parts` that the setting is in.
fn part_of<'a>(id: &str, parts: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    let is_in = |part: &&str| {
        id.strip_prefix(*part)
            .is_some_and(|rest| rest.starts_with('.'))
    };
    parts.filter(is_in).max_by_key(|part| part.len())
}

/// What a setting is called, where its name in the file does not say enough.
fn title(id: &str, name: &str) -> String {
    let title = match id {
        "mux.keep_alive" => "Keep sessions running after quitting",
        "mux.restore_scrollback" => "Restore output after a restart",
        "update.check" => "Look for updates",
        "update.channel" => "Update channel",
        "notifications.agents" => "Coding agents",
        "notifications.long_command_seconds" => "Seconds until a command is long",
        "notifications.programs" => "Messages from programs",
        "notifications.bell" => "Terminal bell",
        "quick_terminal.hotkey" => "Shortcut",
        "quick_terminal.position" => "Screen edge",
        "quick_terminal.monitor" => "Screen",
        "quick_terminal.auto_hide" => "Hide when it loses the keyboard",
        "recording.agents" => "Record coding agents",
        "recording.workspaces" => "Record in these folders",
        "recording.keep_days" => "Days to keep",
        "recording.max_megabytes" => "Space for all recordings, in megabytes",
        "files.parallel_transfers" => "Files copied at the same time",
        "teleport.tsh_path" => "Path of tsh",
        "terminal.shell" => "Program",
        "terminal.scrollback" => "Lines of scrollback",
        "keys.copy_on_ctrl_c" => "Copy with Ctrl+C",
        "keys.confirm_paste" => "Ask before pasting",
        "keys.suggest_on_hash" => "Suggest commands after #",
        "mcp.enabled" => "Let agents use null-term",
        "mcp.approval_timeout_seconds" => "Seconds to wait for an answer",
        "mcp.policy.read" => "Read screens",
        "mcp.policy.history" => "Read commands and their output",
        "mcp.policy.input" => "Type in panes",
        "mcp.policy.run" => "Run commands in new tabs",
        "mcp.policy.run_in_panes" => "Run commands in open panes",
        "mcp.policy.open" => "Open panes",
        "mcp.policy.close" => "Close panes",
        "mcp.policy.remote" => "Use panes on other computers",
        "mcp.policy.harmful" => "Run harmful commands",
        "mcp.policy.worktrees" => "Create git worktrees",
        "pane.inactive_dim" => "Fade panes without focus",
        "pane.inactive_saturation" => "Color of panes without focus",
        "pane.divider" => "Divider thickness",
        "text.dim_opacity" => "Opacity of faint text",
        "text.bold" => "Show bold text with",
        _ => return label(name),
    };
    title.into()
}

/// `border.width` becomes "Border width".
fn label(name: &str) -> String {
    let words = name.replace(['_', '.'], " ");
    let mut chars = words.chars();
    let first = chars.next().map(|first| first.to_ascii_uppercase());
    first.into_iter().chain(chars).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_setting_is_in_the_longest_part() {
        let part = |id| part_of(id, ["mcp", "mcp.policy"].into_iter());
        assert_eq!(part("mcp.policy.read"), Some("mcp.policy"));
        assert_eq!(part("mcp.enabled"), Some("mcp"));
        assert_eq!(part("mcpx.enabled"), None);
    }

    #[test]
    fn every_setting_is_on_one_page() {
        let dir = std::env::temp_dir().join(format!("nt-on-pages-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for setting in config::settings(&dir).unwrap() {
            let id = setting.id();
            let pages = Page::all().filter(|page| {
                let parts = page.tables().iter().map(|(part, ..)| *part);
                part_of(&id, parts).is_some()
            });
            assert_eq!(pages.count(), 1, "{id}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
