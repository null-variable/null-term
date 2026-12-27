//! The appearance in use, and what the mux's symbolic colors look like in it.

use config::{Appearance, Bold, Colors, contrast, desaturate, mix};
use gpui::{App, Global, Hsla, rgb};
use mux_protocol::{Color, Style, ThemeColors};
use std::sync::Arc;

struct Current(Arc<Appearance>);

impl Global for Current {}

pub fn appearance(cx: &App) -> Arc<Appearance> {
    cx.global::<Current>().0.clone()
}

/// Redraws every window.
pub fn set_appearance(appearance: Arc<Appearance>, cx: &mut App) {
    cx.set_global(Current(appearance));
    cx.refresh_windows();
}

/// What programs hear when they ask for colors.
// shortcut: the same for all panes, even where the rules in the settings change how one looks.
pub fn theme_colors(cx: &App) -> ThemeColors {
    let colors = &cx.global::<Current>().0.colors;
    let parts = |color: u32| {
        let [_, r, g, b] = color.to_be_bytes();
        [r, g, b]
    };
    ThemeColors {
        indexed: (0..=255)
            .map(|index| parts(hex(Color::Indexed(index), colors)))
            .collect(),
        foreground: parts(colors.foreground),
        background: parts(colors.background),
        cursor: parts(colors.cursor),
    }
}

/// Text color, and the background when it differs from the window's.
pub fn colors(
    style: &Style,
    appearance: &Appearance,
    minimum_contrast: f32,
) -> (Hsla, Option<Hsla>) {
    let (colors, text) = (&appearance.colors, &appearance.text);
    let fg = match style.fg {
        Color::Indexed(index @ 0..=7) if style.bold && text.bold != Bold::Font => {
            Color::Indexed(index + 8)
        }
        fg => fg,
    };
    let (mut fg, mut bg) = (hex(fg, colors), hex(style.bg, colors));
    if style.inverse {
        std::mem::swap(&mut fg, &mut bg);
    }
    let color = Hsla::from(rgb(readable(fg, bg, minimum_contrast)));
    let color = if style.dim {
        color.opacity(text.dim_opacity)
    } else {
        color
    };
    let opacity = if style.inverse {
        1.
    } else {
        appearance.background.cell_opacity
    };
    let background = (bg != colors.background).then(|| Hsla::from(rgb(bg)).opacity(opacity));
    (color, background)
}

/// `text`, moved toward white or black only as far as it takes to reach the contrast. Backgrounds
/// of medium brightness allow no more than about 4.6.
pub fn readable(text: u32, background: u32, minimum_contrast: f32) -> u32 {
    if contrast(text, background) >= minimum_contrast {
        return text;
    }
    let (white, black) = (0xffffff, 0x000000);
    let target = if contrast(white, background) > contrast(black, background) {
        white
    } else {
        black
    };
    let moved = |step: u32| mix(text, target, step as f32 / 255.);
    let (mut short, mut enough) = (0, 255);
    while enough - short > 1 {
        let step = (short + enough) / 2;
        if contrast(moved(step), background) >= minimum_contrast {
            enough = step;
        } else {
            short = step;
        }
    }
    moved(enough)
}

fn hex(color: Color, colors: &Colors) -> u32 {
    match color {
        Color::Foreground => colors.foreground,
        Color::Background => colors.background,
        Color::Rgb(r, g, b) => desaturate(u32::from_be_bytes([0, r, g, b]), colors.saturation),
        Color::Indexed(index @ 0..=15) => colors.palette[index as usize],
        Color::Indexed(index) if colors.indexed.contains_key(&index) => colors.indexed[&index],
        Color::Indexed(index @ 16..=231) => {
            let level = |step: u8| if step == 0 { 0 } else { 55 + 40 * step };
            let cube = index - 16;
            let color = [0, level(cube / 36), level(cube / 6 % 6), level(cube % 6)];
            desaturate(u32::from_be_bytes(color), colors.saturation)
        }
        Color::Indexed(index) => {
            let gray = 8 + 10 * (index - 232);
            u32::from_be_bytes([0, gray, gray, gray])
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use config::Config;

    #[test]
    fn indexed_colors_follow_the_xterm_layout() {
        let dark = &Config::default().dark.colors;
        for (index, expected) in [
            (1, 0xbf616a),
            (16, 0x000000),
            (17, 0x00005f),
            (196, 0xff0000),
            (231, 0xffffff),
            (232, 0x080808),
            (255, 0xeeeeee),
        ] {
            assert_eq!(hex(Color::Indexed(index), dark), expected, "color {index}");
        }
        let mut changed = dark.clone();
        changed.indexed.insert(17, 0x123456);
        assert_eq!(hex(Color::Indexed(17), &changed), 0x123456);
        assert_eq!(hex(Color::Indexed(18), &changed), 0x000087);
        changed.saturation = 0.;
        assert_eq!(hex(Color::Indexed(196), &changed), 0x4d4d4d);
        assert_eq!(hex(Color::Rgb(255, 0, 0), &changed), 0x4d4d4d);
        changed.saturation = 0.5;
        assert_eq!(hex(Color::Rgb(255, 0, 0), &changed), 0xa62727);
    }

    #[test]
    fn inverse_default_text_gets_a_background() {
        let style = Style {
            inverse: true,
            ..Style::default()
        };
        let dark = &Config::default().dark;
        let fg = rgb(dark.colors.foreground).into();
        let bg = rgb(dark.colors.background).into();
        assert_eq!(colors(&style, dark, 1.), (bg, Some(fg)));
        assert_eq!(colors(&Style::default(), dark, 1.), (fg, None));
    }

    #[test]
    fn only_inverse_text_keeps_a_solid_background() {
        let mut look = Appearance::clone(&Config::default().dark);
        look.background.cell_opacity = 0.5;
        let alpha = |inverse| {
            let style = Style {
                bg: Color::Rgb(1, 2, 3),
                inverse,
                ..Style::default()
            };
            colors(&style, &look, 1.).1.unwrap().a
        };
        assert_eq!((alpha(false), alpha(true)), (0.5, 1.));
    }

    #[test]
    fn bold_and_dim_text_look_as_set_up() {
        let mut look = Appearance::clone(&Config::default().dark);
        look.colors.palette = std::array::from_fn(|index| index as u32);
        look.text.dim_opacity = 0.25;
        let color = |look: &Appearance, fg, bold, dim| {
            let style = Style {
                fg,
                bold,
                dim,
                ..Style::default()
            };
            colors(&style, look, 1.).0
        };
        let plain = |color: u32| Hsla::from(rgb(color));
        let red = Color::Indexed(1);
        assert_eq!(color(&look, red, true, false), plain(1));
        assert_eq!(color(&look, red, false, true), plain(1).opacity(0.25));
        for bold in [Bold::Bright, Bold::Both] {
            look.text.bold = bold;
            assert_eq!(color(&look, red, true, false), plain(9));
            assert_eq!(color(&look, red, false, false), plain(1));
            assert_eq!(color(&look, Color::Indexed(9), true, false), plain(9));
            assert_eq!(color(&look, Color::Rgb(0, 0, 1), true, false), plain(1));
        }
    }

    #[test]
    fn text_too_close_to_its_background_moves_away() {
        assert!((contrast(0x000000, 0xffffff) - 21.).abs() < 0.01);
        assert!((contrast(0x777777, 0xffffff) - 4.48).abs() < 0.01);
        for (text, background) in [
            (0x000080, 0x000000),
            (0xffff00, 0xffffff),
            (0x101010, 0x303030),
            (0x336699, 0x336699),
        ] {
            let moved = readable(text, background, 4.5);
            let reached = contrast(moved, background);
            assert!((4.5..4.8).contains(&reached), "{moved:06x}: {reached}");
        }
        // Enough already, or out of reach.
        assert_eq!(readable(0x777777, 0xffffff, 4.4), 0x777777);
        assert_eq!(readable(0x808080, 0x707070, 21.), 0xffffff);

        let style = Style {
            fg: Color::Rgb(0, 0, 0x80),
            bg: Color::Rgb(0, 0, 0),
            ..Style::default()
        };
        let dark = &Config::default().dark;
        let expected = rgb(readable(0x000080, 0, 7.)).into();
        assert_eq!(colors(&style, dark, 7.).0, expected);
    }
}
