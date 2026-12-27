//! The settings, over the whole window. The theme editor and the page about MCP work, the other
//! pages are not there yet.

use crate::{
    chrome::{NotReady, Shades, aside, button, section, side_item, text},
    settings,
    theme_editor::ThemeEditor,
    workspace::{OpenMcpSettings, OpenThemeEditor, Unpair},
};
use config::Appearance;
use gpui::{
    Div, Entity, FontWeight, Hsla, InteractiveElement, IntoElement, ParentElement,
    StatefulInteractiveElement, Styled, div, prelude::FluentBuilder, px,
};
use mux_protocol::PairedClient;

const THEME_EDITOR: &str = "Theme Editor";
const MCP: &str = "MCP · Permissions";
const PAGES: [(&str, bool); 11] = [
    ("General", false),
    ("Appearance", false),
    (THEME_EDITOR, true),
    ("Font", true),
    ("Cursor · Window", true),
    ("Background", true),
    ("Rules", true),
    ("Keymap", false),
    ("Shell", false),
    ("Agents", false),
    (MCP, false),
];

/// `top` is the bar over it. `themes` has the names of all themes and of the one in use.
/// With `clients`, the page about MCP is open instead of the theme editor. `compared` is the
/// theme to show next to the one in use.
pub fn settings_screen(
    look: &Appearance,
    shades: &Shades,
    top: Div,
    themes: &(Vec<String>, String),
    editor: &Entity<ThemeEditor>,
    clients: Option<&[PairedClient]>,
    compared: Option<(&str, &Appearance)>,
) -> impl IntoElement + use<> {
    let body = div()
        .flex()
        .flex_1()
        .min_h_0()
        .child(pages(shades, themes, clients.is_some()));
    let body = match clients {
        Some(clients) => body.child(mcp_page(clients, shades)),
        None => {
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
        .id("mcp-page")
        .debug_selector(|| "mcp-page".into())
        .flex()
        .flex_col()
        .flex_1()
        .min_w_0()
        .gap(px(10.))
        .p(px(20.))
        .overflow_y_scroll()
        .child(
            text(14., shades.foreground, "Agents outside of null-term")
                .font_weight(FontWeight::SEMIBOLD),
        )
        .child(text(12., shades.muted, hint))
        .children(rows)
}

fn pages(
    shades: &Shades,
    themes: &(Vec<String>, String),
    on_mcp: bool,
) -> impl IntoElement + use<> {
    let open = if on_mcp { MCP } else { THEME_EDITOR };
    let pages = PAGES.iter().enumerate().map(|(index, (name, nested))| {
        let is_open = *name == open;
        let item = side_item(("page", index), *name, is_open, *nested, shades).child(*name);
        item.when(!is_open, |item| match *name {
            MCP => item
                .debug_selector(|| "page-mcp".into())
                .on_click(|_, window, cx| window.dispatch_action(Box::new(OpenMcpSettings), cx)),
            THEME_EDITOR => {
                item.on_click(|_, window, cx| window.dispatch_action(Box::new(OpenThemeEditor), cx))
            }
            _ => item.on_click(move |_, window, cx| {
                let feature = format!("The {name} page");
                window.dispatch_action(Box::new(NotReady(feature.into())), cx);
            }),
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
