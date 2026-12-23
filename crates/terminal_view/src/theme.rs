//! The appearance in use, and what the mux's symbolic colors look like in it.

use config::{Appearance, Colors, mix};
use gpui::{App, Global, Hsla, rgb};
use mux_protocol::{Color, Style};
use std::sync::Arc;

const DIM_OPACITY: f32 = 0.6;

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

/// Text color, and the background when it differs from the window's.
pub fn colors(style: &Style, colors: &Colors, minimum_contrast: f32) -> (Hsla, Option<Hsla>) {
    let (mut fg, mut bg) = (hex(style.fg, colors), hex(style.bg, colors));
    if style.inverse {
        std::mem::swap(&mut fg, &mut bg);
    }
    let text = Hsla::from(rgb(readable(fg, bg, minimum_contrast)));
    let text = if style.dim {
        text.opacity(DIM_OPACITY)
    } else {
        text
    };
    (text, (bg != colors.background).then(|| rgb(bg).into()))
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

/// The contrast ratio of WCAG 2, from 1 to 21.
fn contrast(a: u32, b: u32) -> f32 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

fn luminance(color: u32) -> f32 {
    let [_, r, g, b] = color.to_be_bytes().map(|channel| {
        let channel = channel as f32 / 255.;
        if channel <= 0.04045 {
            channel / 12.92
        } else {
            ((channel + 0.055) / 1.055).powf(2.4)
        }
    });
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

fn hex(color: Color, colors: &Colors) -> u32 {
    match color {
        Color::Foreground => colors.foreground,
        Color::Background => colors.background,
        Color::Rgb(r, g, b) => u32::from_be_bytes([0, r, g, b]),
        Color::Indexed(index @ 0..=15) => colors.palette[index as usize],
        Color::Indexed(index @ 16..=231) => {
            let level = |step: u8| if step == 0 { 0 } else { 55 + 40 * step };
            let cube = index - 16;
            u32::from_be_bytes([0, level(cube / 36), level(cube / 6 % 6), level(cube % 6)])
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
    }

    #[test]
    fn inverse_default_text_gets_a_background() {
        let style = Style {
            inverse: true,
            ..Style::default()
        };
        let dark = &Config::default().dark.colors;
        let (fg, bg) = (rgb(dark.foreground).into(), rgb(dark.background).into());
        assert_eq!(colors(&style, dark, 1.), (bg, Some(fg)));
        assert_eq!(colors(&Style::default(), dark, 1.), (fg, None));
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
        let dark = &Config::default().dark.colors;
        let expected = rgb(readable(0x000080, 0, 7.)).into();
        assert_eq!(colors(&style, dark, 7.).0, expected);
    }
}
