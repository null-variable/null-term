//! Turns color themes of other terminals into theme files.

use crate::theme::{built_in, contrast, luma, mix};
use roxmltree::{Document, Node, ParsingOptions};
use serde_json::Value;
use std::{
    collections::HashMap,
    fs::{self, File},
    io::Write,
    path::Path,
};

pub const NAMES: [&str; 8] = [
    "black", "red", "green", "yellow", "blue", "magenta", "cyan", "white",
];

/// Color texts by where they are in the file, such as `colors.primary.background`.
type Found = HashMap<String, String>;

/// Adds the theme in `file` to those in the settings directory `dir`, and returns its name there.
/// Reads the formats of iTerm2, Alacritty, Ghostty, kitty, WezTerm, Windows Terminal and VS Code.
pub fn import_theme(file: &Path, dir: &Path) -> Result<String, String> {
    let shown = file.display();
    let title = file.file_stem().unwrap_or_default().to_string_lossy();
    let name = title
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join("-")
        .to_lowercase();
    if name.is_empty() {
        return Err(format!("{shown}: the file name has no letters"));
    }
    if built_in(&name).is_some() {
        return Err(format!("\"{name}\" is a built-in theme, rename the file"));
    }

    let text = fs::read_to_string(file).map_err(|error| format!("{shown}: {error}"))?;
    let theme = read(&text)
        .and_then(|found| convert(&title, &found))
        .map_err(|error| format!("{shown}: {error}"))?;

    let themes = dir.join("themes");
    let target = themes.join(format!("{name}.toml"));
    fs::create_dir_all(&themes)
        .and_then(|()| File::create_new(&target))
        .and_then(|mut file| file.write_all(theme.as_bytes()))
        .map_err(|error| format!("{}: {error}", target.display()))?;
    Ok(name)
}

fn read(text: &str) -> Result<Found, String> {
    let text = text.trim_start_matches('\u{feff}').trim_start();
    let mut found = Found::new();
    if text.starts_with('<') {
        return property_list(text);
    }
    // VS Code themes have comments and trailing commas.
    if text.starts_with(['{', '/']) {
        let value: Value = json5::from_str(text).map_err(|error| error.to_string())?;
        // The settings of VS Code have the colors of a theme under another name.
        match value.get("workbench.colorCustomizations") {
            Some(colors) => flatten(colors, "colors".into(), &mut found),
            None => flatten(&value, String::new(), &mut found),
        }
    } else if let Ok(value) = toml::from_str(text) {
        flatten(&value, String::new(), &mut found);
    } else {
        found = lines(text);
    }
    Ok(found)
}

fn flatten(value: &Value, path: String, found: &mut Found) {
    let inside = |key: &str| match path.as_str() {
        "" => key.to_owned(),
        path => format!("{path}.{key}"),
    };
    match value {
        Value::Object(table) => {
            for (key, value) in table {
                flatten(value, inside(key), found);
            }
        }
        Value::Array(values) => {
            for (index, value) in values.iter().enumerate() {
                flatten(value, inside(&index.to_string()), found);
            }
        }
        Value::String(text) => {
            found.insert(path, text.clone());
        }
        _ => {}
    }
}

/// `color0 #000000` of kitty, `background = 000000` and `palette = 0=#000000` of Ghostty.
fn lines(text: &str) -> Found {
    let split = |line: &str| {
        let (key, value) = line.split_once(|c: char| c == '=' || c.is_whitespace())?;
        let value = value.trim_start_matches(|c: char| c == '=' || c.is_whitespace());
        Some((key.to_owned(), value.trim_end().to_owned()))
    };
    text.lines()
        .map(str::trim)
        .filter(|line| !line.starts_with('#'))
        .filter_map(split)
        .filter_map(|(key, value)| match key.as_str() {
            "palette" => split(&value).map(|(index, color)| (format!("palette.{index}"), color)),
            _ => Some((key, value)),
        })
        .collect()
}

/// What a dictionary of a property list has, by key.
fn entries<'a, 'input>(node: Node<'a, 'input>) -> HashMap<String, Node<'a, 'input>> {
    node.children()
        .filter(|child| child.has_tag_name("key"))
        .filter_map(|key| Some((key.text()?.to_owned(), key.next_sibling_element()?)))
        .collect()
}

/// The XML of iTerm2: a dictionary of colors, which are dictionaries of components from 0 to 1.
fn property_list(text: &str) -> Result<Found, String> {
    let options = ParsingOptions {
        allow_dtd: true,
        ..Default::default()
    };
    let document =
        Document::parse_with_options(text, options).map_err(|error| error.to_string())?;
    let Some(colors) = document.root_element().first_element_child() else {
        return Ok(Found::new());
    };
    let color = |node| {
        let parts = entries(node);
        let part = |name: &str| {
            let share: f32 = parts.get(name)?.text()?.trim().parse().ok()?;
            Some((share.clamp(0., 1.) * 255.).round() as u8)
        };
        let (red, green) = (part("Red Component")?, part("Green Component")?);
        let blue = part("Blue Component")?;
        Some(format!("#{red:02x}{green:02x}{blue:02x}"))
    };
    Ok(entries(colors)
        .into_iter()
        .filter_map(|(key, node)| Some((key, color(node)?)))
        .collect())
}

fn convert(title: &str, found: &Found) -> Result<String, String> {
    // No name means something else in another format, so all of them can be tried on any file.
    let find = |keys: &[&str]| keys.iter().find_map(|key| found.get(*key));
    let required = |what: &str, keys: &[&str]| {
        let text = find(keys).ok_or_else(|| format!("no {what} color found"))?;
        parse(text).ok_or_else(|| format!("the {what} color \"{text}\" is not like \"#1a2b3c\""))
    };
    let (background, _) = required(
        "background",
        &[
            "colors.primary.background",
            "colors.terminal.background",
            "colors.editor.background",
            "colors.background",
            "background",
            "Background Color",
        ],
    )?;
    let over = |(color, alpha): (u32, f32)| mix(background, color, alpha);
    let foreground = over(required(
        "foreground",
        &[
            "colors.primary.foreground",
            "colors.terminal.foreground",
            "colors.editor.foreground",
            "colors.foreground",
            "foreground",
            "Foreground Color",
        ],
    )?);
    // These may also be words such as "none" or "CellForeground".
    let optional = |keys: &[&str]| find(keys).and_then(|text| parse(text)).map(over);
    let cursor = optional(&[
        "colors.cursor.cursor",
        "colors.terminalCursor.foreground",
        "colors.editorCursor.foreground",
        "colors.cursor_bg",
        "cursorColor",
        "cursor",
        "cursor-color",
        "Cursor Color",
    ])
    .unwrap_or(foreground);
    let cursor_text = optional(&[
        "colors.cursor.text",
        "colors.terminalCursor.background",
        "colors.editorCursor.background",
        "colors.cursor_fg",
        "cursor_text_color",
        "cursor-text",
        "Cursor Text Color",
    ])
    .map(|color| format!("cursor_text = \"#{color:06x}\"\n"))
    .unwrap_or_default();
    let selection = optional(&[
        "colors.selection.background",
        "colors.terminal.selectionBackground",
        "colors.editor.selectionBackground",
        "colors.selection_bg",
        "selectionBackground",
        "selection_background",
        "selection-background",
        "Selection Color",
    ])
    // Some themes also change the color of selected text, which stays the same here.
    .filter(|color| contrast(*color, foreground) >= 2.)
    .unwrap_or(mix(background, foreground, 0.2));

    let mut palette = String::new();
    for index in 0..16 {
        let (name, bright) = (NAMES[index % 8], index >= 8);
        let capital = name[..1].to_uppercase() + &name[1..];
        // Windows Terminal has its own word for magenta.
        let windows = match name {
            "magenta" => "purple",
            name => name,
        };
        let [alacritty, wezterm, code, windows] = if bright {
            [
                format!("colors.bright.{name}"),
                format!("colors.brights.{}", index - 8),
                format!("colors.terminal.ansiBright{capital}"),
                format!("bright{}{}", windows[..1].to_uppercase(), &windows[1..]),
            ]
        } else {
            [
                format!("colors.normal.{name}"),
                format!("colors.ansi.{index}"),
                format!("colors.terminal.ansi{capital}"),
                windows.to_owned(),
            ]
        };
        let color = over(required(
            &format!("{}{name}", if bright { "bright " } else { "" }),
            &[
                &alacritty,
                &wezterm,
                &code,
                &windows,
                &format!("color{index}"),
                &format!("palette.{index}"),
                &format!("Ansi {index} Color"),
            ],
        )?);
        let start = if index % 8 == 0 { "\n  " } else { " " };
        palette += &format!("{start}\"#{color:06x}\",");
    }

    let title = toml::Value::String(title.to_owned());
    let kind = if luma(background) > luma(foreground) {
        "light"
    } else {
        "dark"
    };
    Ok(format!(
        "name = {title}\nkind = \"{kind}\"\n\n[terminal]\n\
         foreground = \"#{foreground:06x}\"\nbackground = \"#{background:06x}\"\n\
         cursor = \"#{cursor:06x}\"\n{cursor_text}\
         selection_background = \"#{selection:06x}\"\n\
         palette = [{palette}\n]\n"
    ))
}

/// The color and its opacity, from `#rgb`, `#rrggbb` or `#rrggbbaa`, also with `0x` or nothing in
/// front.
fn parse(text: &str) -> Option<(u32, f32)> {
    let text = text.trim_matches(|c: char| c == '"' || c.is_whitespace());
    let hex = text
        .strip_prefix('#')
        .or_else(|| text.strip_prefix("0x"))
        .unwrap_or(text);
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let value = u32::from_str_radix(hex, 16).ok()?;
    match hex.len() {
        3 => {
            let digit = |shift: u32| ((value >> shift) & 0xf) * 0x11;
            Some((
                u32::from_be_bytes([0, digit(8) as u8, digit(4) as u8, digit(0) as u8]),
                1.,
            ))
        }
        6 => Some((value, 1.)),
        8 => Some((value >> 8, (value & 0xff) as f32 / 255.)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::load;
    use std::env;

    const TEXT: [(&str, u32); 4] = [
        ("background", 0x0a0b0c),
        ("foreground", 0xd0d1d2),
        ("cursor", 0xe0e1e2),
        ("selection", 0x303132),
    ];

    fn ansi(index: usize) -> u32 {
        index as u32 * 0x100f0e + 1
    }

    /// One line per color: `names` for those of `TEXT`, then the palette.
    fn list(
        names: [&str; 4],
        palette: impl Fn(usize) -> String,
        line: impl Fn(&str, u32) -> String,
    ) -> String {
        let text = names
            .iter()
            .zip(TEXT)
            .map(|(name, (_, color))| line(name, color));
        let palette = (0..16).map(|index| line(&palette(index), ansi(index)));
        text.chain(palette).collect()
    }

    fn directory(name: &str) -> std::path::PathBuf {
        let dir = env::temp_dir().join(format!("nt-import-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn themes_of_other_terminals_keep_their_colors() {
        let json = |name: &str, color| format!("\"{name}\": \"#{color:06x}\",\n");
        let capital = |name: &str| name[..1].to_uppercase() + &name[1..];
        let toml_row = |from: usize| {
            let row = (from..from + 8).map(|index| format!("\"#{:06x}\"", ansi(index)));
            row.collect::<Vec<_>>().join(", ")
        };
        let [background, foreground, cursor, selection] =
            TEXT.map(|(_, color)| format!("\"#{color:06x}\""));

        let iterm = list(
            [
                "Background Color",
                "Foreground Color",
                "Cursor Color",
                "Selection Color",
            ],
            |index| format!("Ansi {index} Color"),
            |name, color| {
                let [_, r, g, b] = color.to_be_bytes().map(|part| part as f32 / 255.);
                format!(
                    "<key>{name}</key>\n<dict>\n<key>Color Space</key><string>sRGB</string>\n\
                     <key>Red Component</key><real>{r}</real>\n\
                     <key>Green Component</key><real>{g}</real>\n\
                     <key>Blue Component</key><real>{b}</real>\n</dict>\n"
                )
            },
        );
        let mut alacritty = format!(
            "[colors.primary]\nbackground = {background}\nforeground = {foreground}\n\
             [colors.cursor]\ncursor = {cursor}\ntext = \"CellBackground\"\n\
             [colors.selection]\nbackground = {selection}\n"
        );
        for (table, from) in [("normal", 0), ("bright", 8)] {
            alacritty += &format!("[colors.{table}]\n");
            for (index, name) in NAMES.iter().enumerate() {
                alacritty += &format!("{name} = \"0x{:06X}\"\n", ansi(from + index));
            }
        }
        let windows = list(
            [
                "background",
                "foreground",
                "cursorColor",
                "selectionBackground",
            ],
            |index| {
                let name = NAMES[index % 8].replace("magenta", "purple");
                if index < 8 {
                    name
                } else {
                    format!("bright{}", capital(&name))
                }
            },
            json,
        );
        let code = list(
            [
                "terminal.background",
                "terminal.foreground",
                "terminalCursor.foreground",
                "terminal.selectionBackground",
            ],
            |index| {
                let bright = if index < 8 { "" } else { "Bright" };
                format!("terminal.ansi{bright}{}", capital(NAMES[index % 8]))
            },
            json,
        );

        let dir = directory("formats");
        for (file, text) in [
            (
                "iterm.itermcolors",
                format!(
                    "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \
                     \"-//Apple//DTD PLIST 1.0//EN\" \
                     \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
                     <plist version=\"1.0\"><dict>{iterm}</dict></plist>"
                ),
            ),
            ("alacritty.toml", alacritty),
            (
                "wezterm.toml",
                format!(
                    "[colors]\nbackground = {background}\nforeground = {foreground}\n\
                     cursor_bg = {cursor}\nselection_bg = {selection}\n\
                     ansi = [{}]\nbrights = [{}]\n",
                    toml_row(0),
                    toml_row(8)
                ),
            ),
            (
                "ghostty",
                list(
                    [
                        "background",
                        "foreground",
                        "cursor-color",
                        "selection-background",
                    ],
                    |index| format!("palette = {index}"),
                    |name, color| match name.starts_with("palette") {
                        true => format!("{name}=#{color:06x}\n"),
                        false => format!("{name} = {color:06x}\n"),
                    },
                ),
            ),
            (
                "kitty.conf",
                "# vim:ft=kitty\n\n".to_owned()
                    + &list(
                        ["background", "foreground", "cursor", "selection_background"],
                        |index| format!("color{index}"),
                        |name, color| format!("{name:<24} #{color:06x}\n"),
                    ),
            ),
            (
                "Windows Terminal.json",
                format!("{{\n\"name\": \"x\",\n{windows}}}"),
            ),
            (
                "code.json",
                format!(
                    "// A comment\n{{ \"type\": \"dark\", \"colors\": {{\n\
                     \"foreground\": \"#ff0000\", /* of the UI */\n{code}}},\n}}"
                ),
            ),
        ] {
            fs::write(dir.join(file), text).unwrap();
            let name = import_theme(&dir.join(file), &dir).unwrap();
            let colors = load(&name, &dir).unwrap();
            let text = [
                colors.background,
                colors.foreground,
                colors.cursor,
                colors.selection,
            ];
            assert_eq!(text, TEXT.map(|(_, color)| color), "{file}");
            assert_eq!(colors.palette, std::array::from_fn(ansi), "{file}");
        }
        assert!(dir.join("themes/windows-terminal.toml").exists());

        // Themes the user may have edited stay as they are.
        assert!(import_theme(&dir.join("kitty.conf"), &dir).is_err());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn selected_text_stays_visible() {
        let mut theme = "background #000\nforeground #fff\nselection_background #fff\n".to_owned();
        for index in 0..16 {
            theme += &format!("color{index} #888\n");
        }
        let theme = convert("", &read(&theme).unwrap()).unwrap();
        assert!(
            theme.contains("selection_background = \"#333333\""),
            "{theme}"
        );
    }

    #[test]
    fn text_under_the_cursor_keeps_its_color() {
        let mut theme = "background #000\nforeground #fff\n".to_owned();
        for index in 0..16 {
            theme += &format!("color{index} #888\n");
        }
        let found = read(&theme).unwrap();
        for key in [
            "colors.cursor.text",
            "colors.terminalCursor.background",
            "colors.editorCursor.background",
            "colors.cursor_fg",
            "cursor_text_color",
            "cursor-text",
            "Cursor Text Color",
        ] {
            let with = |color: &str| {
                let mut found = found.clone();
                found.insert(key.into(), color.into());
                convert("", &found).unwrap()
            };
            let theme = with("#010203");
            assert!(theme.contains("\ncursor_text = \"#010203\"\n"), "{theme}");
            // Without a color of its own it is that of the background.
            assert!(!with("CellBackground").contains("cursor_text"), "{key}");
        }
    }

    #[test]
    fn colors_in_vs_code_settings_are_found() {
        let settings = r##"{"workbench.colorCustomizations": {"terminal.background": "#010203"}}"##;
        let found = read(settings).unwrap();
        assert_eq!(found["colors.terminal.background"], "#010203");
    }

    #[test]
    fn unusable_themes_say_why() {
        let dir = directory("errors");
        for (file, text, expected) in [
            ("null-dark.toml", "", "is a built-in theme"),
            ("empty.toml", "", "no background color found"),
            ("word.conf", "background red\n", "\"red\" is not like"),
            (
                "part.conf",
                "background #000\nforeground #fff\ncolor0 #000\n",
                "no red color found",
            ),
        ] {
            fs::write(dir.join(file), text).unwrap();
            let error = import_theme(&dir.join(file), &dir).unwrap_err();
            assert!(error.contains(expected), "{error}");
        }
        assert!(!dir.join("themes").exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn colors_come_in_several_notations() {
        assert_eq!(parse("#1a2b3c"), Some((0x1a2b3c, 1.)));
        assert_eq!(parse("0x1A2B3C"), Some((0x1a2b3c, 1.)));
        assert_eq!(parse("\"1a2b3c\""), Some((0x1a2b3c, 1.)));
        assert_eq!(parse("#18f"), Some((0x1188ff, 1.)));
        assert_eq!(parse("#1a2b3c00"), Some((0x1a2b3c, 0.)));
        for text in ["", "#", "none", "CellForeground", "#12345", "+12345"] {
            assert_eq!(parse(text), None, "{text}");
        }
    }
}
