//! Turns themes into the color themes of other terminals.

use crate::{
    import::NAMES,
    theme::{Colors, contrast, load},
};
use serde_json::{Map, Value, json};
use std::path::Path;

type Format = fn(&str, &Colors) -> String;

const FORMATS: [(&str, Format); 7] = [
    ("iterm2", iterm2),
    ("alacritty", alacritty),
    ("ghostty", ghostty),
    ("kitty", kitty),
    ("wezterm", wezterm),
    ("windows-terminal", windows_terminal),
    ("vscode", vscode),
];

/// The theme `name` as the text of a file for another terminal.
pub fn export_theme(name: &str, format: &str, dir: &Path) -> Result<String, String> {
    let Some((_, write)) = FORMATS.iter().find(|(each, _)| *each == format) else {
        let names = FORMATS.map(|(name, _)| name).join(", ");
        return Err(format!("\"{format}\" is not one of the formats: {names}"));
    };
    Ok(write(name, &load(name, dir)?))
}

fn hex(color: u32) -> String {
    format!("#{color:06x}")
}

fn capital(name: &str) -> String {
    name[..1].to_uppercase() + &name[1..]
}

/// The palette, then the replacements for later colors.
fn numbered(colors: &Colors) -> impl Iterator<Item = (usize, u32)> {
    let indexed = colors.indexed.iter();
    let indexed = indexed.map(|(index, color)| (usize::from(*index), *color));
    colors.palette.into_iter().enumerate().chain(indexed)
}

fn iterm2(_: &str, colors: &Colors) -> String {
    let mut text = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \
         \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\">\n<dict>\n",
    );
    let named = [
        ("Background Color", colors.background),
        ("Foreground Color", colors.foreground),
        ("Bold Color", colors.foreground),
        ("Cursor Color", colors.cursor),
        ("Cursor Text Color", colors.cursor_text),
        ("Selection Color", colors.selection),
        ("Selected Text Color", colors.foreground),
        ("Link Color", colors.link),
    ];
    let named = named.map(|(name, color)| (name.to_owned(), color));
    let palette = colors.palette.iter().enumerate();
    let palette = palette.map(|(index, color)| (format!("Ansi {index} Color"), *color));
    for (name, color) in named.into_iter().chain(palette) {
        let [_, red, green, blue] = color.to_be_bytes().map(|part| f64::from(part) / 255.);
        text += &format!(
            "\t<key>{name}</key>\n\t<dict>\n\
             \t\t<key>Color Space</key>\n\t\t<string>sRGB</string>\n\
             \t\t<key>Red Component</key>\n\t\t<real>{red}</real>\n\
             \t\t<key>Green Component</key>\n\t\t<real>{green}</real>\n\
             \t\t<key>Blue Component</key>\n\t\t<real>{blue}</real>\n\t</dict>\n"
        );
    }
    text + "</dict>\n</plist>\n"
}

fn alacritty(_: &str, colors: &Colors) -> String {
    let mut text = format!(
        "[colors.primary]\nbackground = \"{}\"\nforeground = \"{}\"\n\n\
         [colors.cursor]\ncursor = \"{}\"\ntext = \"{}\"\n\n\
         [colors.selection]\nbackground = \"{}\"\ntext = \"CellForeground\"\n",
        hex(colors.background),
        hex(colors.foreground),
        hex(colors.cursor),
        hex(colors.cursor_text),
        hex(colors.selection),
    );
    for (table, row) in ["normal", "bright"].iter().zip(colors.palette.chunks(8)) {
        text += &format!("\n[colors.{table}]\n");
        for (name, color) in NAMES.iter().zip(row) {
            text += &format!("{name} = \"{}\"\n", hex(*color));
        }
    }
    for (index, color) in &colors.indexed {
        let color = hex(*color);
        text += &format!("\n[[colors.indexed_colors]]\nindex = {index}\ncolor = \"{color}\"\n");
    }
    text
}

fn ghostty(_: &str, colors: &Colors) -> String {
    let mut text = format!(
        "background = {}\nforeground = {}\ncursor-color = {}\ncursor-text = {}\n\
         selection-background = {}\nselection-foreground = {}\n",
        hex(colors.background),
        hex(colors.foreground),
        hex(colors.cursor),
        hex(colors.cursor_text),
        hex(colors.selection),
        hex(colors.foreground),
    );
    for (index, color) in numbered(colors) {
        text += &format!("palette = {index}={}\n", hex(color));
    }
    text
}

fn kitty(_: &str, colors: &Colors) -> String {
    let mut text = format!(
        "background {}\nforeground {}\ncursor {}\ncursor_text_color {}\n\
         selection_background {}\nselection_foreground none\nurl_color {}\n",
        hex(colors.background),
        hex(colors.foreground),
        hex(colors.cursor),
        hex(colors.cursor_text),
        hex(colors.selection),
        hex(colors.link),
    );
    for (index, color) in numbered(colors) {
        text += &format!("color{index} {}\n", hex(color));
    }
    text
}

fn wezterm(name: &str, colors: &Colors) -> String {
    let row = |colors: &[u32]| {
        let row = colors.iter().map(|color| format!("\"{}\"", hex(*color)));
        row.collect::<Vec<_>>().join(", ")
    };
    let mut text = format!(
        "[metadata]\nname = {}\n\n[colors]\nbackground = \"{}\"\nforeground = \"{}\"\n\
         cursor_bg = \"{}\"\ncursor_border = \"{}\"\ncursor_fg = \"{}\"\n\
         selection_bg = \"{}\"\nselection_fg = \"{}\"\nansi = [{}]\nbrights = [{}]\n",
        toml::Value::String(name.to_owned()),
        hex(colors.background),
        hex(colors.foreground),
        hex(colors.cursor),
        hex(colors.cursor),
        hex(colors.cursor_text),
        hex(colors.selection),
        hex(colors.foreground),
        row(&colors.palette[..8]),
        row(&colors.palette[8..]),
    );
    if !colors.indexed.is_empty() {
        text += "\n[colors.indexed]\n";
    }
    for (index, color) in &colors.indexed {
        text += &format!("{index} = \"{}\"\n", hex(*color));
    }
    text
}

/// This format has no color for the text under the cursor.
fn windows_terminal(name: &str, colors: &Colors) -> String {
    let mut scheme = Map::new();
    scheme.insert("name".into(), name.into());
    for (key, color) in [
        ("background", colors.background),
        ("foreground", colors.foreground),
        ("cursorColor", colors.cursor),
        ("selectionBackground", colors.selection),
    ] {
        scheme.insert(key.into(), hex(color).into());
    }
    for (index, color) in colors.palette.iter().enumerate() {
        let name = NAMES[index % 8].replace("magenta", "purple");
        let key = match index {
            0..8 => name,
            _ => format!("bright{}", capital(&name)),
        };
        scheme.insert(key, hex(*color).into());
    }
    pretty(&scheme.into())
}

fn vscode(name: &str, colors: &Colors) -> String {
    let mut found = Map::new();
    for (key, color) in [
        ("terminal.background", colors.background),
        ("terminal.foreground", colors.foreground),
        ("terminalCursor.foreground", colors.cursor),
        ("terminalCursor.background", colors.cursor_text),
        ("terminal.selectionBackground", colors.selection),
        ("editor.background", colors.background),
        ("editor.foreground", colors.foreground),
    ] {
        found.insert(key.into(), hex(color).into());
    }
    for (index, color) in colors.palette.iter().enumerate() {
        let bright = if index < 8 { "" } else { "Bright" };
        let key = format!("terminal.ansi{bright}{}", capital(NAMES[index % 8]));
        found.insert(key, hex(*color).into());
    }
    let is_light = contrast(colors.background, 0) > contrast(colors.background, 0xffffff);
    let kind = if is_light { "light" } else { "dark" };
    pretty(&json!({ "name": name, "type": kind, "colors": found }))
}

fn pretty(value: &Value) -> String {
    format!("{value:#}\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{import_theme, themes};
    use std::{env, fs};

    #[test]
    fn exported_themes_come_back_with_the_same_colors() {
        let dir = env::temp_dir().join(format!("nt-export-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("themes")).unwrap();
        let own = "[terminal]\ncursor_text = \"#010203\"\nindexed = { 16 = \"#040506\" }\n";
        fs::write(dir.join("themes/own.toml"), own).unwrap();

        for name in themes(&dir) {
            let before = load(&name, &dir).unwrap();
            for (format, _) in FORMATS {
                let file = dir.join(format!("{name} {format}"));
                fs::write(&file, export_theme(&name, format, &dir).unwrap()).unwrap();
                let after = load(&import_theme(&file, &dir).unwrap(), &dir).unwrap();
                let main = |colors: &Colors| {
                    let Colors {
                        background,
                        foreground,
                        cursor,
                        selection,
                        palette,
                        ..
                    } = *colors;
                    ([background, foreground, cursor, selection], palette)
                };
                assert_eq!(main(&after), main(&before), "{name} {format}");
                if format != "windows-terminal" {
                    assert_eq!(after.cursor_text, before.cursor_text, "{name} {format}");
                }
            }
        }
        for (format, line) in [
            ("alacritty", "index = 16\ncolor = \"#040506\"\n"),
            ("ghostty", "palette = 16=#040506\n"),
            ("kitty", "color16 #040506\n"),
            ("wezterm", "[colors.indexed]\n16 = \"#040506\"\n"),
        ] {
            let text = export_theme("own", format, &dir).unwrap();
            assert!(text.ends_with(line), "{text}");
        }

        let error = export_theme("own", "xterm", &dir).unwrap_err();
        assert!(error.contains("ghostty, kitty"), "{error}");
        assert!(export_theme("missing", "kitty", &dir).is_err());
        fs::remove_dir_all(&dir).unwrap();
    }
}
