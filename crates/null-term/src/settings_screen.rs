//! The design of the settings with the theme editor, over the whole window. The themes and the
//! values are the real ones. Choosing a theme works, editing one does not yet.

use crate::{
    chrome::{
        NotReady, Shades, aside, badge, button, main_button, not_ready, preview_notice, section,
        side_item, text,
    },
    settings,
    workspace::{OpenMcpSettings, OpenThemeEditor, Unpair},
};
use config::Appearance;
use gpui::{
    Div, FontWeight, Hsla, InteractiveElement, IntoElement, ParentElement,
    StatefulInteractiveElement, Styled, div, linear_color_stop, linear_gradient,
    prelude::FluentBuilder, px, relative, rgb,
};
use mux_protocol::PairedClient;

const FEATURE: &str = "The theme editor";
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
/// With `clients`, the page about MCP is open instead of the theme editor.
pub fn settings_screen(
    look: &Appearance,
    shades: &Shades,
    top: Div,
    themes: &(Vec<String>, String),
    clients: Option<&[PairedClient]>,
) -> impl IntoElement + use<> {
    let body = div()
        .flex()
        .flex_1()
        .min_h_0()
        .child(pages(shades, themes, clients.is_some()));
    let body = match clients {
        Some(clients) => body.child(mcp_page(clients, shades)),
        None => body
            .child(editor(look, shades, &themes.1))
            .child(preview(look, shades)),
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
        .when(clients.is_none(), |screen| {
            screen.child(preview_notice("Editing settings here", shades))
        })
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
        let item = side_item(("page", index), is_open, *nested, shades).child(*name);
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
        side_item(("theme", index), is_current, false, shades)
            .child(
                text(12.5, shades.foreground, name.clone())
                    .min_w_0()
                    .truncate(),
            )
            .children(in_use)
            .on_click(move |_, _, cx| {
                settings::save_theme(&name, cx);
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

fn editor(look: &Appearance, shades: &Shades, name: &str) -> impl IntoElement + use<> {
    let colors = &look.colors;
    let kind = if luminance(colors.background) < luminance(colors.foreground) {
        "dark"
    } else {
        "light"
    };
    let act = |id: &'static str, label: &'static str| not_ready(button(id, label, shades), FEATURE);
    let title = |label: &'static str| text(10.5, shades.dim, label).font_weight(FontWeight::BOLD);
    let group = || div().flex().flex_col().flex_none().gap(px(8.));

    let swatches = colors.palette.iter().enumerate().map(|(index, color)| {
        let swatch = div()
            .id(("swatch", index))
            .w(px(46.))
            .h(px(30.))
            .rounded(px(5.))
            .border_1()
            .border_color(shades.border)
            .bg(rgb(*color))
            .cursor_pointer()
            .when(index == 6, |swatch| {
                swatch.border_2().border_color(shades.foreground)
            });
        not_ready(swatch, FEATURE)
    });

    let picked = colors.palette[6];
    let black = Hsla::from(rgb(0));
    let shade = div()
        .relative()
        .flex_none()
        .w(px(150.))
        .h(px(96.))
        .rounded(px(6.))
        .overflow_hidden()
        .bg(linear_gradient(
            90.,
            linear_color_stop(rgb(0xffffff), 0.),
            linear_color_stop(rgb(picked), 1.),
        ))
        .child(div().absolute().inset_0().bg(linear_gradient(
            180.,
            linear_color_stop(black.opacity(0.), 0.),
            linear_color_stop(black, 1.),
        )));
    let hues = [
        0xff0000, 0xffff00, 0x00ff00, 0x00ffff, 0x0000ff, 0xff00ff, 0xff0000,
    ];
    let hue = div()
        .flex()
        .flex_col()
        .flex_none()
        .w(px(14.))
        .h(px(96.))
        .rounded(px(4.))
        .overflow_hidden()
        .children(hues.windows(2).map(|pair| {
            div().h(px(16.)).bg(linear_gradient(
                180.,
                linear_color_stop(rgb(pair[0]), 0.),
                linear_color_stop(rgb(pair[1]), 1.),
            ))
        }));
    let value = div()
        .flex()
        .items_center()
        .gap(px(8.))
        .px(px(8.))
        .py(px(5.))
        .rounded(px(5.))
        .border_1()
        .border_color(shades.border)
        .font_family(look.font.family.clone())
        .child(div().size(px(14.)).rounded(px(3.)).bg(rgb(picked)))
        .child(format!("#{picked:06X}"));

    let ratio = |label: &'static str, over: u32, under: u32| {
        let ratio = contrast(over, under);
        let (grade, color) = match ratio {
            7.0.. => ("AAA", shades.green),
            4.5.. => ("AA", shades.green),
            _ => ("Below target", shades.yellow),
        };
        setting(label, shades)
            .child(format!("{ratio:.1} : 1"))
            .child(badge(grade, color).ml_auto())
    };
    let slider = |label: &'static str, share: f32| {
        let filled = div().h_full().w(relative(share.clamp(0., 1.)));
        setting(label, shades)
            .gap(px(10.))
            .child(
                div()
                    .flex_1()
                    .h(px(4.))
                    .rounded(px(2.))
                    .bg(shades.border)
                    .child(filled.rounded(px(2.)).bg(shades.accent)),
            )
            .child(text(12.5, shades.muted, format!("{share:.2}")))
    };

    div()
        .id("settings-editor")
        .flex()
        .flex_col()
        .flex_none()
        .gap(px(16.))
        .w(px(470.))
        .h_full()
        .px(px(18.))
        .py(px(16.))
        .border_r_1()
        .border_color(shades.border)
        .overflow_y_scroll()
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(10.))
                .child(text(15., shades.foreground, name.to_owned()).font_weight(FontWeight::BOLD))
                .child(badge(kind, shades.blue))
                .child(act("theme-import", "Import").ml_auto())
                .child(act("theme-export", "Export")),
        )
        .child(
            group()
                .child(title("ANSI 16 colors"))
                .child(div().flex().flex_wrap().gap(px(6.)).children(swatches))
                .child(text(11.5, shades.muted, "Selected: cyan (6)")),
        )
        .child(
            div()
                .flex()
                .flex_none()
                .gap(px(10.))
                .child(shade)
                .child(hue)
                .child(
                    group().flex_1().child(value).child(
                        div()
                            .flex()
                            .gap(px(6.))
                            .child(act("theme-pick", "Eyedropper").px(px(8.)))
                            .child(act("theme-generate", "Generate from base").px(px(8.))),
                    ),
                ),
        )
        .child(
            group()
                .gap_0()
                .child(title("Contrast (WCAG)"))
                .child(ratio(
                    "Foreground / background",
                    colors.foreground,
                    colors.background,
                ))
                .child(ratio(
                    "Bright black / background",
                    colors.palette[8],
                    colors.background,
                )),
        )
        .child(
            group()
                .gap_0()
                .child(title("Window · Pane"))
                .child(slider("Background opacity", look.window.opacity))
                .child(slider("Dim inactive panes", look.pane.inactive_dim)),
        )
        .child(
            div()
                .flex()
                .flex_none()
                .gap(px(8.))
                .child(act("theme-compare", "Compare Themes"))
                .child(act("theme-revert", "Revert").ml_auto())
                .child(not_ready(
                    main_button("theme-save", "Save", shades),
                    FEATURE,
                )),
        )
}

fn setting(label: &'static str, shades: &Shades) -> Div {
    div()
        .flex()
        .items_center()
        .h(px(28.))
        .child(text(12.5, shades.muted, label).flex_none().w(px(190.)))
}

/// Sample output in the colors of the theme.
fn preview(look: &Appearance, shades: &Shades) -> impl IntoElement + use<> {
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
                .child(div().font_weight(FontWeight::SEMIBOLD).child("Preview"))
                .child(text(12.5, shades.muted, "Sample output")),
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

/// The relative luminance of WCAG 2.
fn luminance(color: u32) -> f32 {
    let channel = |shift: u32| {
        let value = ((color >> shift) & 0xff) as f32 / 255.;
        if value <= 0.04045 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * channel(16) + 0.7152 * channel(8) + 0.0722 * channel(0)
}

fn contrast(a: u32, b: u32) -> f32 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contrast_is_that_of_wcag() {
        assert!((contrast(0xffffff, 0x000000) - 21.).abs() < 0.01);
        assert!((contrast(0x767676, 0xffffff) - 4.54).abs() < 0.01);
        assert_eq!(contrast(0x123456, 0x123456), 1.);
    }
}
