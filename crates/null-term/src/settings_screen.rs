//! The settings, over the whole window.

use crate::{
    chrome::{Shades, aside, button, section, side_item, text},
    settings,
    settings_form::SettingsForm,
    settings_list::{self, Shown},
    theme_editor::ThemeEditor,
    workspace::Unpair,
};
use config::Appearance;
use gpui::{
    Action, Div, Entity, FontWeight, Hsla, InteractiveElement, IntoElement, ParentElement,
    StatefulInteractiveElement, Styled, div, prelude::FluentBuilder, px,
};
use mux_protocol::PairedClient;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Page {
    General,
    Appearance,
    ThemeEditor,
    Font,
    CursorAndWindow,
    Background,
    Rules,
    Keymap,
    Shell,
    Agents,
    Mcp,
}

/// Goes to another page of the open settings.
#[derive(Clone, PartialEq, Action)]
#[action(namespace = workspace, no_json)]
pub struct OpenSettingsPage(pub Page);

impl Page {
    const ALL: [Self; 11] = [
        Self::General,
        Self::Appearance,
        Self::ThemeEditor,
        Self::Font,
        Self::CursorAndWindow,
        Self::Background,
        Self::Rules,
        Self::Keymap,
        Self::Shell,
        Self::Agents,
        Self::Mcp,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::Appearance => "Appearance",
            Self::ThemeEditor => "Theme Editor",
            Self::Font => "Font",
            Self::CursorAndWindow => "Cursor · Window",
            Self::Background => "Background",
            Self::Rules => "Rules",
            Self::Keymap => "Keymap",
            Self::Shell => "Shell",
            Self::Agents => "Agents",
            Self::Mcp => "MCP · Permissions",
        }
    }

    /// Whether it belongs to Appearance.
    fn is_nested(self) -> bool {
        matches!(
            self,
            Self::ThemeEditor | Self::Font | Self::CursorAndWindow | Self::Background | Self::Rules
        )
    }

    /// The tables of `config.toml` that it shows as a form, with their titles.
    pub fn tables(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Self::General => &[
                ("mux", "Sessions"),
                ("notifications", "Notifications"),
                ("quick_terminal", "Quick Terminal"),
                ("recording", "Recordings"),
                ("files", "File Transfers"),
                ("teleport", "Teleport"),
                ("update", "Updates"),
            ],
            Self::Appearance => &[
                ("appearance", "Profile"),
                ("text", "Text"),
                ("pane", "Panes"),
                ("tab_bar", "Tabs"),
                ("command_blocks", "Commands"),
            ],
            Self::Font => &[("font", "Font")],
            Self::CursorAndWindow => &[("cursor", "Cursor"), ("window", "Window")],
            Self::Background => &[("background", "Background")],
            Self::Shell => &[("terminal", "Shell")],
            Self::Mcp => &[("mcp", "MCP Server")],
            Self::Keymap => &[("keys", "Keyboard")],
            Self::ThemeEditor | Self::Rules | Self::Agents => &[],
        }
    }

    /// The list of `config.toml` that it shows below them.
    pub fn list(self) -> Option<&'static Shown> {
        match self {
            Self::General => Some(&settings_list::NOTIFICATIONS),
            Self::Rules => Some(&settings_list::RULES),
            Self::Keymap => Some(&settings_list::TEXTS),
            Self::Shell => Some(&settings_list::SNIPPETS),
            Self::Agents => Some(&settings_list::AGENTS),
            _ => None,
        }
    }
}

/// `top` is the bar over it. `themes` has the names of all themes and of the one in use.
/// `clients` are the paired agents, once the mux told. `compared` is the theme to show next to the
/// one in use.
#[expect(clippy::too_many_arguments, reason = "each is a part of the screen")]
pub fn settings_screen(
    look: &Appearance,
    shades: &Shades,
    top: Div,
    themes: &(Vec<String>, String),
    page: Page,
    form: &Entity<SettingsForm>,
    editor: &Entity<ThemeEditor>,
    clients: Option<&[PairedClient]>,
    compared: Option<(&str, &Appearance)>,
) -> impl IntoElement + use<> {
    let body = div()
        .flex()
        .flex_1()
        .min_h_0()
        .child(pages(shades, themes, page));
    let body = match page {
        Page::ThemeEditor => {
            let title = compared.map_or("Preview", |_| themes.1.as_str());
            let other = compared.map(|(name, look)| {
                let shades = Shades::new(&look.colors);
                let step = |id: &'static str, label: &'static str, by| {
                    let editor = editor.clone();
                    button(id, label, &shades)
                        .debug_selector(move || id.into())
                        .on_click(move |_, _, cx| {
                            editor.update(cx, |editor, cx| editor.compare_next(by, cx));
                        })
                };
                let steps = div()
                    .flex()
                    .flex_none()
                    .gap(px(6.))
                    .ml_auto()
                    .child(step("compare-previous", "‹", -1))
                    .child(step("compare-next", "›", 1));
                preview(look, &shades, name, Some(steps))
                    .border_l_1()
                    .border_color(shades.border)
            });
            body.child(editor.clone())
                .child(preview(look, shades, title, None))
                .children(other)
        }
        _ => {
            let clients = clients.filter(|_| page == Page::Mcp);
            body.child(
                div()
                    // Each page starts at its top.
                    .id(page.title())
                    .debug_selector(|| "settings-page".into())
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap(px(22.))
                    .p(px(20.))
                    .overflow_y_scroll()
                    .child(form.clone())
                    .children(clients.map(|clients| mcp_page(clients, shades))),
            )
        }
    };
    div()
        .debug_selector(|| "settings-screen".into())
        .absolute()
        .inset_0()
        .occlude()
        .flex()
        .flex_col()
        .bg(shades.background)
        .text_size(px(12.5))
        .text_color(shades.foreground)
        .child(top)
        .child(body)
}

/// The agents outside of null-term that may connect.
fn mcp_page(clients: &[PairedClient], shades: &Shades) -> impl IntoElement + use<> {
    let rows = clients.iter().enumerate().map(|(index, client)| {
        let used = client
            .used
            .and_then(|used| jiff::Timestamp::from_second(used).ok());
        let used = match used {
            Some(used) => {
                let used = used.to_zoned_datetime(jiff::tz::TimeZone::system());
                format!("Last used {}", used.strftime("%b %-d, %Y %H:%M"))
            }
            None => "Never used".into(),
        };
        let name = client.name.clone();
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(12.))
            .child(text(12.5, shades.foreground, name.clone()))
            .child(aside(used, shades.muted))
            .child(
                button(("unpair", index), "Remove", shades)
                    .debug_selector(move || format!("unpair-{index}"))
                    .on_click(move |_, window, cx| {
                        window.dispatch_action(Box::new(Unpair(name.clone())), cx);
                    }),
            )
    });
    let hint = if clients.is_empty() {
        "None yet. `null-term mcp install cursor` in a terminal adds Cursor."
    } else {
        "Removing one also disconnects it. Agents in panes need no pairing."
    };
    div()
        .debug_selector(|| "mcp-page".into())
        .flex()
        .flex_col()
        .flex_none()
        .gap(px(10.))
        .child(
            text(14., shades.foreground, "Agents outside of null-term")
                .font_weight(FontWeight::SEMIBOLD),
        )
        .child(text(12., shades.muted, hint))
        .children(rows)
}

fn pages(shades: &Shades, themes: &(Vec<String>, String), open: Page) -> impl IntoElement + use<> {
    let pages = Page::ALL.into_iter().enumerate().map(|(index, page)| {
        let (is_open, name) = (page == open, page.title());
        let item = side_item(("page", index), name, is_open, page.is_nested(), shades).child(name);
        item.debug_selector(move || format!("page-{page:?}"))
            .when(!is_open, |item| {
                item.on_click(move |_, window, cx| {
                    window.dispatch_action(Box::new(OpenSettingsPage(page)), cx);
                })
            })
    });
    let (names, current) = themes;
    let themes = names.iter().cloned().enumerate().map(|(index, name)| {
        let is_current = name == *current;
        let in_use = is_current.then(|| aside("In use", shades.muted));
        side_item(("theme", index), name.clone(), is_current, false, shades)
            .child(
                text(12.5, shades.foreground, name.clone())
                    .min_w_0()
                    .truncate(),
            )
            .children(in_use)
            .on_click(move |_, _, cx| {
                // That would drop what is not saved yet.
                if !is_current {
                    settings::save_theme(&name, cx);
                }
            })
    });
    div()
        .id("settings-pages")
        .flex()
        .flex_col()
        .flex_none()
        .w(px(200.))
        .h_full()
        .py(px(4.))
        .bg(shades.panel)
        .border_r_1()
        .border_color(shades.border)
        .overflow_y_scroll()
        .child(section("Settings", shades))
        .children(pages)
        .child(section("Themes", shades))
        .children(themes)
}

/// Sample output in the colors of the theme.
fn preview(look: &Appearance, shades: &Shades, title: &str, steps: Option<Div>) -> Div {
    let line = |parts: Vec<(&'static str, Hsla)>| {
        let parts = parts
            .into_iter()
            .map(|(part, color)| div().flex_none().text_color(color).child(part));
        div()
            .flex()
            .h(px(look.font.size * 1.5))
            .whitespace_nowrap()
            .children(parts)
    };
    let block = |color: Hsla, end: &'static str, lines: Vec<Div>| {
        let bar = div().absolute().left_0().top(px(3.)).bottom(px(3.));
        div()
            .relative()
            .flex_none()
            .pl(px(14.))
            .mb(px(6.))
            .child(bar.w(px(3.)).rounded(px(2.)).bg(color))
            .children(lines)
            .child(text(11., shades.dim, end).absolute().top_0().right(px(4.)))
    };
    let (plain, prompt) = (shades.foreground, ("❯ ", shades.accent));
    let (red, green, blue) = (shades.red, shades.green, shades.blue);
    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_w_0()
        .overflow_hidden()
        .bg(shades.background)
        .text_color(shades.foreground)
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(8.))
                .h(px(38.))
                .px(px(14.))
                .border_b_1()
                .border_color(shades.border)
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(title.to_owned()),
                )
                .child(text(12.5, shades.muted, "Sample output"))
                .children(steps),
        )
        .child(
            div()
                .px(px(14.))
                .py(px(10.))
                .font_family(look.font.family.clone())
                .text_size(px(look.font.size))
                .child(block(
                    green,
                    "✓ 0",
                    vec![
                        line(vec![prompt, ("ls --color", plain)]),
                        line(vec![
                            ("crates  docs  ", blue),
                            ("install.sh  ", green),
                            ("Cargo.toml  ", plain),
                            ("null-term.tar.zst", red),
                        ]),
                    ],
                ))
                .child(block(
                    green,
                    "✓ 0",
                    vec![
                        line(vec![prompt, ("git diff --stat", plain)]),
                        line(vec![
                            (" crates/theme/src/profile.rs | 14 ", plain),
                            ("++++++++++", green),
                            ("----", red),
                        ]),
                    ],
                ))
                .child(block(
                    red,
                    "✗ 101",
                    vec![
                        line(vec![prompt, ("cargo check", plain)]),
                        line(vec![("error[E0308]", red), (": mismatched types", plain)]),
                        line(vec![
                            ("  --> ", blue),
                            ("crates/ui/src/pane.rs:148:15", plain),
                        ]),
                        line(vec![
                            ("warning", shades.yellow),
                            (": unused import: `Hsla`", plain),
                        ]),
                    ],
                ))
                .child(block(
                    green,
                    "✓ 0",
                    vec![
                        line(vec![
                            prompt,
                            ("echo \"한글 입력 · 日本語 · emoji 🦀\"", plain),
                        ]),
                        line(vec![("한글 입력 · 日本語 · emoji 🦀", plain)]),
                    ],
                )),
        )
}
