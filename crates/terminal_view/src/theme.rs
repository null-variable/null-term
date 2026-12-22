//! The appearance in use, and what the mux's symbolic colors look like in it.

use config::{Appearance, Colors};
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
pub fn colors(style: &Style, colors: &Colors) -> (Hsla, Option<Hsla>) {
    let (mut fg, mut bg) = (hex(style.fg, colors), hex(style.bg, colors));
    if style.inverse {
        std::mem::swap(&mut fg, &mut bg);
    }
    let text = Hsla::from(rgb(fg));
    let text = if style.dim {
        text.opacity(DIM_OPACITY)
    } else {
        text
    };
    (text, (bg != colors.background).then(|| rgb(bg).into()))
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
        assert_eq!(colors(&style, dark), (bg, Some(fg)));
        assert_eq!(colors(&Style::default(), dark), (fg, None));
    }
}
