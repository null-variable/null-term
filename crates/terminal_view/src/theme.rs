//! The built-in `null-dark` theme.

use gpui::{Hsla, rgb};
use mux_protocol::{Color, Style};

const FOREGROUND: u32 = 0xd8dee9;
const BACKGROUND: u32 = 0x0f1117;
const CURSOR: u32 = 0x88c0d0;
const SELECTION: u32 = 0x2e3440;
const MATCH: u32 = 0x4a3f1f;
const CURRENT_MATCH: u32 = 0x7a5a12;
const MUTED: u32 = 0x7b8496;
const PALETTE: [u32; 16] = [
    0x3b4252, 0xbf616a, 0xa3be8c, 0xebcb8b, 0x81a1c1, 0xb48ead, 0x88c0d0, 0xe5e9f0, 0x4c566a,
    0xbf616a, 0xa3be8c, 0xebcb8b, 0x81a1c1, 0xb48ead, 0x8fbcbb, 0xeceff4,
];
const DIM_OPACITY: f32 = 0.6;

pub fn foreground() -> Hsla {
    rgb(FOREGROUND).into()
}

pub fn background() -> Hsla {
    rgb(BACKGROUND).into()
}

pub fn cursor() -> Hsla {
    rgb(CURSOR).into()
}

pub fn selection() -> Hsla {
    rgb(SELECTION).into()
}

pub fn search_match(current: bool) -> Hsla {
    rgb(if current { CURRENT_MATCH } else { MATCH }).into()
}

pub fn muted() -> Hsla {
    rgb(MUTED).into()
}

/// Text color, and the background when it differs from the window's.
pub fn colors(style: &Style) -> (Hsla, Option<Hsla>) {
    let (mut fg, mut bg) = (hex(style.fg), hex(style.bg));
    if style.inverse {
        std::mem::swap(&mut fg, &mut bg);
    }
    let text = Hsla::from(rgb(fg));
    let text = if style.dim {
        text.opacity(DIM_OPACITY)
    } else {
        text
    };
    (text, (bg != BACKGROUND).then(|| rgb(bg).into()))
}

fn hex(color: Color) -> u32 {
    match color {
        Color::Foreground => FOREGROUND,
        Color::Background => BACKGROUND,
        Color::Rgb(r, g, b) => u32::from_be_bytes([0, r, g, b]),
        Color::Indexed(index @ 0..=15) => PALETTE[index as usize],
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

    #[test]
    fn indexed_colors_follow_the_xterm_layout() {
        for (index, expected) in [
            (1, 0xbf616a),
            (16, 0x000000),
            (17, 0x00005f),
            (196, 0xff0000),
            (231, 0xffffff),
            (232, 0x080808),
            (255, 0xeeeeee),
        ] {
            assert_eq!(hex(Color::Indexed(index)), expected, "color {index}");
        }
    }

    #[test]
    fn inverse_default_text_gets_a_background() {
        let style = Style {
            inverse: true,
            ..Style::default()
        };
        assert_eq!(colors(&style), (background(), Some(foreground())));
        assert_eq!(colors(&Style::default()), (foreground(), None));
    }
}
