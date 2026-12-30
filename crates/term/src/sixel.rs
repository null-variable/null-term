//! Sixel: pictures as columns of six pixels, drawn one color after the other.
//!
//! shortcut: pixels are square unless the program asks for something else, although the first terminals
//! made them twice as high. Programs that count on that say so.

use flate2::{Compression, write::ZlibEncoder};
use mux_protocol::{Image, ImageFormat};
use std::io::Write;

/// Starts the sequences in what the scanner finds.
pub(crate) const START: &[u8] = b"\x1bP";
const MAX_SIDE: usize = 10_000;
const MAX_PIXELS: usize = 8 * 1024 * 1024;
/// In columns. Few bytes can draw over the same place again and again.
const MAX_DRAWN: usize = 4 * MAX_PIXELS;
const REGISTERS: usize = 1024;
/// Those of the VT340, in percent.
const COLORS: [[u32; 3]; 16] = [
    [0, 0, 0],
    [20, 20, 80],
    [80, 13, 13],
    [20, 80, 20],
    [80, 20, 80],
    [20, 80, 80],
    [80, 80, 20],
    [53, 53, 53],
    [26, 26, 26],
    [33, 33, 60],
    [60, 26, 26],
    [33, 60, 33],
    [60, 33, 60],
    [33, 60, 60],
    [60, 60, 33],
    [80, 80, 80],
];

/// What is inside a sixel sequence. Others start with `START` too.
pub(crate) fn data(sequence: &[u8]) -> Option<&[u8]> {
    let rest = sequence.strip_prefix(START)?;
    let is_parameter = |byte: &u8| matches!(*byte, b'0'..=b'9' | b';');
    let at = rest.iter().position(|byte| !is_parameter(byte))?;
    (rest[at] == b'q').then(|| &rest[at + 1..])
}

/// Whether what is not drawn shows what was there before.
pub(crate) fn keeps_background(sequence: &[u8]) -> bool {
    parameters(sequence)[1] == 1
}

fn parameters(sequence: &[u8]) -> [u32; 5] {
    numbers(&mut sequence.strip_prefix(START).unwrap_or_default())
}

/// How often to repeat columns and rows for pixels of this height and width.
fn stretch(high: u32, wide: u32) -> (usize, usize) {
    let (high, wide) = (high.clamp(1, 100), wide.clamp(1, 100));
    let times = |long: u32, short: u32| ((long + short / 2) / short).max(1) as usize;
    (times(wide, high), times(high, wide))
}

/// `None` if there is nothing to see, or too much.
pub(crate) fn decode(sequence: &[u8]) -> Option<Image> {
    let mut data = data(sequence)?;
    let mut stretched = match parameters(sequence)[0] {
        2 => (1, 5),
        3 | 4 => (1, 3),
        1 | 5 | 6 => (1, 2),
        _ => (1, 1),
    };
    let mut registers = vec![[0, 0, 0, 255]; REGISTERS];
    for (register, color) in registers.iter_mut().zip(COLORS) {
        *register = rgb(color);
    }
    let mut color = registers[0];
    let mut rows: Vec<Vec<[u8; 4]>> = Vec::new();
    let (mut width, mut height) = (0, 0);
    let (mut x, mut y) = (0_usize, 0_usize);
    let (mut repeat, mut drawn) = (1, 0);
    let fits = |width: usize, height: usize| {
        width <= MAX_SIDE && height <= MAX_SIDE && width * height <= MAX_PIXELS
    };
    while let Some((&byte, rest)) = data.split_first() {
        data = rest;
        match byte {
            b'!' => repeat = numbers(&mut data)[0].max(1) as usize,
            b'"' => {
                let [high, wide, cols, lines, _] = numbers(&mut data);
                if high > 0 && wide > 0 {
                    stretched = stretch(high, wide);
                }
                width = width.max(cols as usize);
                height = height.max(lines as usize);
            }
            b'#' => {
                let [register, system, a, b, c] = numbers(&mut data);
                let register = &mut registers[register as usize % REGISTERS];
                match system {
                    1 => *register = hls(a, b, c),
                    2 => *register = rgb([a, b, c]),
                    _ => {}
                }
                color = *register;
            }
            b'$' => x = 0,
            b'-' => (x, y) = (0, y + 6),
            b'?'..=b'~' => {
                let bits = byte - b'?';
                let end = x.saturating_add(repeat);
                if bits != 0 {
                    width = width.max(end);
                    height = height.max(y + 8 - bits.leading_zeros() as usize);
                    if !fits(width, height) {
                        return None;
                    }
                    drawn += end - x;
                    if drawn > MAX_DRAWN {
                        return None;
                    }
                    for bit in (0..6).filter(|bit| bits >> bit & 1 == 1) {
                        if rows.len() <= y + bit {
                            rows.resize_with(y + bit + 1, Vec::new);
                        }
                        let row = &mut rows[y + bit];
                        if row.len() < end {
                            row.resize(end, [0; 4]);
                        }
                        row[x..end].fill(color);
                    }
                }
                x = end;
                repeat = 1;
            }
            _ => {}
        }
    }
    let (wide, high) = stretched;
    if width == 0 || height == 0 || !fits(width, height) || !fits(width * wide, height * high) {
        return None;
    }
    // Without compression, large ones would not fit into a message to the GUI.
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
    rows.resize_with(height, Vec::new);
    for mut row in rows {
        row.resize(width, [0; 4]);
        if wide > 1 {
            let pixels = row
                .iter()
                .flat_map(|pixel| std::iter::repeat_n(*pixel, wide));
            row = pixels.collect();
        }
        for _ in 0..high {
            encoder.write_all(row.as_flattened()).ok()?;
        }
    }
    Some(Image {
        format: ImageFormat::Rgba,
        is_compressed: true,
        width: (width * wide) as u32,
        height: (height * high) as u32,
        data: encoder.finish().ok()?,
    })
}

/// Takes the numbers at the start of `data`. Those left out are 0.
fn numbers(data: &mut &[u8]) -> [u32; 5] {
    let mut numbers = [0_u32; 5];
    let mut index = 0;
    while let Some((&byte, rest)) = data.split_first() {
        match byte {
            b'0'..=b'9' => {
                if let Some(number) = numbers.get_mut(index) {
                    let digit = u32::from(byte - b'0');
                    *number = number.saturating_mul(10).saturating_add(digit);
                }
            }
            b';' => index += 1,
            _ => break,
        }
        *data = rest;
    }
    numbers
}

/// From percent.
fn rgb(color: [u32; 3]) -> [u8; 4] {
    let [r, g, b] = color.map(|part| ((part.min(100) * 255 + 50) / 100) as u8);
    [r, g, b, 255]
}

/// From degrees, where 0 is blue, and percent.
fn hls(hue: u32, lightness: u32, saturation: u32) -> [u8; 4] {
    let hue = ((hue % 360 + 240) % 360) as f32 / 60.;
    let share = |percent: u32| percent.min(100) as f32 / 100.;
    let (lightness, saturation) = (share(lightness), share(saturation));
    let most = (1. - (2. * lightness - 1.).abs()) * saturation;
    let middle = most * (1. - (hue % 2. - 1.).abs());
    let parts = match hue as u32 {
        0 => [most, middle, 0.],
        1 => [middle, most, 0.],
        2 => [0., most, middle],
        3 => [0., middle, most],
        4 => [middle, 0., most],
        _ => [most, 0., middle],
    };
    let [r, g, b] = parts.map(|part| ((part + lightness - most / 2.) * 255.).round() as u8);
    [r, g, b, 255]
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::read::ZlibDecoder;
    use std::io::Read;

    const RED: [u8; 4] = [255, 0, 0, 255];
    const BLUE: [u8; 4] = [0, 0, 255, 255];
    const NONE: [u8; 4] = [0; 4];

    fn pixels(data: &str) -> (u32, u32, Vec<[u8; 4]>) {
        pixels_of(&format!("\x1bPq{data}"))
    }

    fn pixels_of(sequence: &str) -> (u32, u32, Vec<[u8; 4]>) {
        let image = decode(sequence.as_bytes()).unwrap();
        let mut pixels = Vec::new();
        let mut decoder = ZlibDecoder::new(&image.data[..]);
        decoder.read_to_end(&mut pixels).unwrap();
        let (pixels, rest) = pixels.as_chunks::<4>();
        assert!(rest.is_empty());
        (image.width, image.height, pixels.to_vec())
    }

    #[test]
    fn colors_are_drawn_over_each_other() {
        // `@` is the top pixel, `A` the one below it.
        let data = "#1;2;100;0;0#2;1;0;50;100#1!2@$#2?A";
        assert_eq!(pixels(data), (2, 2, vec![RED, RED, NONE, BLUE]));
        // The next band, and a size with room at the right.
        let (width, height, all) = pixels("\"1;1;3;2#1;2;100;0;0@-@");
        assert_eq!((width, height), (3, 7));
        assert_eq!((all[0], all[1], all[18]), (RED, NONE, RED));
        // One of the colors that are there from the start.
        assert_eq!(pixels("#2@").2, [[204, 33, 33, 255]]);
    }

    #[test]
    fn hues_start_at_blue() {
        assert_eq!(hls(0, 50, 100), BLUE);
        assert_eq!(hls(120, 50, 100), RED);
        assert_eq!(hls(240, 50, 100), [0, 255, 0, 255]);
        assert_eq!(hls(77, 100, 0), [255; 4]);
    }

    #[test]
    fn nothing_and_too_much_are_refused() {
        let again = "!9999~$".repeat(MAX_DRAWN / 9999 + 1);
        for data in [
            "",
            "???",
            "!4294967295~",
            "!99999999999?!4294967295~",
            "\"1;1;10000;10000@",
            "\"1;1;4294967295;4294967295",
            &again,
        ] {
            assert!(
                decode(format!("\x1bPq{data}").as_bytes()).is_none(),
                "{:.40}",
                data
            );
        }
        let deep = format!("{}@", "-".repeat(MAX_SIDE));
        assert!(decode(format!("\x1bPq{deep}").as_bytes()).is_none());
    }

    #[test]
    fn pixels_can_be_higher_or_wider() {
        for (sequence, size) in [
            ("\x1bPq~", (1, 6)),
            ("\x1bP0;1q~", (1, 6)),
            ("\x1bP2q~", (1, 30)),
            ("\x1bP9q~", (1, 6)),
            // This counts more.
            ("\x1bP2q\"1;1~", (1, 6)),
            ("\x1bPq\"2;1~", (1, 12)),
            ("\x1bPq\"1;3~", (3, 6)),
            ("\x1bPq\"4294967295;1;1;1@", (1, 100)),
        ] {
            let (width, height, _) = pixels_of(sequence);
            assert_eq!((width, height), size, "{sequence:?}");
        }
        let (_, _, wide) = pixels("\"1;2#1;2;100;0;0@#2;2;0;0;100@");
        assert_eq!(wide[..4], [RED, RED, BLUE, BLUE]);
        // Large only once stretched.
        let sequence = "\x1bP2q\"100;1;9999;800@";
        assert!(decode(sequence.as_bytes()).is_none());
        assert!(keeps_background(b"\x1bP0;1q~") && !keeps_background(b"\x1bPq~"));
    }

    #[test]
    fn other_sequences_are_no_pictures() {
        assert_eq!(super::data(b"\x1bP0;1;0q#1@"), Some(&b"#1@"[..]));
        assert_eq!(super::data(b"\x1bPq"), Some(&b""[..]));
        for other in [&b"\x1bP$qm"[..], b"\x1bP+q544e", b"\x1bP1;2", b"\x1b_Gq"] {
            assert_eq!(super::data(other), None);
        }
    }
}
