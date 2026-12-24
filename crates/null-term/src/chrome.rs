//! The parts that the bars and panels around the terminals are made of.

use config::Colors;
use gpui::{
    Action, Div, ElementId, FontWeight, Hsla, InteractiveElement, IntoElement, ParentElement,
    SharedString, Stateful, StatefulInteractiveElement, Styled, div, prelude::FluentBuilder, px,
    relative, rgb,
};

/// Tells that a part of the design does nothing yet. Has the name of the feature.
#[derive(Clone, PartialEq, Action)]
#[action(namespace = workspace, no_json)]
pub struct NotReady(pub SharedString);

/// The colors of the bars and panels, made from those of the theme.
#[derive(Clone, Copy)]
pub struct Shades {
    pub background: Hsla,
    /// Behind the title bar, the status bar and pane headers.
    pub bar: Hsla,
    pub panel: Hsla,
    /// Behind cards, buttons and what is selected.
    pub raised: Hsla,
    pub border: Hsla,
    pub foreground: Hsla,
    pub muted: Hsla,
    pub dim: Hsla,
    pub accent: Hsla,
    pub red: Hsla,
    pub green: Hsla,
    pub yellow: Hsla,
    pub blue: Hsla,
}

impl Shades {
    pub fn new(colors: &Colors) -> Self {
        let color = |color: u32| Hsla::from(rgb(color));
        let lifted = |by| color(mix(colors.background, colors.foreground, by));
        Self {
            background: color(colors.background),
            bar: color(colors.tab_bar),
            panel: lifted(0.02),
            raised: lifted(0.055),
            border: color(colors.border),
            foreground: color(colors.foreground),
            muted: color(colors.muted),
            dim: lifted(0.35),
            accent: color(colors.accent),
            red: color(colors.palette[1]),
            green: color(colors.palette[2]),
            yellow: color(colors.palette[3]),
            blue: color(colors.palette[4]),
        }
    }
}

/// Goes from one color to another, by a share from 0 to 1.
fn mix(from: u32, to: u32, share: f32) -> u32 {
    [16, 8, 0].into_iter().fold(0, |mixed, shift| {
        let channel = |color: u32| ((color >> shift) & 0xff) as f32;
        let value = channel(from) + (channel(to) - channel(from)) * share;
        mixed | (value.round() as u32) << shift
    })
}

pub fn text(size: f32, color: Hsla, text: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(size))
        .text_color(color)
        .whitespace_nowrap()
        .child(text.into())
}

pub fn dot(color: Hsla) -> Div {
    div().flex_none().size(px(7.)).rounded_full().bg(color)
}

pub fn badge(label: impl Into<SharedString>, color: Hsla) -> Div {
    text(11., color, label)
        .flex_none()
        .px(px(8.))
        .py(px(1.))
        .rounded(px(10.))
        .bg(color.opacity(0.15))
        .font_weight(FontWeight::SEMIBOLD)
}

pub fn button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    shades: &Shades,
) -> Stateful<Div> {
    let accent = shades.accent;
    text(12., shades.foreground, label)
        .id(id)
        .flex_none()
        .px(px(12.))
        .py(px(5.))
        .rounded(px(6.))
        .border_1()
        .border_color(shades.border)
        .bg(shades.raised)
        .cursor_pointer()
        .hover(move |button| button.border_color(accent))
}

pub fn main_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    shades: &Shades,
) -> Stateful<Div> {
    button(id, label, shades)
        .bg(shades.accent)
        .border_color(shades.accent)
        .text_color(shades.background)
        .font_weight(FontWeight::SEMIBOLD)
}

/// Has a click tell that `feature` is not there yet.
pub fn not_ready(part: Stateful<Div>, feature: &'static str) -> Stateful<Div> {
    part.on_click(move |_, window, cx| {
        window.dispatch_action(Box::new(NotReady(feature.into())), cx);
    })
}

pub fn card(shades: &Shades) -> Div {
    div()
        .flex()
        .flex_col()
        .px(px(12.))
        .py(px(10.))
        .rounded(px(8.))
        .border_1()
        .border_color(shades.border)
        .bg(shades.raised)
}

/// A line of a dialog that takes text.
pub fn field(label: &'static str, input: impl IntoElement, shades: &Shades) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(10.))
        .child(text(12.5, shades.muted, label).flex_none().w(px(90.)))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .px(px(10.))
                .py(px(6.))
                .rounded(px(6.))
                .border_1()
                .border_color(shades.border)
                .bg(shades.background)
                .child(div().h(px(20.)).child(input)),
        )
}

pub fn dialog(name: &'static str, shades: &Shades) -> Div {
    div()
        .debug_selector(move || name.into())
        .w(px(480.))
        .max_w(relative(0.95))
        .flex()
        .flex_col()
        .gap(px(10.))
        .p(px(16.))
        .rounded(px(10.))
        .border_1()
        .border_color(shades.border)
        .bg(shades.panel)
        .shadow_2xl()
        .text_color(shades.foreground)
        .on_any_mouse_down(|_, _, cx| cx.stop_propagation())
}

/// Covers the window. A click outside does not close the dialog, to keep what is typed.
pub fn over_window(dialog: impl IntoElement) -> Div {
    div()
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .occlude()
        .flex()
        .flex_col()
        .items_center()
        .pt(px(80.))
        .child(dialog)
}

pub fn section(title: &str, shades: &Shades) -> Div {
    text(10.5, shades.dim, title.to_uppercase())
        .flex_none()
        .px(px(16.))
        .pt(px(12.))
        .pb(px(6.))
        .font_weight(FontWeight::BOLD)
}

/// A row of the sidebar.
pub fn side_item(
    id: impl Into<ElementId>,
    selected: bool,
    nested: bool,
    shades: &Shades,
) -> Stateful<Div> {
    let raised = shades.raised;
    div()
        .id(id)
        .relative()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(8.))
        .h(px(26.))
        .pl(px(if nested { 32. } else { 16. }))
        .pr(px(16.))
        .text_size(px(12.5))
        .text_color(shades.foreground)
        .whitespace_nowrap()
        .cursor_pointer()
        .hover(move |item| item.bg(raised))
        .when(selected, |item| {
            let line = div().absolute().left_0().top_0().bottom_0().w(px(2.));
            item.bg(raised).child(line.bg(shades.accent))
        })
}

/// Small text at the right end of a row.
pub fn aside(label: impl Into<SharedString>, color: Hsla) -> Div {
    text(11., color, label).flex_none().ml_auto()
}

/// What is under the tabs of the sidebar on the right.
pub fn right_panel(width: f32, shades: &Shades) -> Div {
    div()
        .flex()
        .flex_col()
        .w(px(width))
        .flex_1()
        .min_h_0()
        .overflow_hidden()
        .bg(shades.panel)
        .border_l_1()
        .border_color(shades.border)
        .text_size(px(12.5))
        .text_color(shades.foreground)
}

pub fn panel_header(shades: &Shades) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(8.))
        .h(px(38.))
        .px(px(14.))
        .border_b_1()
        .border_color(shades.border)
        .font_weight(FontWeight::SEMIBOLD)
        .whitespace_nowrap()
}

/// Tells that what a panel shows is only an example of the design.
pub fn preview_notice(feature: &str, shades: &Shades) -> Div {
    div()
        .debug_selector(|| "preview-notice".into())
        .flex()
        .flex_none()
        .items_center()
        .gap(px(8.))
        .px(px(14.))
        .py(px(7.))
        .bg(shades.yellow.opacity(0.1))
        .border_b_1()
        .border_color(shades.border)
        .child(badge("In development", shades.yellow))
        .child(
            div()
                .min_w_0()
                .text_size(px(11.5))
                .text_color(shades.muted)
                .child(format!(
                    "{feature} does not work yet. This is sample content."
                )),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixing_goes_from_one_color_to_the_other() {
        assert_eq!(mix(0x102030, 0xffffff, 0.), 0x102030);
        assert_eq!(mix(0x102030, 0xf0e0d0, 1.), 0xf0e0d0);
        assert_eq!(mix(0x000000, 0xff8040, 0.5), 0x804020);
    }
}
