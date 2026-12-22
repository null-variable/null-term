//! Reads `config.toml` and the theme files next to it.

mod theme;

use serde::{Deserialize, de::DeserializeOwned};
use std::{
    collections::BTreeMap,
    env, fs,
    io::ErrorKind,
    ops::RangeInclusive,
    path::{Path, PathBuf},
    sync::Arc,
};
pub use theme::Colors;

const FILE: &str = "config.toml";
const DEFAULT_PROFILE: &str = "default";
const DEFAULT_FAMILY: &str = if cfg!(target_os = "macos") {
    "Menlo"
} else if cfg!(windows) {
    "Consolas"
} else {
    "DejaVu Sans Mono"
};
const DEFAULT_KEYMAP: &str = if cfg!(target_os = "macos") {
    include_str!("../../../assets/keymaps/macos.toml")
} else if cfg!(windows) {
    include_str!("../../../assets/keymaps/windows.toml")
} else {
    include_str!("../../../assets/keymaps/linux.toml")
};
pub const FONT_SIZES: RangeInclusive<f32> = 4.0..=128.0;

/// Everything that decides how the terminal looks. Replaced as a whole when a setting changes.
#[derive(Clone, Debug, PartialEq)]
pub struct Appearance {
    pub font: Font,
    pub colors: Colors,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Font {
    pub family: String,
    pub size: f32,
    /// Tried in order for characters `family` lacks, before the system's own choice.
    pub fallback: Vec<String>,
}

impl Default for Font {
    fn default() -> Self {
        Self {
            family: DEFAULT_FAMILY.into(),
            size: 13.,
            fallback: Vec::new(),
        }
    }
}

/// The names of keys and actions are not checked here.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(try_from = "KeyBindingTable")]
pub struct KeyBinding {
    pub key: String,
    pub command: Command,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    Action(String),
    /// Sent to the program as it is.
    SendText(String),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct KeyBindingTable {
    key: String,
    action: Option<String>,
    send_text: Option<String>,
}

impl TryFrom<KeyBindingTable> for KeyBinding {
    type Error = String;

    fn try_from(table: KeyBindingTable) -> Result<Self, String> {
        let key = table.key;
        let command = match (table.action, table.send_text) {
            (Some(action), None) => Command::Action(action),
            (None, Some(text)) => Command::SendText(text),
            _ => return Err(format!("\"{key}\" needs either an action or send_text")),
        };
        Ok(Self { key, command })
    }
}

/// The settings, with the appearance resolved for both of the system's modes.
#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    pub dark: Arc<Appearance>,
    pub light: Arc<Appearance>,
    /// The defaults, then the user's. Later ones win.
    pub keybindings: Vec<KeyBinding>,
}

impl Default for Config {
    fn default() -> Self {
        // Built-in themes are not read from the directory.
        resolve(ConfigFile::default(), Path::new("")).expect("the defaults are valid")
    }
}

// Unknown keys are errors, so that a misspelled or unsupported setting is not silently ignored.
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct ConfigFile {
    appearance: AppearanceTable,
    keybindings: Vec<KeyBinding>,
}

#[derive(Deserialize)]
#[serde(default, deny_unknown_fields)]
struct AppearanceTable {
    theme: ThemeChoice,
    profile: String,
    profiles: BTreeMap<String, Profile>,
}

impl Default for AppearanceTable {
    fn default() -> Self {
        Self {
            theme: ThemeChoice::BySystem {
                dark: theme::DARK.into(),
                light: theme::LIGHT.into(),
            },
            profile: DEFAULT_PROFILE.into(),
            profiles: BTreeMap::new(),
        }
    }
}

#[derive(Deserialize)]
#[serde(
    untagged,
    expecting = "expected a theme name or { dark = \"...\", light = \"...\" }"
)]
enum ThemeChoice {
    Always(String),
    BySystem { dark: String, light: String },
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Profile {
    font: Font,
}

/// Where the settings are, unless the environment names no home.
pub fn dir() -> Option<PathBuf> {
    let absolute = |name| {
        env::var_os(name)
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
    };
    let base = if cfg!(windows) {
        absolute("APPDATA")
    } else {
        absolute("XDG_CONFIG_HOME").or_else(|| Some(absolute("HOME")?.join(".config")))
    };
    Some(base?.join("null-term"))
}

/// Without a file, the defaults apply. The error is one line to show the user.
pub fn load(dir: &Path) -> Result<Config, String> {
    let file = match fs::read_to_string(dir.join(FILE)) {
        Ok(text) => parse(&text, FILE)?,
        Err(error) if error.kind() == ErrorKind::NotFound => ConfigFile::default(),
        Err(error) => return Err(format!("{FILE}: {error}")),
    };
    resolve(file, dir)
}

fn resolve(file: ConfigFile, dir: &Path) -> Result<Config, String> {
    let AppearanceTable {
        theme,
        profile: name,
        mut profiles,
    } = file.appearance;
    let font = match profiles.remove(&name) {
        Some(profile) => profile.font,
        None if name == DEFAULT_PROFILE => Font::default(),
        None => return Err(format!("{FILE}: there is no profile \"{name}\"")),
    };
    if !FONT_SIZES.contains(&font.size) {
        return Err(format!(
            "{FILE}: the font size must be from {} to {}",
            FONT_SIZES.start(),
            FONT_SIZES.end()
        ));
    }
    let appearance = |theme: &str| {
        let colors = theme::load(theme, dir)?;
        let font = font.clone();
        Ok::<_, String>(Arc::new(Appearance { font, colors }))
    };
    let (dark, light) = match theme {
        ThemeChoice::Always(theme) => {
            let always = appearance(&theme)?;
            (always.clone(), always)
        }
        ThemeChoice::BySystem { dark, light } => (appearance(&dark)?, appearance(&light)?),
    };
    let mut keybindings = parse::<ConfigFile>(DEFAULT_KEYMAP, "the default keymap")?.keybindings;
    keybindings.extend(file.keybindings);
    Ok(Config {
        dark,
        light,
        keybindings,
    })
}

fn parse<T: DeserializeOwned>(text: &str, file: &str) -> Result<T, String> {
    toml::from_str(text).map_err(|error| {
        let message = error.message().replace('\n', " ");
        match error.span().and_then(|span| text.get(..span.start)) {
            Some(before) => {
                let line = before.matches('\n').count() + 1;
                format!("{file}, line {line}: {message}")
            }
            None => format!("{file}: {message}"),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Loads these files from a directory of their own.
    fn load_files(name: &str, files: &[(&str, &str)]) -> Result<Config, String> {
        let dir = env::temp_dir().join(format!("nt-config-{name}-{}", std::process::id()));
        fs::create_dir_all(dir.join("themes")).unwrap();
        for (file, text) in files {
            fs::write(dir.join(file), text).unwrap();
        }
        let result = load(&dir);
        fs::remove_dir_all(&dir).unwrap();
        result
    }

    #[test]
    fn a_missing_or_empty_file_means_the_defaults() {
        assert_eq!(load_files("missing", &[]), Ok(Config::default()));
        let empty = load_files("empty", &[(FILE, "")]);
        assert_eq!(empty, Ok(Config::default()));
        let Config { dark, light, .. } = Config::default();
        assert_eq!(dark.colors.background, 0x0f1117);
        assert_eq!(light.colors.background, 0xf7f8fa);
    }

    #[test]
    fn the_chosen_profile_sets_the_font() {
        let text = r#"
            [appearance]
            theme = "null-light"
            profile = "big"
            [appearance.profiles.default]
            font = { size = 10 }
            [appearance.profiles.big]
            font = { family = "Mono", size = 20.5, fallback = ["Hangul"] }
        "#;
        let config = load_files("profile", &[(FILE, text)]).unwrap();
        assert_eq!(config.dark, config.light);
        assert_eq!(
            config.dark.font,
            Font {
                family: "Mono".into(),
                size: 20.5,
                fallback: vec!["Hangul".into()],
            }
        );
    }

    #[test]
    fn themes_inherit_what_they_leave_out() {
        let config = "appearance.theme = \"child\"";
        // The status bar and agents do not exist yet, but their colors are no mistake.
        let child = r##"
            name = "Child"
            inherits = "parent"
            [terminal]
            cursor = "#010203"
            [ui]
            tab.active.background = "#1a1d26"
            status_bar.background = "#0b0d12"
            agent.waiting = "#ebcb8b"
        "##;
        let parent = r##"
            kind = "light"
            [terminal]
            cursor = "#ffffff"
            foreground = "#111111"
            [ui]
            border = "#222222"
        "##;
        let files = [
            (FILE, config),
            ("themes/child.toml", child),
            ("themes/parent.toml", parent),
        ];
        let colors = load_files("inherit", &files).unwrap().dark.colors.clone();
        let light = Config::default().light.colors.clone();
        assert_eq!(colors.cursor, 0x010203);
        assert_eq!(colors.foreground, 0x111111);
        assert_eq!(colors.background, light.background);
        assert_eq!(colors.palette, light.palette);
        assert_eq!(colors.active_tab, 0x1a1d26);
        assert_eq!(colors.border, 0x222222);
        // Nothing sets the accent, so it comes from the palette.
        assert_eq!(colors.accent, light.palette[4]);
    }

    #[test]
    fn the_users_keys_follow_the_defaults() {
        let text = r#"
            [[keybindings]]
            key = "cmd-d"
            action = "none"
            [[keybindings]]
            key = "f5"
            send_text = "\u001b[15~"
        "#;
        let keys = load_files("keys", &[(FILE, text)]).unwrap().keybindings;
        let defaults = Config::default().keybindings;
        let (first, last) = keys.split_at(defaults.len());
        assert_eq!(first, defaults);
        let binding = |key: &str, command| KeyBinding {
            key: key.into(),
            command,
        };
        let none = Command::Action("none".into());
        let text = Command::SendText("\u{1b}[15~".into());
        assert_eq!(last, [binding("cmd-d", none), binding("f5", text)]);
    }

    #[test]
    fn mistakes_are_explained() {
        let theme = |text| {
            let config = (FILE, "appearance.theme = \"mine\"");
            load_files("bad-theme", &[config, ("themes/mine.toml", text)]).unwrap_err()
        };
        let config = |text| load_files("bad-config", &[(FILE, text)]).unwrap_err();
        for (error, expected) in [
            (config("\n[appearance"), "config.toml, line 2: "),
            (config("[appearence]"), "unknown field `appearence`"),
            (config("appearance.theme = 3"), "expected a theme name"),
            (config("appearance.theme = \"none\""), "themes/none.toml: "),
            (
                config("appearance.profile = \"none\""),
                "no profile \"none\"",
            ),
            (
                config("[[keybindings]]\nkey = \"f5\""),
                "\"f5\" needs either an action or send_text",
            ),
            (
                config("[[keybindings]]\nkey = \"f5\"\naction = \"a\"\nsend_text = \"b\""),
                "\"f5\" needs either an action or send_text",
            ),
            (
                config("appearance.profiles.default.font.size = 0"),
                "from 4 to 128",
            ),
            (
                config("appearance.profiles.default.font.size = nan"),
                "from 4 to 128",
            ),
            (
                theme("[terminal]\ncursor = \"red\""),
                "themes/mine.toml, line 2: \"red\" is not a color",
            ),
            (theme("terminal.palette = [\"#000000\"]"), "line 1: "),
            (theme("inherits = \"mine\""), "inherits itself"),
        ] {
            assert!(error.contains(expected), "{error:?} lacks {expected:?}");
            assert!(!error.contains('\n'), "{error:?}");
        }
    }
}
