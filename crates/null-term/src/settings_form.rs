//! The pages of the settings that are made from the schema of `config.toml`.

use crate::{
    chrome::{RADIUS, Shades, button, text},
    keymap_editor::KeymapEditor,
    settings::{self, Settings},
    settings_list::ListEditor,
    settings_screen::Page,
};
use config::{Kind, Setting};
use gpui::{
    AppContext, Context, Div, Entity, FocusHandle, Focusable, FontWeight, InteractiveElement,
    IntoElement, KeyDownEvent, ParentElement, PathPromptOptions, Render, Role, SharedString,
    StatefulInteractiveElement, Styled, Subscription, Window, div, prelude::FluentBuilder, px, rgb,
};
use std::collections::HashMap;
use terminal_view::TextInput;

/// Settings that hold the path of a file.
const FILES: [&str; 3] = ["background.image", "teleport.tsh_path", "terminal.shell"];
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
    /// Has the keyboard while no field does.
    home: FocusHandle,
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
            home,
        };
        this.show(Page::General, window, cx);
        this
    }

    pub fn show(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        self.page = page;
        self.problem = None;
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
                self.settings = settings;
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
        self.problem = result.err().map(|problem| {
            let problem = problem.trim_start_matches("config.toml: ").to_owned();
            (setting.id(), problem.into())
        });
        cx.notify();
        is_saved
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
        let label = label(&setting.name);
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
            .then(|| text(11.5, shades.muted, setting.help.clone()).whitespace_normal());
        div()
            .flex()
            .flex_none()
            .gap(px(20.))
            .py(px(9.))
            .border_b_1()
            .border_color(shades.border)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap(px(3.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(10.))
                            .child(text(12.5, shades.foreground, label.clone()))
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
            Kind::Choice(names) => names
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
                .collect(),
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
                color.into_iter().chain(input).chain(file).collect()
            }
        }
    }
}

impl Render for SettingsForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let shades = Shades::new(&terminal_view::appearance(cx).colors);
        let parts: Vec<_> = self
            .page
            .tables()
            .iter()
            .map(|(table, title)| {
                let settings = self.settings.iter().filter(|it| it.table == *table);
                let rows: Vec<_> = settings.map(|it| self.row(it, &shades, cx)).collect();
                div()
                    .flex()
                    .flex_col()
                    .flex_none()
                    .child(
                        text(14., shades.foreground, *title)
                            .pb(px(4.))
                            .font_weight(FontWeight::SEMIBOLD),
                    )
                    .children(rows)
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
            .max_w(px(820.))
            .gap(px(22.))
            .children(broken)
            // They would not be the ones in use.
            .when(!is_broken, |form| {
                form.children(parts)
                    .children(self.list.clone())
                    .children(self.keymap.clone())
            })
    }
}

/// `border.width` becomes "Border width".
fn label(name: &str) -> String {
    let words = name.replace(['_', '.'], " ");
    let mut chars = words.chars();
    let first = chars.next().map(|first| first.to_ascii_uppercase());
    first.into_iter().chain(chars).collect()
}
