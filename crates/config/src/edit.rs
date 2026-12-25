//! Changes the colors of themes.

use crate::{
    Config, load, save_theme,
    theme::{self, built_in, contrast, load_with, luma, mix},
};
use palette::{FromColor, Oklch, Srgb, convert::FromColorUnclamped};
use std::{collections::BTreeMap, fs, path::Path};
use toml_edit::{Array, DocumentMut, Item, Table, TomlError, value};

/// The contrast that WCAG asks of normal text for its grade AA.
pub const READABLE: f32 = 4.5;
/// In OKLCH, of red, green, yellow, blue, magenta and cyan.
const HUES: [f32; 6] = [25., 145., 90., 255., 325., 200.];

/// A color that a theme sets.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Slot {
    Foreground,
    Background,
    Cursor,
    Selection,
    /// One of the first 16 colors.
    Ansi(u8),
}

impl Slot {
    pub fn of(self, colors: &theme::Colors) -> u32 {
        match self {
            Self::Foreground => colors.foreground,
            Self::Background => colors.background,
            Self::Cursor => colors.cursor,
            Self::Selection => colors.selection,
            Self::Ansi(index) => colors.palette[usize::from(index)],
        }
    }
}

pub type Changes = BTreeMap<Slot, u32>;

/// The settings as they would be with these colors in the theme.
pub fn preview_colors(dir: &Path, name: &str, changes: &Changes) -> Result<Config, String> {
    let mut config = load(dir)?;
    let text = colors_text(dir, name, changes)?;
    let colors = load_with(name, Some(&text), dir)?;
    config.looks.colors.insert(name.to_owned(), colors);
    (config.dark, config.light) = config.looks.outside();
    Ok(config)
}

/// Writes the colors to the file of the theme, and uses that. A built-in theme stays as it is, and
/// a new one that inherits it gets the colors.
pub fn save_colors(
    dir: &Path,
    name: &str,
    changes: &Changes,
    dark: bool,
) -> Result<Config, String> {
    let (name, old) = match built_in(name) {
        Some(_) => {
            let themes = theme::themes(dir);
            let names = (1..).map(|number| match number {
                1 => format!("{name}-custom"),
                _ => format!("{name}-custom-{number}"),
            });
            let mut free = names.filter(|name| !themes.contains(name));
            let new = free.next().expect("the numbers do not end");
            (new, format!("inherits = \"{name}\"\n"))
        }
        None => (name.to_owned(), text(name, dir)?),
    };
    let new = with_colors(&name, &old, changes, dir)?;
    let file = dir.join("themes").join(format!("{name}.toml"));
    fs::create_dir_all(dir.join("themes"))
        .and_then(|()| fs::write(&file, new))
        .map_err(|error| format!("{}: {error}", file.display()))?;
    save_theme(dir, &name, dark)
}

/// The file of the theme as it would be with these colors.
pub fn colors_text(dir: &Path, name: &str, changes: &Changes) -> Result<String, String> {
    with_colors(name, &text(name, dir)?, changes, dir)
}

fn text(name: &str, dir: &Path) -> Result<String, String> {
    if let Some(text) = built_in(name) {
        return Ok(text.to_owned());
    }
    let file = format!("themes/{name}.toml");
    fs::read_to_string(dir.join(&file)).map_err(|error| format!("{file}: {error}"))
}

/// Leaves everything else in the text of the theme as it is, with the comments.
fn with_colors(name: &str, text: &str, changes: &Changes, dir: &Path) -> Result<String, String> {
    let problem = |message: &str| format!("themes/{name}.toml: {message}");
    // This also checks that the palette has every color.
    let palette = load_with(name, Some(text), dir)?.palette;
    let mut file: DocumentMut = text
        .parse()
        .map_err(|error: TomlError| problem(&error.message().replace('\n', " ")))?;
    let terminal = file.entry("terminal").or_insert(Item::Table(Table::new()));
    let terminal = terminal
        .as_table_like_mut()
        .ok_or_else(|| problem("\"terminal\" must be a table"))?;
    let hex = |color: u32| format!("#{color:06x}");
    for (slot, color) in changes {
        let key = match slot {
            Slot::Foreground => "foreground",
            Slot::Background => "background",
            Slot::Cursor => "cursor",
            Slot::Selection => "selection_background",
            Slot::Ansi(index) => {
                let all = || value(palette.map(hex).into_iter().collect::<Array>());
                let colors = terminal.entry("palette").or_insert_with(all);
                let colors = colors.as_array_mut();
                let colors = colors.ok_or_else(|| problem("\"palette\" must be a list"))?;
                colors.replace(usize::from(*index), hex(*color));
                continue;
            }
        };
        let mut new = toml_edit::Value::from(hex(*color));
        let item = terminal.entry(key).or_insert(Item::None);
        if let Some(old) = item.as_value() {
            *new.decor_mut() = old.decor().clone();
        }
        *item = Item::Value(new);
    }
    Ok(file.to_string())
}

/// Reads `#1a2b3c` or `oklch(0.78 0.07 211)`.
pub fn parse_color(text: &str) -> Option<u32> {
    let text = text.trim().to_lowercase();
    if let Some(parts) = text.strip_prefix("oklch(") {
        let parts = parts.strip_suffix(')')?.split_whitespace();
        let parts: Vec<f32> = parts.map(str::parse).collect::<Result<_, _>>().ok()?;
        let [lightness, chroma, hue] = parts[..] else {
            return None;
        };
        let is_valid = (0. ..=1.).contains(&lightness) && chroma >= 0. && hue.is_finite();
        return is_valid.then(|| from_oklch(Oklch::new(lightness, chroma.min(0.5), hue)));
    }
    let hex = text.strip_prefix('#').unwrap_or(&text);
    let is_hex = hex.len() == 6 && hex.bytes().all(|byte| byte.is_ascii_hexdigit());
    is_hex.then(|| u32::from_str_radix(hex, 16).ok())?
}

pub fn oklch_text(color: u32) -> String {
    let color = to_oklch(color);
    let hue = color.hue.into_positive_degrees();
    format!("oklch({:.4} {:.4} {hue:.2})", color.l, color.chroma)
}

fn to_oklch(color: u32) -> Oklch {
    let [_, r, g, b] = color.to_be_bytes();
    Oklch::from_color(Srgb::new(r, g, b).into_format::<f32>())
}

/// Colors that screens cannot show get grayer.
fn from_oklch(color: Oklch) -> u32 {
    let share = |step: u8| f32::from(step) / 50.;
    let shown = (0..=50).rev().find_map(|step| {
        let color = Oklch::new(color.l, color.chroma * share(step), color.hue);
        let rgb = Srgb::from_color_unclamped(color);
        // Rounded numbers of a color at the edge may be just outside.
        let fits = |channel: f32| (-0.01..=1.01).contains(&channel);
        [rgb.red, rgb.green, rgb.blue]
            .into_iter()
            .all(fits)
            .then_some(rgb)
    });
    let rgb = shown.unwrap_or_else(|| Srgb::from_color(color));
    let channel = |channel: f32| (channel.clamp(0., 1.) * 255.).round() as u8;
    u32::from_be_bytes([0, channel(rgb.red), channel(rgb.green), channel(rgb.blue)])
}

/// The color, or the closest lighter or darker one that is readable on `background`.
pub fn readable(color: u32, background: u32) -> u32 {
    if contrast(color, background) >= READABLE {
        return color;
    }
    // At least one of them is readable on any background.
    let gets_lighter = contrast(0xffffff, background) >= contrast(0, background);
    let start = to_oklch(color);
    (1..=100)
        .map(|step| {
            let by = f32::from(step as u8) / 100.;
            let lightness = start.l + if gets_lighter { by } else { -by };
            from_oklch(Oklch::new(lightness.clamp(0., 1.), start.chroma, start.hue))
        })
        .find(|color| contrast(*color, background) >= READABLE)
        .unwrap_or(if gets_lighter { 0xffffff } else { 0 })
}

/// 16 colors with the strength of `base`, which is one of them if it is readable.
pub fn generate_palette(base: u32, foreground: u32, background: u32) -> [u32; 16] {
    let is_light = luma(background) > luma(foreground);
    let gray = |share| mix(background, foreground, share);
    let (black, white) = if is_light { (1., 0.25) } else { (0.2, 0.85) };
    let (bright_black, bright_white) = if is_light { (0.65, 0.1) } else { (0.45, 1.) };
    let start = to_oklch(base);
    let distance = |hue: f32| {
        let apart = (start.hue.into_positive_degrees() - hue).rem_euclid(360.);
        apart.min(360. - apart)
    };
    let nearest = HUES
        .into_iter()
        .min_by(|a, b| distance(*a).total_cmp(&distance(*b)));
    let color = |hue: f32, lighter: f32| {
        let hue = if Some(hue) == nearest {
            start.hue
        } else {
            hue.into()
        };
        let lightness = (start.l + lighter).clamp(0., 1.);
        let color = from_oklch(Oklch::new(lightness, start.chroma, hue));
        readable(color, background)
    };
    let mut palette = [0; 16];
    (palette[0], palette[7]) = (gray(black), gray(white));
    (palette[8], palette[15]) = (gray(bright_black), gray(bright_white));
    for (index, hue) in HUES.into_iter().enumerate() {
        palette[index + 1] = color(hue, 0.);
        palette[index + 9] = color(hue, if is_light { -0.08 } else { 0.08 });
    }
    if let Some(index) = HUES.iter().position(|hue| Some(*hue) == nearest) {
        palette[index + 1] = readable(base, background);
    }
    palette
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn empty_dir(name: &str) -> PathBuf {
        let name = format!("nt-edit-{name}-{}", std::process::id());
        let dir = std::env::temp_dir().join(name);
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("themes")).unwrap();
        dir
    }

    #[test]
    fn a_built_in_theme_is_copied() {
        let dir = empty_dir("built-in");
        let changes = Changes::from([(Slot::Ansi(6), 0x112233), (Slot::Cursor, 0x445566)]);
        let shown = preview_colors(&dir, "null-dark", &changes).unwrap();
        assert_eq!(shown.dark.colors.palette[6], 0x112233);
        assert!(
            theme::themes(&dir)
                .iter()
                .all(|name| !name.ends_with("custom"))
        );

        let saved = save_colors(&dir, "null-dark", &changes, true).unwrap();
        assert_eq!(saved.dark.colors, shown.dark.colors);
        assert_eq!(saved.looks.theme(true), "null-dark-custom");
        save_colors(&dir, "null-dark", &changes, true).unwrap();
        assert!(dir.join("themes/null-dark-custom-2.toml").exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_rest_of_a_theme_stays() {
        let dir = empty_dir("own");
        let file = dir.join("themes/mine.toml");
        let old = "# Mine\ninherits = \"null-light\"\n\n[terminal]\ncursor = \"#000000\" # dark\n";
        fs::write(&file, old).unwrap();
        fs::write(dir.join("config.toml"), "appearance.theme = \"mine\"\n").unwrap();
        let light = load(&dir).unwrap().dark.colors.clone();

        let changes = Changes::from([(Slot::Cursor, 0xabcdef), (Slot::Ansi(1), 0x112233)]);
        let saved = save_colors(&dir, "mine", &changes, true).unwrap();
        let text = fs::read_to_string(&file).unwrap();
        assert!(text.starts_with("# Mine\ninherits"), "{text}");
        assert!(text.contains("cursor = \"#abcdef\" # dark\n"), "{text}");
        assert_eq!(saved.dark.colors.palette[1], 0x112233);
        assert_eq!(saved.dark.colors.palette[2..], light.palette[2..]);

        fs::write(&file, "terminal.palette = [\"#000000\"]").unwrap();
        assert!(save_colors(&dir, "mine", &changes, true).is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn colors_are_read_and_written() {
        for color in [
            0, 0xffffff, 0xff0000, 0x00ff00, 0x0000ff, 0x88c0d0, 0x7f7f7f,
        ] {
            let read = parse_color(&oklch_text(color)).unwrap();
            for (a, b) in read.to_be_bytes().into_iter().zip(color.to_be_bytes()) {
                assert!(a.abs_diff(b) <= 4, "{color:06x} became {read:06x}");
            }
        }
        assert_eq!(parse_color(" #88C0D0 "), Some(0x88c0d0));
        assert_eq!(parse_color("88c0d0"), Some(0x88c0d0));
        for wrong in [
            "",
            "#88c0d",
            "#88c0dg",
            "oklch(1 2)",
            "oklch(2 0 0)",
            "oklch(a b c)",
        ] {
            assert_eq!(parse_color(wrong), None, "{wrong}");
        }
    }

    #[test]
    fn generated_colors_are_readable() {
        for (foreground, background) in [(0xd8dee9, 0x0f1117), (0x202020, 0xf7f8fa)] {
            for base in [0x88c0d0, 0xff0000, 0x101010, 0xffffff] {
                let palette = generate_palette(base, foreground, background);
                for color in palette[1..7].iter().chain(&palette[9..15]) {
                    assert!(contrast(*color, background) >= READABLE, "{color:06x}");
                }
            }
        }
        assert_eq!(generate_palette(0x88c0d0, 0xd8dee9, 0x0f1117)[6], 0x88c0d0);
        assert_eq!(readable(0x88c0d0, 0x0f1117), 0x88c0d0);
        assert!(contrast(readable(0x777777, 0x767676), 0x767676) >= READABLE);
    }
}
