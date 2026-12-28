//! Edits the theme in use. Every pane shows the changes at once, but only saving keeps them.

use crate::{
    chrome::{RADIUS, Shades, badge, button, main_button, text},
    eyedropper,
    settings::{self, Settings},
};
use config::{Appearance, Changes, Colors, READABLE, Slot, contrast};
use gpui::{
    AppContext, Bounds, ClipboardItem, Context, Div, Entity, FontWeight, Hsla, InteractiveElement,
    IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent, ParentElement, PathPromptOptions,
    Pixels, Point, Render, Role, SharedString, Stateful, StatefulInteractiveElement, Styled,
    Window, canvas, div, linear_color_stop, linear_gradient, prelude::FluentBuilder, px, relative,
    rgb,
};
use std::{cell::Cell, rc::Rc, sync::Arc};
use terminal_view::{TextChanged, TextInput};

const NAMES: [&str; 8] = [
    "black", "red", "green", "yellow", "blue", "magenta", "cyan", "white",
];
const OTHERS: [(Slot, &str); 4] = [
    (Slot::Foreground, "Text"),
    (Slot::Background, "Background"),
    (Slot::Cursor, "Cursor"),
    (Slot::Selection, "Selection"),
];
const PICKER_HEIGHT: f32 = 96.;

#[derive(Clone, Copy, PartialEq)]
enum Picker {
    /// Saturation from left to right, and brightness from bottom to top.
    Shade,
    Hue,
}

pub struct ThemeEditor {
    /// Of the theme in use.
    name: String,
    changes: Changes,
    selected: Slot,
    input: Entity<TextInput>,
    /// Hue, saturation and value from 0 to 1. Kept, as grays have no hue of their own.
    picked: [f32; 3],
    dragged: Option<Picker>,
    shade_bounds: Rc<Cell<Bounds<Pixels>>>,
    hue_bounds: Rc<Cell<Bounds<Pixels>>>,
    problem: Option<SharedString>,
    /// The theme next to the one in use, as its file has it.
    compared: Option<(String, Arc<Appearance>)>,
    /// Whether the mouse was pressed on the eyedropper and is still down.
    #[cfg(windows)]
    picks: bool,
}

impl ThemeEditor {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| TextInput::new("#88c0d0 or oklch(0.78 0.07 211)", cx));
        cx.subscribe(&input, |this, input, _: &TextChanged, cx| {
            let color = config::parse_color(input.read(cx).text());
            if let Some(color) = color.filter(|color| *color != this.color(cx)) {
                this.picked = hsv(color, this.picked[0]);
                this.change([(this.selected, color)], cx);
            }
            cx.notify();
        })
        .detach();
        cx.observe_global::<Settings>(Self::follow_settings)
            .detach();
        cx.on_release(|_, cx| settings::end_preview(cx)).detach();
        let mut this = Self {
            name: settings::themes(cx).1,
            changes: Changes::new(),
            selected: Slot::Ansi(6),
            input,
            picked: [0.; 3],
            dragged: None,
            shade_bounds: Rc::default(),
            hue_bounds: Rc::default(),
            problem: None,
            compared: None,
            #[cfg(windows)]
            picks: false,
        };
        this.show_selected(cx);
        this
    }

    pub fn compared(&self) -> Option<(String, Arc<Appearance>)> {
        self.compared.clone()
    }

    fn toggle_compare(&mut self, cx: &mut Context<Self>) {
        if self.compared.take().is_none() {
            self.compare(self.name.clone(), 1, cx);
        }
        cx.notify();
    }

    /// Compares with the theme that many places further in the list.
    pub fn compare_next(&mut self, by: isize, cx: &mut Context<Self>) {
        if let Some((name, _)) = self.compared.clone() {
            self.compare(name, by, cx);
        }
    }

    fn compare(&mut self, from: String, by: isize, cx: &mut Context<Self>) {
        let names = settings::themes(cx).0;
        let at = names.iter().position(|name| *name == from).unwrap_or(0);
        self.problem = None;
        // A theme with a mistake in its file is passed over.
        for step in 1..=names.len() as isize {
            let next = (at as isize + by * step).rem_euclid(names.len() as isize);
            let name = &names[next as usize];
            match settings::theme_look(name, cx) {
                Ok(look) => {
                    self.compared = Some((name.clone(), look));
                    break;
                }
                Err(problem) => self.problem = Some(problem.into()),
            }
        }
        cx.notify();
    }

    fn follow_settings(&mut self, cx: &mut Context<Self>) {
        if let Some((name, _)) = self.compared.take() {
            let look = settings::theme_look(&name, cx).ok();
            self.compared = look.map(|look| (name, look));
        }
        let name = settings::themes(cx).1;
        if name != self.name {
            self.name = name;
            self.changes.clear();
            self.problem = None;
        } else if !self.changes.is_empty() && !settings::is_previewing(cx) {
            // The files were read again, which knows nothing of the changes.
            settings::preview_colors(&self.name, &self.changes, cx);
        }
        // While the user types, the text is on its way to another color.
        let typed = config::parse_color(self.input.read(cx).text());
        if typed.is_some_and(|typed| typed != self.color(cx)) {
            self.show_selected(cx);
        }
        cx.notify();
    }

    /// The selected one as it is shown now.
    fn color(&self, cx: &Context<Self>) -> u32 {
        self.selected.of(&terminal_view::appearance(cx).colors)
    }

    fn change(&mut self, colors: impl IntoIterator<Item = (Slot, u32)>, cx: &mut Context<Self>) {
        self.changes.extend(colors);
        self.problem = None;
        settings::preview_colors(&self.name, &self.changes, cx);
        cx.notify();
    }

    /// Has the picker and the text follow the selected color.
    fn show_selected(&mut self, cx: &mut Context<Self>) {
        let color = self.color(cx);
        self.picked = hsv(color, self.picked[0]);
        self.input
            .update(cx, |input, cx| input.set_text(format!("#{color:06x}"), cx));
        cx.notify();
    }

    fn select(&mut self, slot: Slot, cx: &mut Context<Self>) {
        self.selected = slot;
        self.show_selected(cx);
    }

    fn pick(&mut self, picker: Picker, at: Point<Pixels>, cx: &mut Context<Self>) {
        let bounds = match picker {
            Picker::Shade => self.shade_bounds.get(),
            Picker::Hue => self.hue_bounds.get(),
        };
        if bounds.size.width <= px(0.) || bounds.size.height <= px(0.) {
            return;
        }
        let x = ((at.x - bounds.origin.x) / bounds.size.width).clamp(0., 1.);
        let y = ((at.y - bounds.origin.y) / bounds.size.height).clamp(0., 1.);
        match picker {
            Picker::Shade => (self.picked[1], self.picked[2]) = (x, 1. - y),
            Picker::Hue => self.picked[0] = y,
        }
        let color = from_hsv(self.picked);
        self.change([(self.selected, color)], cx);
        // The text now has this color, so it does not move the picker.
        self.input
            .update(cx, |input, cx| input.set_text(format!("#{color:06x}"), cx));
    }

    fn generate(&mut self, cx: &mut Context<Self>) {
        let colors = terminal_view::appearance(cx).colors.clone();
        let base = self.selected.of(&colors);
        let palette = config::generate_palette(base, colors.foreground, colors.background);
        let slots = (0..).map(Slot::Ansi).zip(palette);
        self.change(slots, cx);
        self.show_selected(cx);
    }

    fn revert(&mut self, cx: &mut Context<Self>) {
        self.changes.clear();
        self.problem = None;
        settings::end_preview(cx);
        self.show_selected(cx);
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        if !self.changes.is_empty() && settings::save_colors(&self.name, &self.changes, cx) {
            self.changes.clear();
        }
        cx.notify();
    }

    fn copy(&mut self, cx: &mut Context<Self>) {
        match settings::colors_text(&self.name, &self.changes, cx) {
            Ok(text) => cx.write_to_clipboard(ClipboardItem::new_string(text)),
            Err(problem) => self.problem = Some(problem.into()),
        }
        cx.notify();
    }

    fn import(&mut self, cx: &mut Context<Self>) {
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Import".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(files))) = chosen.await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                for file in files {
                    if let Err(problem) = settings::import_theme(&file, cx) {
                        this.problem = Some(problem.into());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn swatch(
        &self,
        slot: Slot,
        colors: &Colors,
        shades: &Shades,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let (id, label) = match slot {
            Slot::Ansi(index) => (usize::from(index), format!("Color {index}")),
            _ => {
                let index = OTHERS.iter().position(|(other, _)| *other == slot);
                let index = index.unwrap_or_default();
                (16 + index, OTHERS[index].1.to_owned())
            }
        };
        let name = format!("swatch-{id}");
        div()
            .id(("swatch", id))
            .role(Role::Button)
            .aria_label(label)
            .aria_selected(slot == self.selected)
            .debug_selector(move || name)
            .w(px(46.))
            .h(px(30.))
            .rounded(px(RADIUS))
            .border_1()
            .border_color(shades.border)
            .bg(rgb(slot.of(colors)))
            .cursor_pointer()
            .when(slot == self.selected, |swatch| {
                swatch.border_2().border_color(shades.foreground)
            })
            .on_click(cx.listener(move |this, _, _, cx| this.select(slot, cx)))
    }

    /// Reports the mouse on `area` to `pick`.
    fn picker(&self, picker: Picker, area: Div, cx: &mut Context<Self>) -> Stateful<Div> {
        let (name, bounds) = match picker {
            Picker::Shade => ("theme-shade", self.shade_bounds.clone()),
            Picker::Hue => ("theme-hue", self.hue_bounds.clone()),
        };
        let measure = canvas(move |area, _, _| bounds.set(area), |_, _, _, _| {});
        area.id(name)
            .debug_selector(move || name.into())
            .relative()
            .flex_none()
            .h(px(PICKER_HEIGHT))
            .overflow_hidden()
            .cursor_pointer()
            .child(measure.absolute().inset_0())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    this.dragged = Some(picker);
                    this.pick(picker, event.position, cx);
                }),
            )
            .on_mouse_move(cx.listener(move |this, event: &MouseMoveEvent, _, cx| {
                // The button may have been released elsewhere.
                if !event.dragging() {
                    this.dragged = None;
                } else if this.dragged == Some(picker) {
                    this.pick(picker, event.position, cx);
                }
            }))
    }

    fn pickers(&self, shades: &Shades, cx: &mut Context<Self>) -> Div {
        let [hue, saturation, value] = self.picked;
        let black = Hsla::from(rgb(0));
        let mark = div()
            .absolute()
            .left(relative(saturation))
            .top(relative(1. - value))
            .ml(px(-5.))
            .mt(px(-5.))
            .size(px(10.))
            .rounded_full()
            .border_2()
            .border_color(rgb(0xffffff));
        let shade = div()
            .w(px(150.))
            .rounded(px(RADIUS))
            .bg(linear_gradient(
                90.,
                linear_color_stop(rgb(0xffffff), 0.),
                linear_color_stop(rgb(from_hsv([hue, 1., 1.])), 1.),
            ))
            .child(div().absolute().inset_0().bg(linear_gradient(
                180.,
                linear_color_stop(black.opacity(0.), 0.),
                linear_color_stop(black, 1.),
            )))
            .child(mark);
        let step = |index: u8| rgb(from_hsv([f32::from(index) / 6., 1., 1.]));
        let line = div()
            .absolute()
            .left_0()
            .right_0()
            .top(relative(hue))
            .mt(px(-1.))
            .h(px(2.))
            .bg(rgb(0xffffff));
        let hues = div()
            .w(px(14.))
            .rounded(px(RADIUS))
            .children((0..6).map(|index| {
                div().h(px(PICKER_HEIGHT / 6.)).bg(linear_gradient(
                    180.,
                    linear_color_stop(step(index), 0.),
                    linear_color_stop(step(index + 1), 1.),
                ))
            }))
            .child(line);
        let color = self.color(cx);
        let is_wrong = config::parse_color(self.input.read(cx).text()).is_none();
        let input = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .px(px(8.))
            .py(px(5.))
            .rounded(px(RADIUS))
            .border_1()
            .border_color(if is_wrong { shades.red } else { shades.border })
            .child(
                div()
                    .flex_none()
                    .size(px(14.))
                    .rounded(px(RADIUS))
                    .bg(rgb(color)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h(px(20.))
                    .child(self.input.clone()),
            );
        let generate = button("theme-generate", "Generate from base", shades)
            .debug_selector(|| "theme-generate".into())
            .px(px(8.))
            .on_click(cx.listener(|this, _, _, cx| this.generate(cx)));
        let eyedropper = Self::eyedropper(shades, cx);
        div()
            .flex()
            .flex_none()
            .gap(px(10.))
            .child(self.picker(Picker::Shade, shade, cx))
            .child(self.picker(Picker::Hue, hues, cx))
            .child(
                group()
                    .flex_1()
                    .min_w_0()
                    .child(input)
                    .child(text(11.5, shades.muted, config::oklch_text(color)))
                    .child(div().flex().gap(px(6.)).child(eyedropper).child(generate)),
            )
    }

    #[cfg(not(windows))]
    fn eyedropper(shades: &Shades, cx: &mut Context<Self>) -> Stateful<Div> {
        button("theme-pick", "Eyedropper", shades)
            .px(px(8.))
            .on_click(cx.listener(|_, _, _, cx| {
                cx.spawn(async move |this, cx| {
                    let picked = eyedropper::pick().await;
                    let _ = this.update(cx, |this, cx| match picked {
                        Ok(Some(color)) => this.take(color, cx),
                        Ok(None) => {}
                        Err(problem) => {
                            this.problem = Some(problem.into());
                            cx.notify();
                        }
                    });
                })
                .detach();
            }))
    }

    /// Windows has no eyedropper of its own. The window gets the mouse until the button is up,
    /// also outside of it.
    #[cfg(windows)]
    fn eyedropper(shades: &Shades, cx: &mut Context<Self>) -> Stateful<Div> {
        button("theme-pick", "Drag to pick", shades)
            .px(px(8.))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.picks = true),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.picks = false),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if std::mem::take(&mut this.picks)
                        && let Some(color) = eyedropper::under_mouse()
                    {
                        this.take(color, cx);
                    }
                }),
            )
    }

    /// Gives the selected one a color from the screen.
    fn take(&mut self, color: u32, cx: &mut Context<Self>) {
        self.change([(self.selected, color)], cx);
        self.show_selected(cx);
    }

    /// How well a color reads on the background, with a button that repairs it.
    fn ratio(
        &self,
        label: String,
        slot: Slot,
        colors: &Colors,
        shades: &Shades,
        cx: &mut Context<Self>,
    ) -> Div {
        let (color, background) = (slot.of(colors), colors.background);
        let ratio = contrast(color, background);
        let row = div()
            .flex()
            .items_center()
            .h(px(28.))
            .child(text(12.5, shades.muted, label).flex_none().w(px(190.)))
            .child(format!("{ratio:.1} : 1"));
        if ratio >= READABLE {
            let grade = if ratio >= 7. { "AAA" } else { "AA" };
            return row.child(badge(grade, shades.green).ml_auto());
        }
        let name = format!("theme-fix-{slot:?}");
        let fix = badge("Below target · fix", shades.yellow)
            .id(SharedString::from(name.clone()))
            .debug_selector(move || name)
            .ml_auto()
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, _, cx| {
                this.change([(slot, config::readable(color, background))], cx);
                this.show_selected(cx);
            }));
        row.child(fix)
    }
}

impl Render for ThemeEditor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let look = terminal_view::appearance(cx).clone();
        let colors = &look.colors;
        let shades = &Shades::new(colors);
        let is_dark = contrast(colors.background, 0) < contrast(colors.background, 0xffffff);
        let kind = if is_dark { "dark" } else { "light" };
        let title =
            |label: &'static str| text(10.5, shades.dim, label).font_weight(FontWeight::BOLD);

        let header = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(10.))
            .child(text(15., shades.foreground, self.name.clone()).font_weight(FontWeight::BOLD))
            .child(badge(kind, shades.blue))
            .child(
                button("theme-import", "Import", shades)
                    .ml_auto()
                    .on_click(cx.listener(|this, _, _, cx| this.import(cx))),
            )
            .child(
                button("theme-copy", "Copy TOML", shades)
                    .debug_selector(|| "theme-copy".into())
                    .on_click(cx.listener(|this, _, _, cx| this.copy(cx))),
            );
        let swatches: Vec<_> = (0..16)
            .map(|index| self.swatch(Slot::Ansi(index), colors, shades, cx))
            .collect();
        let others: Vec<_> = OTHERS
            .iter()
            .map(|(slot, label)| {
                let swatch = self.swatch(*slot, colors, shades, cx);
                let label = text(11.5, shades.muted, *label);
                group().gap(px(4.)).w(px(80.)).child(swatch).child(label)
            })
            .collect();
        let ratios: Vec<_> = [Slot::Foreground]
            .into_iter()
            .chain((1..=6).chain(8..=14).map(Slot::Ansi))
            .filter(|slot| {
                let is_basic = matches!(slot, Slot::Foreground | Slot::Ansi(8));
                is_basic || contrast(slot.of(colors), colors.background) < READABLE
            })
            .collect();
        let ratios: Vec<_> = ratios
            .into_iter()
            .map(|slot| {
                let label = format!("{} / background", slot_name(slot));
                self.ratio(label, slot, colors, shades, cx)
            })
            .collect();

        let has_changes = !self.changes.is_empty();
        let copies = has_changes && config::built_in(&self.name).is_some();
        let note = copies.then_some("This theme is built in, so saving makes a copy.");
        let problem = self.problem.clone().or_else(|| settings::problem(cx));
        let problem = problem.map(|problem| {
            text(12., shades.red, problem)
                .debug_selector(|| "theme-problem".into())
                .whitespace_normal()
        });
        let save = main_button("theme-save", "Save", shades)
            .debug_selector(|| "theme-save".into())
            .when(!has_changes, |save| save.opacity(0.5))
            .on_click(cx.listener(|this, _, _, cx| this.save(cx)));
        let revert = button("theme-revert", "Revert", shades)
            .debug_selector(|| "theme-revert".into())
            .ml_auto()
            .when(!has_changes, |revert| revert.opacity(0.5))
            .on_click(cx.listener(|this, _, _, cx| this.revert(cx)));
        let compare = match self.compared {
            Some(_) => "Stop Comparing",
            None => "Compare Themes",
        };
        let compare = button("theme-compare", compare, shades)
            .debug_selector(|| "theme-compare".into())
            .on_click(cx.listener(|this, _, _, cx| this.toggle_compare(cx)));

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
            .child(header)
            .child(
                group()
                    .child(title("ANSI 16 colors"))
                    .child(div().flex().flex_wrap().gap(px(6.)).children(swatches))
                    .child(title("Terminal"))
                    .child(div().flex().gap(px(6.)).children(others))
                    .child(text(
                        11.5,
                        shades.muted,
                        format!("Selected: {}", slot_name(self.selected)),
                    )),
            )
            .child(self.pickers(shades, cx))
            .child(
                group()
                    .gap_0()
                    .child(title("Contrast (WCAG)"))
                    .children(ratios),
            )
            .children(note.map(|note| text(11.5, shades.muted, note)))
            .children(problem)
            .child(
                div()
                    .flex()
                    .flex_none()
                    .gap(px(8.))
                    .child(compare)
                    .child(revert)
                    .child(save),
            )
    }
}

fn group() -> Div {
    div().flex().flex_col().flex_none().gap(px(8.))
}

fn slot_name(slot: Slot) -> String {
    match slot {
        Slot::Foreground => "text".into(),
        Slot::Background => "background".into(),
        Slot::Cursor => "cursor".into(),
        Slot::Selection => "selection".into(),
        Slot::Ansi(index) => {
            let name = NAMES[usize::from(index % 8)];
            let bright = if index < 8 { "" } else { "bright " };
            format!("{bright}{name} ({index})")
        }
    }
}

/// Grays get the given `hue`.
fn hsv(color: u32, hue: f32) -> [f32; 3] {
    let [_, r, g, b] = color.to_be_bytes().map(|channel| f32::from(channel) / 255.);
    let max = r.max(g).max(b);
    let range = max - r.min(g).min(b);
    if range == 0. {
        return [hue, 0., max];
    }
    let sixth = if max == r {
        ((g - b) / range).rem_euclid(6.)
    } else if max == g {
        (b - r) / range + 2.
    } else {
        (r - g) / range + 4.
    };
    [sixth / 6., range / max, max]
}

fn from_hsv([hue, saturation, value]: [f32; 3]) -> u32 {
    let channel = |offset: f32| {
        let k = (offset + hue * 6.).rem_euclid(6.);
        let share = value - value * saturation * k.min(4. - k).clamp(0., 1.);
        (share * 255.).round() as u8
    };
    u32::from_be_bytes([0, channel(5.), channel(3.), channel(1.)])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_picker_leads_to_every_color() {
        for color in [
            0, 0xffffff, 0xff0000, 0x00ff00, 0x0000ff, 0x88c0d0, 0x123456,
        ] {
            assert_eq!(from_hsv(hsv(color, 0.3)), color, "{color:06x}");
        }
        assert_eq!(hsv(0x808080, 0.3)[0], 0.3);
        assert_eq!(from_hsv([1., 1., 1.]), 0xff0000);
    }
}
