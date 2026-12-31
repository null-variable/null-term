use schemars::{Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Deserializer};
use std::{collections::BTreeMap, fs, path::Path};

pub const DARK: &str = "null-dark";
pub const LIGHT: &str = "null-light";

/// Colors as `0xrrggbb`.
#[derive(Clone, Debug, PartialEq)]
pub struct Colors {
    /// How much of their color the ones that programs choose themselves keep, from 0 to 1.
    pub saturation: f32,
    pub foreground: u32,
    pub background: u32,
    pub cursor: u32,
    /// Of the character under a block cursor.
    pub cursor_text: u32,
    pub selection: u32,
    pub palette: [u32; 16],
    /// Replacements for colors 16 to 255 of the xterm palette.
    pub indexed: BTreeMap<u8, u32>,
    pub search_match: u32,
    pub current_match: u32,
    pub link: u32,
    pub accent: u32,
    pub tab_bar: u32,
    pub active_tab: u32,
    pub border: u32,
    /// Less important text.
    pub muted: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ThemeFile {
    #[serde(rename = "name")]
    _name: Option<String>,
    #[serde(default)]
    kind: Kind,
    inherits: Option<String>,
    #[serde(default)]
    terminal: Terminal,
    #[serde(default)]
    ui: Ui,
}

/// Which built-in theme fills the gaps when a theme names none.
#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Kind {
    #[default]
    Dark,
    Light,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Terminal {
    foreground: Option<Color>,
    background: Option<Color>,
    cursor: Option<Color>,
    cursor_text: Option<Color>,
    selection_background: Option<Color>,
    palette: Option<[Color; 16]>,
    indexed: BTreeMap<Index, Color>,
    search_match: Option<Color>,
    current_match: Option<Color>,
    link: Option<Color>,
}

/// A color of the xterm palette after the first 16.
#[derive(Clone, Copy, Deserialize, Eq, Ord, PartialEq, PartialOrd)]
#[serde(try_from = "String")]
struct Index(u8);

impl TryFrom<String> for Index {
    type Error = String;

    fn try_from(text: String) -> Result<Self, String> {
        text.parse()
            .ok()
            .filter(|index| *index >= 16)
            .map(Index)
            .ok_or_else(|| format!("\"{text}\" is not a color number from 16 to 255"))
    }
}

/// Themes may also color parts of the UI that do not exist yet, so unknown keys are no error.
#[derive(Default, Deserialize)]
#[serde(default)]
struct Ui {
    accent: Option<Color>,
    border: Option<Color>,
    tab_bar: Surface,
    tab: Tab,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Tab {
    active: Surface,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Surface {
    background: Option<Color>,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(try_from = "String")]
pub(crate) struct Color(pub(crate) u32);

impl TryFrom<String> for Color {
    type Error = String;

    fn try_from(text: String) -> Result<Self, String> {
        text.strip_prefix('#')
            .filter(|hex| hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
            .and_then(|hex| u32::from_str_radix(hex, 16).ok())
            .map(Color)
            .ok_or_else(|| format!("\"{text}\" is not a color like \"#1a2b3c\""))
    }
}

/// Reads a color outside of themes.
pub fn color<'de, D: Deserializer<'de>>(from: D) -> Result<Option<u32>, D::Error> {
    Ok(Option::<Color>::deserialize(from)?.map(|color| color.0))
}

pub fn color_schema(_: &mut SchemaGenerator) -> Schema {
    json_schema!({ "type": "string", "pattern": "^#[0-9a-fA-F]{6}$" })
}

/// Names and files.
const BUILT_IN: [(&str, &str); 5] = [
    (DARK, include_str!("../../../assets/themes/null-dark.toml")),
    (
        LIGHT,
        include_str!("../../../assets/themes/null-light.toml"),
    ),
    (
        "null-high-contrast-dark",
        include_str!("../../../assets/themes/null-high-contrast-dark.toml"),
    ),
    (
        "null-high-contrast-light",
        include_str!("../../../assets/themes/null-high-contrast-light.toml"),
    ),
    (
        "null-color-blind",
        include_str!("../../../assets/themes/null-color-blind.toml"),
    ),
];

pub fn built_in(name: &str) -> Option<&'static str> {
    let mut themes = BUILT_IN.iter();
    themes
        .find(|(each, _)| *each == name)
        .map(|(_, text)| *text)
}

/// The names of the built-in themes, then of those in the settings directory.
pub fn themes(dir: &Path) -> Vec<String> {
    let files = fs::read_dir(dir.join("themes")).into_iter().flatten();
    let mut own: Vec<_> = files
        .filter_map(|file| {
            let path = file.ok()?.path();
            let is_theme = path.extension()? == "toml";
            let name = path.file_stem()?.to_str()?;
            (is_theme && built_in(name).is_none()).then(|| name.to_owned())
        })
        .collect();
    own.sort();
    let built_in = BUILT_IN.iter().map(|(name, _)| (*name).to_owned());
    built_in.chain(own).collect()
}

pub fn load(name: &str, dir: &Path) -> Result<Colors, String> {
    load_with(name, None, dir)
}

/// `text` takes the place of what the theme `name` has.
pub fn load_with(name: &str, text: Option<&str>, dir: &Path) -> Result<Colors, String> {
    // From the theme itself to the built-in one it builds on.
    let mut names = Vec::new();
    let mut chain = Vec::new();
    let mut next = Some(name.to_owned());
    while let Some(name) = next {
        if names.contains(&name) {
            return Err(format!("the theme \"{name}\" inherits itself"));
        }
        let file = format!("themes/{name}.toml");
        let built_in = built_in(&name);
        let given = text.filter(|_| names.is_empty()).or(built_in);
        let theme: ThemeFile = match given {
            Some(text) => crate::parse(text, &file)?,
            None => {
                let text = fs::read_to_string(dir.join(&file))
                    .map_err(|error| format!("{file}: {error}"))?;
                crate::parse(&text, &file)?
            }
        };
        next = match (built_in, &theme.inherits, theme.kind) {
            (Some(_), ..) => None,
            (None, Some(parent), _) => Some(parent.clone()),
            (None, None, Kind::Dark) => Some(DARK.into()),
            (None, None, Kind::Light) => Some(LIGHT.into()),
        };
        names.push(name);
        chain.push(theme);
    }
    Ok(colors(&chain))
}

fn colors(chain: &[ThemeFile]) -> Colors {
    const COMPLETE: &str = "built-in themes set every terminal color";
    let terminal = |get: fn(&Terminal) -> Option<Color>| {
        let color = chain.iter().find_map(|theme| get(&theme.terminal));
        color.expect(COMPLETE).0
    };
    let ui = |get: fn(&Ui) -> Option<Color>| {
        let color = chain.iter().find_map(|theme| get(&theme.ui));
        color.map(|color| color.0)
    };
    let palette = chain.iter().find_map(|theme| theme.terminal.palette);
    let palette = palette.expect(COMPLETE).map(|color| color.0);
    let optional = |get: fn(&Terminal) -> Option<Color>| {
        let color = chain.iter().find_map(|theme| get(&theme.terminal));
        color.map(|color| color.0)
    };
    // The theme itself comes last, so that its colors win.
    let indexed = chain.iter().rev().flat_map(|theme| &theme.terminal.indexed);
    let indexed = indexed.map(|(index, color)| (index.0, color.0)).collect();
    let accent = ui(|ui| ui.accent).unwrap_or(palette[4]);
    let foreground = terminal(|colors| colors.foreground);
    let background = terminal(|colors| colors.background);
    let is_light = luma(background) > luma(foreground);
    // Black behind a dark terminal would hardly differ from it, so the bars are lighter there.
    let (bar, line) = match is_light {
        true => (mix(background, 0, 0.03), 0.08),
        false => (mix(background, foreground, 0.06), 0.2),
    };
    Colors {
        saturation: 1.,
        foreground,
        background,
        cursor: terminal(|colors| colors.cursor),
        cursor_text: optional(|colors| colors.cursor_text).unwrap_or(background),
        selection: terminal(|colors| colors.selection_background),
        palette,
        indexed,
        search_match: optional(|colors| colors.search_match)
            .unwrap_or(mix(background, palette[3], 0.25)),
        current_match: optional(|colors| colors.current_match)
            .unwrap_or(mix(background, palette[3], 0.5)),
        link: optional(|colors| colors.link).unwrap_or(accent),
        accent,
        tab_bar: ui(|ui| ui.tab_bar.background).unwrap_or(bar),
        active_tab: ui(|ui| ui.tab.active.background).unwrap_or(background),
        border: ui(|ui| ui.border).unwrap_or(mix(background, foreground, line)),
        muted: mix(background, foreground, 0.55),
    }
}

impl Colors {
    pub(crate) fn desaturate(&mut self, saturation: f32) {
        self.saturation = saturation;
        let single = [
            &mut self.foreground,
            &mut self.background,
            &mut self.cursor,
            &mut self.cursor_text,
            &mut self.selection,
            &mut self.search_match,
            &mut self.current_match,
            &mut self.link,
            &mut self.accent,
            &mut self.tab_bar,
            &mut self.active_tab,
            &mut self.border,
            &mut self.muted,
        ];
        let listed = self.palette.iter_mut().chain(self.indexed.values_mut());
        for color in single.into_iter().chain(listed) {
            *color = desaturate(*color, saturation);
        }
    }
}

/// `saturation` is how much of its color is left, from 0 for a gray of like brightness to 1.
pub fn desaturate(color: u32, saturation: f32) -> u32 {
    let gray = (luma(color) as f32 / 10.).round() as u8;
    mix(u32::from_be_bytes([0, gray, gray, gray]), color, saturation)
}

/// `share` is how much of `b` the result has.
pub fn mix(a: u32, b: u32, share: f32) -> u32 {
    let (a, b) = (a.to_be_bytes(), b.to_be_bytes());
    u32::from_be_bytes(std::array::from_fn(|i| {
        (a[i] as f32 + (b[i] as f32 - a[i] as f32) * share).round() as u8
    }))
}

/// The contrast ratio of WCAG 2, from 1 to 21.
pub fn contrast(a: u32, b: u32) -> f32 {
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

pub fn luma(color: u32) -> u32 {
    let [_, r, g, b] = color.to_be_bytes().map(u32::from);
    r * 3 + g * 6 + b
}
