//! Reads `config.toml` and the theme files next to it.

mod edit;
mod entries;
mod export;
mod form;
mod hosts;
mod import;
mod schema;
mod theme;

pub use edit::{
    Changes, READABLE, Slot, colors_text, generate_palette, oklch_text, parse_color,
    preview_colors, readable, save_colors,
};
use encoding_rs::Encoding;
pub use entries::{Entry, FieldKind, List, ListField, entries, save_entry, save_keys};
pub use export::export_theme;
pub use form::{
    Kind, Setting, add_profile, join_texts, remove_profile, rename_profile, reset_setting,
    save_setting, settings, split_texts,
};
pub use hosts::{Host, HostKind, all_hosts};
pub use import::import_theme;
pub use schema::schema;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    collections::{BTreeMap, btree_map},
    env, fs,
    hash::{DefaultHasher, Hash, Hasher},
    io::ErrorKind,
    ops::RangeInclusive,
    path::{Path, PathBuf},
    sync::Arc,
};
pub use theme::{Colors, built_in, contrast, desaturate, mix, themes};
use toml::{Table, Value};
use toml_edit::{Array, ArrayOfTables, DocumentMut, InlineTable, Item, TableLike, TomlError};

/// The name of the file with the settings.
pub const FILE: &str = "config.toml";
/// Always exists, even without a table in the file.
pub const DEFAULT_PROFILE: &str = "default";
const AUTO_SHELL: &str = "auto";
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
const LINE_HEIGHTS: RangeInclusive<f32> = 0.8..=3.0;
const FONT_WEIGHTS: RangeInclusive<f32> = 100.0..=900.0;
const LETTER_SPACINGS: RangeInclusive<f32> = -5.0..=20.0;
const FONT_OFFSETS: RangeInclusive<f32> = -20.0..=20.0;
const CURSOR_THICKNESSES: RangeInclusive<f32> = 1.0..=10.0;
const BLINK_INTERVALS: RangeInclusive<f32> = 100.0..=5000.0;
const PADDINGS: RangeInclusive<f32> = 0.0..=200.0;
const WINDOW_SIZES: RangeInclusive<f32> = 200.0..=10000.0;
const WINDOW_POSITIONS: RangeInclusive<f32> = 0.0..=10000.0;
const FRACTIONS: RangeInclusive<f32> = 0.0..=1.0;
const DIVIDERS: RangeInclusive<f32> = 0.0..=20.0;
const ANGLES: RangeInclusive<f32> = 0.0..=360.0;
const IMAGE_BLURS: RangeInclusive<f32> = 0.0..=100.0;
const CONTRASTS: RangeInclusive<f32> = 1.0..=21.0;
const QUICK_TERMINAL_SIZES: RangeInclusive<f32> = 0.1..=1.0;
const MAX_SCROLLBACK: u32 = 1_000_000;

/// Everything that decides how the terminal looks. Replaced as a whole when a setting changes.
#[derive(Clone, Debug, PartialEq)]
pub struct Appearance {
    pub font: Font,
    pub text: Text,
    pub cursor: Cursor,
    pub window: Window,
    pub background: Background,
    pub pane: Pane,
    pub tab_bar: TabBar,
    pub command_blocks: CommandBlocks,
    pub colors: Colors,
}

#[derive(Clone, Debug, PartialEq, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Font {
    pub family: String,
    /// For bold, italic, and bold italic text. The main font where there is none.
    pub bold_family: Option<String>,
    pub italic_family: Option<String>,
    pub bold_italic_family: Option<String>,
    /// From 100 (thin) to 900 (black). The font's closest one is used.
    #[schemars(range(min = *FONT_WEIGHTS.start(), max = *FONT_WEIGHTS.end()))]
    pub weight: f32,
    #[schemars(range(min = *FONT_WEIGHTS.start(), max = *FONT_WEIGHTS.end()))]
    pub bold_weight: f32,
    #[schemars(range(min = *FONT_SIZES.start(), max = *FONT_SIZES.end()))]
    pub size: f32,
    /// Of the font size.
    #[schemars(range(min = *LINE_HEIGHTS.start(), max = *LINE_HEIGHTS.end()))]
    pub line_height: f32,
    /// Pixels to add to the width of each cell.
    #[schemars(range(min = *LETTER_SPACINGS.start(), max = *LETTER_SPACINGS.end()))]
    pub letter_spacing: f32,
    /// Pixels to move text down within its line, or up if negative.
    #[schemars(range(min = *FONT_OFFSETS.start(), max = *FONT_OFFSETS.end()))]
    pub offset: f32,
    /// Tried in order for characters the main font lacks, before the system's own choice.
    pub fallback: Vec<String>,
    /// Whether neighbouring characters such as `=>` can be drawn as one shape.
    pub ligatures: bool,
    /// Tags of OpenType features to turn on.
    pub features: Vec<String>,
}

impl Default for Font {
    fn default() -> Self {
        Self {
            family: DEFAULT_FAMILY.into(),
            bold_family: None,
            italic_family: None,
            bold_italic_family: None,
            weight: 400.,
            bold_weight: 700.,
            size: 13.,
            line_height: 1.2,
            letter_spacing: 0.,
            offset: 0.,
            fallback: Vec::new(),
            ligatures: false,
            features: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Text {
    /// Between text and the background of its cell, as WCAG counts it from 1 to 21. Colors that are
    /// too close get lighter or darker. Faint text is still drawn fainter than this.
    #[schemars(range(min = *CONTRASTS.start(), max = *CONTRASTS.end()))]
    pub minimum_contrast: f32,
    pub bold: Bold,
    /// Of faint text, from 0 to 1.
    #[schemars(range(min = *FRACTIONS.start(), max = *FRACTIONS.end()))]
    pub dim_opacity: f32,
}

/// How bold text stands out.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Bold {
    Font,
    /// The first eight colors of the palette turn into their bright versions.
    Bright,
    Both,
}

impl Default for Text {
    fn default() -> Self {
        Self {
            minimum_contrast: 1.,
            bold: Bold::Font,
            dim_opacity: 0.6,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Cursor {
    /// Programs can choose another one while they run.
    pub shape: CursorShape,
    /// In panes without the keyboard focus.
    pub inactive_shape: CursorShape,
    /// Of bars and underlines, in pixels.
    #[schemars(range(min = *CURSOR_THICKNESSES.start(), max = *CURSOR_THICKNESSES.end()))]
    pub thickness: f32,
    /// Programs can choose this too.
    pub blink: bool,
    /// How long the cursor stays on, and then off, in milliseconds.
    #[schemars(range(min = *BLINK_INTERVALS.start(), max = *BLINK_INTERVALS.end()))]
    pub blink_interval: f32,
    /// Slides to its new place instead of jumping, unless the system asks for less motion.
    pub smooth: bool,
}

impl Default for Cursor {
    fn default() -> Self {
        Self {
            shape: CursorShape::Block,
            inactive_shape: CursorShape::HollowBlock,
            thickness: 2.,
            blink: false,
            blink_interval: 500.,
            smooth: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CursorShape {
    Block,
    Bar,
    Underline,
    HollowBlock,
}

#[derive(Clone, Debug, PartialEq, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Window {
    /// Around the text of each pane, in pixels: above and below, then left and right.
    #[schemars(inner(range(min = *PADDINGS.start(), max = *PADDINGS.end())))]
    pub padding: [f32; 2],
    /// Of the background. Text stays opaque.
    #[schemars(range(min = *FRACTIONS.start(), max = *FRACTIONS.end()))]
    pub opacity: f32,
    /// Whether the system blurs what is behind a translucent window, where it can.
    pub blur: bool,
    /// Width and height of the first window, in pixels. Later ones open like the active window.
    #[schemars(inner(range(min = *WINDOW_SIZES.start(), max = *WINDOW_SIZES.end())))]
    pub size: [f32; 2],
    /// Of the first window, from the left and the top of the main screen. In the middle if there is
    /// none or it is not on the screen.
    #[schemars(inner(range(min = *WINDOW_POSITIONS.start(), max = *WINDOW_POSITIONS.end())))]
    pub position: Option<[f32; 2]>,
    /// Around the whole window, while a pane with this setting has the focus.
    pub border: WindowBorder,
    /// The same for all panes. Changes apply to windows opened later.
    pub titlebar: Titlebar,
    /// Of the space that `padding` leaves, instead of what is behind the text.
    #[serde(deserialize_with = "theme::color")]
    #[schemars(schema_with = "theme::color_schema")]
    pub padding_color: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Titlebar {
    /// The one of the system.
    Native,
    /// A bar of the app takes its place.
    Integrated,
    /// None, not even the window buttons.
    Hidden,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct WindowBorder {
    /// In pixels.
    #[schemars(range(min = *DIVIDERS.start(), max = *DIVIDERS.end()))]
    pub width: f32,
    /// Instead of the theme's accent color.
    #[serde(deserialize_with = "theme::color")]
    #[schemars(schema_with = "theme::color_schema")]
    pub color: Option<u32>,
}

impl Default for Window {
    fn default() -> Self {
        Self {
            padding: [12., 14.],
            opacity: 1.,
            blur: false,
            size: [1280., 800.],
            position: None,
            border: WindowBorder::default(),
            titlebar: Titlebar::Integrated,
            padding_color: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Pane {
    /// How far the panes of a split fade while another one has the focus, from 0 to 1.
    #[schemars(range(min = *FRACTIONS.start(), max = *FRACTIONS.end()))]
    pub inactive_dim: f32,
    /// How much of their color the panes of a split keep while another one has the focus, from 0
    /// for shades of gray to 1. Images and emoji stay as they are.
    #[schemars(range(min = *FRACTIONS.start(), max = *FRACTIONS.end()))]
    pub inactive_saturation: f32,
    /// How thick the lines between the panes of a split are, in pixels. The same for all panes.
    #[schemars(range(min = *DIVIDERS.start(), max = *DIVIDERS.end()))]
    pub divider: f32,
    /// Instead of the theme's border color. The same for all panes.
    #[serde(deserialize_with = "theme::color")]
    #[schemars(schema_with = "theme::color_schema")]
    pub divider_color: Option<u32>,
    /// How thick the border around the focused pane of a split is, in pixels.
    #[schemars(range(min = *DIVIDERS.start(), max = *DIVIDERS.end()))]
    pub focused_border: f32,
    /// Instead of the theme's accent color.
    #[serde(deserialize_with = "theme::color")]
    #[schemars(schema_with = "theme::color_schema")]
    pub focused_border_color: Option<u32>,
    /// Above each pane of a split, with the same names in braces as tab titles. Empty for none.
    pub title: String,
}

impl Default for Pane {
    fn default() -> Self {
        Self {
            inactive_dim: 0.,
            inactive_saturation: 1.,
            divider: 1.,
            divider_color: None,
            focused_border: 0.,
            focused_border_color: None,
            title: String::new(),
        }
    }
}

impl Pane {
    pub fn title(
        &self,
        title: &str,
        process: &str,
        cwd: Option<&Path>,
        host: Option<&str>,
    ) -> String {
        fill_in(&self.title, title, process, cwd, host).expect("the template was checked")
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct TabBar {
    /// Marks the tab whose focused pane has this setting. `auto` picks one of the theme's colors
    /// for each directory.
    #[schemars(schema_with = "tab_color_schema")]
    pub color: Option<TabColor>,
    /// For tabs and windows, with `{title}`, `{process}` and `{cwd}` of the focused pane.
    /// `{cwd_short}` is only the name of the directory, and `{host}` the name of the host that the
    /// pane was opened for.
    pub title: String,
}

impl Default for TabBar {
    fn default() -> Self {
        Self {
            color: None,
            title: "{title}".into(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub enum TabColor {
    Auto,
    Fixed(u32),
}

impl TryFrom<String> for TabColor {
    type Error = String;

    fn try_from(text: String) -> Result<Self, String> {
        if text == "auto" {
            return Ok(Self::Auto);
        }
        theme::Color::try_from(text).map(|color| Self::Fixed(color.0))
    }
}

fn tab_color_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
    schemars::json_schema!({ "type": "string", "pattern": "^(auto|#[0-9a-fA-F]{6})$" })
}

impl TabColor {
    /// `None` if the color depends on a directory that is not known.
    pub fn resolve(self, cwd: Option<&Path>, colors: &Colors) -> Option<u32> {
        match self {
            Self::Fixed(color) => Some(color),
            Self::Auto => {
                let mut hasher = DefaultHasher::new();
                cwd?.hash(&mut hasher);
                // Red to cyan, without black and white.
                Some(colors.palette[1 + (hasher.finish() % 6) as usize])
            }
        }
    }
}

impl TabBar {
    pub fn title(
        &self,
        title: &str,
        process: &str,
        cwd: Option<&Path>,
        host: Option<&str>,
    ) -> String {
        fill_in(&self.title, title, process, cwd, host).expect("the template was checked")
    }
}

/// What is behind the text of a pane.
#[derive(Clone, Debug, PartialEq, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Background {
    /// What the theme's background color gradually turns into.
    #[serde(deserialize_with = "theme::color")]
    #[schemars(schema_with = "theme::color_schema")]
    pub gradient_color: Option<u32>,
    /// Where the gradient leads, in degrees clockwise from the top.
    #[schemars(range(min = *ANGLES.start(), max = *ANGLES.end()))]
    pub gradient_angle: f32,
    /// Drawn over the color. A full path, or one that starts with `~/`.
    #[serde(deserialize_with = "full_path")]
    pub image: Option<PathBuf>,
    /// Of the image, from 0 to 1.
    #[schemars(range(min = *FRACTIONS.start(), max = *FRACTIONS.end()))]
    pub opacity: f32,
    pub fit: Fit,
    /// How far the image is blurred, in its own pixels.
    #[schemars(range(min = *IMAGE_BLURS.start(), max = *IMAGE_BLURS.end()))]
    pub blur: f32,
    /// Of the backgrounds that programs give their text, from 0 to 1. Inverse text keeps a solid
    /// one, because it has the color of what is behind it.
    #[schemars(range(min = *FRACTIONS.start(), max = *FRACTIONS.end()))]
    pub cell_opacity: f32,
}

/// How an image fills a pane.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Fit {
    /// Covers the pane. What does not fit is cut off.
    Fill,
    /// As large as it can be without being cut off.
    Fit,
    /// Repeated in its own size.
    Tile,
    /// Once in its own size.
    Center,
}

fn full_path<'de, D: serde::Deserializer<'de>>(from: D) -> Result<Option<PathBuf>, D::Error> {
    let path = PathBuf::from(String::deserialize(from)?);
    let full = match path.strip_prefix("~") {
        Ok(rest) => env::home_dir().map(|home| home.join(rest)),
        Err(_) => Some(path.clone()),
    };
    match full.filter(|path| path.is_absolute()) {
        Some(full) => Ok(Some(full)),
        None => Err(serde::de::Error::custom(format!(
            "\"{}\" is not a full path",
            path.display()
        ))),
    }
}

impl Default for Background {
    fn default() -> Self {
        Self {
            gradient_color: None,
            gradient_angle: 180.,
            image: None,
            opacity: 1.,
            fit: Fit::Fill,
            blur: 0.,
            cell_opacity: 1.,
        }
    }
}

/// How shell commands that ended look.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct CommandBlocks {
    /// How thick the line above each command is, in pixels.
    #[schemars(range(min = *DIVIDERS.start(), max = *DIVIDERS.end()))]
    pub separator: f32,
    /// Instead of the theme's border color.
    #[serde(deserialize_with = "theme::color")]
    #[schemars(schema_with = "theme::color_schema")]
    pub separator_color: Option<u32>,
    /// Marks commands that failed, instead of the theme's red.
    #[serde(deserialize_with = "theme::color")]
    #[schemars(schema_with = "theme::color_schema")]
    pub failed_color: Option<u32>,
    /// What the padding next to a prompt shows about how the command ended.
    pub marker: Marker,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Marker {
    /// Along all rows of the prompt.
    #[default]
    Bar,
    /// Next to the first row of the prompt.
    Dot,
    None,
}

/// Fails with the first name in braces that stands for nothing. Braces in the values stay.
fn fill_in(
    template: &str,
    title: &str,
    process: &str,
    cwd: Option<&Path>,
    host: Option<&str>,
) -> Result<String, String> {
    let cwd = cwd.map(from_home).unwrap_or_default();
    let (mut filled, mut rest) = (String::new(), template);
    while let Some((before, after)) = rest.split_once('{')
        && let Some((name, after)) = after.split_once('}')
    {
        filled += before;
        filled += &match name {
            "title" => title.into(),
            "process" => process.into(),
            "cwd" => cwd.to_string_lossy(),
            // The root has no name.
            "cwd_short" => cwd.file_name().unwrap_or(cwd.as_os_str()).to_string_lossy(),
            "host" => host.unwrap_or_default().into(),
            _ => return Err(name.to_owned()),
        };
        rest = after;
    }
    Ok(filled + rest)
}

/// Shortens the home directory to `~`.
fn from_home(path: &Path) -> PathBuf {
    let home = env::home_dir().filter(|home| !home.as_os_str().is_empty());
    match home.and_then(|home| path.strip_prefix(home).ok()) {
        // Joining nothing would add a slash.
        Some(rest) if rest.as_os_str().is_empty() => "~".into(),
        Some(rest) => Path::new("~").join(rest),
        None => path.into(),
    }
}

/// How the mux runs terminals.
#[derive(Clone, Debug, PartialEq)]
pub struct Terminal {
    /// The full path of a program, or `None` for the user's login shell.
    pub shell: Option<String>,
    /// Lines kept above the screen.
    pub scrollback: u32,
    /// Whether shells report their directory and prompts.
    pub shell_integration: bool,
    /// The standard name of what programs write and read.
    pub encoding: String,
}

/// What the system shows a notification for while null-term is in the background.
#[derive(Clone, Debug, PartialEq, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Notifications {
    /// Coding agents that wait for an answer, are done or failed.
    pub agents: bool,
    /// Shell commands that end after running for a while.
    pub long_commands: bool,
    pub long_command_seconds: u32,
    /// SSH connections that fail, and Teleport logins that end soon.
    pub connections: bool,
    /// Files that are copied, or that could not be.
    pub transfers: bool,
    /// What programs send with OSC 9 or OSC 777.
    pub programs: bool,
    pub bell: bool,
    /// When nothing is shown at all, like `22:00-08:00`, in the time zone of the system.
    #[schemars(with = "Option<String>")]
    pub quiet_hours: Option<QuietHours>,
    /// Other choices for the panes in some folders. Later ones win.
    pub workspaces: Vec<WorkspaceNotifications>,
}

/// What is left out stays as it is for all folders.
#[derive(Clone, Debug, PartialEq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceNotifications {
    /// A full path, or one that starts with `~/`, where `*` stands for any part of a name. Matches
    /// in that directory and everywhere below it.
    #[schemars(with = "String")]
    path: Directories,
    agents: Option<bool>,
    long_commands: Option<bool>,
    connections: Option<bool>,
    programs: Option<bool>,
    bell: Option<bool>,
}

impl Notifications {
    /// The choices for a pane in this folder.
    pub fn in_folder(mut self, folder: Option<&Path>) -> Self {
        let Some(folder) = folder else { return self };
        for workspace in std::mem::take(&mut self.workspaces) {
            if !workspace.path.contain(folder) {
                continue;
            }
            for (choice, value) in [
                (&mut self.agents, workspace.agents),
                (&mut self.long_commands, workspace.long_commands),
                (&mut self.connections, workspace.connections),
                (&mut self.programs, workspace.programs),
                (&mut self.bell, workspace.bell),
            ] {
                *choice = value.unwrap_or(*choice);
            }
        }
        self
    }
}

/// A part of every day, in minutes since midnight. May go past midnight.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(try_from = "String")]
pub struct QuietHours {
    from: u16,
    until: u16,
}

impl QuietHours {
    pub fn contains(self, hour: u16, minute: u16) -> bool {
        let now = hour * 60 + minute;
        if self.from < self.until {
            (self.from..self.until).contains(&now)
        } else {
            now >= self.from || now < self.until
        }
    }
}

impl TryFrom<String> for QuietHours {
    type Error = String;

    fn try_from(text: String) -> Result<Self, String> {
        let time = |text: &str| -> Option<u16> {
            let (hour, minute) = text.split_once(':')?;
            let number = |text: &str, end: u16| -> Option<u16> {
                let is_number = text.len() == 2 && text.bytes().all(|byte| byte.is_ascii_digit());
                let number = text.parse::<u16>().ok().filter(|_| is_number)?;
                (number < end).then_some(number)
            };
            Some(number(hour, 24)? * 60 + number(minute, 60)?)
        };
        let times = text
            .split_once('-')
            .and_then(|(from, until)| Some((time(from)?, time(until)?)));
        match times {
            Some((from, until)) if from != until => Ok(Self { from, until }),
            _ => Err(format!(
                "\"{text}\" must be two different times like \"22:00-08:00\""
            )),
        }
    }
}

impl Default for Notifications {
    fn default() -> Self {
        Self {
            agents: true,
            long_commands: true,
            long_command_seconds: 10,
            connections: true,
            transfers: true,
            programs: false,
            bell: false,
            quiet_hours: None,
            workspaces: Vec::new(),
        }
    }
}

const APPROVAL_TIMEOUTS: RangeInclusive<u32> = 30..=24 * 60 * 60;

/// What coding agents may do through the MCP server.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Mcp {
    pub enabled: bool,
    /// For everything below that is set to default.
    pub default_policy: McpPolicy,
    pub policy: McpRules,
    /// Seconds until a request that nobody answers is denied.
    #[schemars(range(min = *APPROVAL_TIMEOUTS.start(), max = *APPROVAL_TIMEOUTS.end()))]
    pub approval_timeout_seconds: u32,
}

impl Default for Mcp {
    fn default() -> Self {
        Self {
            enabled: true,
            default_policy: McpPolicy::Ask,
            policy: McpRules::default(),
            approval_timeout_seconds: 600,
        }
    }
}

/// What applies to each kind of thing that agents do.
#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct McpRules {
    /// Reading what other panes show. Agents may always read their own.
    pub read: McpRule,
    /// Reading the last commands of other panes and what these printed.
    pub history: McpRule,
    /// Typing text and pressing keys in a pane. This can also run commands.
    pub input: McpRule,
    /// Running a command in a new tab.
    pub run: McpRule,
    /// Running a command in the shell of an open pane.
    pub run_in_panes: McpRule,
    /// Opening a new tab or split with a shell.
    pub open: McpRule,
    /// Closing panes that the agent opened. It can never close others.
    pub close: McpRule,
    /// Creating a git branch with a folder of its own. A command to run there also needs the
    /// permission to run commands in new tabs.
    pub worktrees: McpRule,
    /// Reading, typing and running commands in panes on other computers. The stricter one of this
    /// and the permission above applies. Typing and running commands there always ask.
    pub remote: McpRule,
    /// Commands such as `rm -rf`, `sudo` or `git push --force`. They ask every time or never run.
    pub harmful: McpHarmful,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum McpHarmful {
    #[default]
    Ask,
    Deny,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum McpRule {
    #[default]
    Default,
    Ask,
    Allow,
    Deny,
}

impl McpRule {
    pub fn or(self, default: McpPolicy) -> McpPolicy {
        match self {
            Self::Default => default,
            Self::Ask => McpPolicy::Ask,
            Self::Allow => McpPolicy::Allow,
            Self::Deny => McpPolicy::Deny,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum McpPolicy {
    Ask,
    Allow,
    Deny,
}

/// Which pastes need the user's agreement.
#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ConfirmPaste {
    /// Several lines, and all that `WhenUnsafe` covers.
    #[default]
    MultiLine,
    /// Control characters, and line breaks that the program would take for Enter.
    WhenUnsafe,
    Never,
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

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct KeyBindingTable {
    /// Like `cmd-shift-d`.
    key: String,
    /// Like `tab::new`, or `none` to leave the key to the program.
    action: Option<String>,
    /// What the program gets instead of the key.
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

/// What the rules for the appearance look at.
#[derive(Clone, Debug, PartialEq)]
pub struct Conditions<'a> {
    /// Whether the system is in dark mode.
    pub dark: bool,
    /// Whether the pane is the one in its tab that gets the keys. `None` outside of panes.
    pub focused: Option<bool>,
    /// The program that has the pane's terminal. Empty if unknown and outside of panes.
    pub process: &'a str,
    /// The directory the pane is in. `None` if unknown and outside of panes.
    pub cwd: Option<&'a Path>,
    /// The name of the host the pane was opened for.
    pub host: Option<&'a str>,
    /// The tags of that host.
    pub host_tags: &'a [String],
}

/// The profile and the rules that change it. Everything in here has been checked.
#[derive(Clone, Debug, PartialEq)]
pub struct Looks {
    /// For profiles that name no theme.
    theme: ThemeChoice,
    profile: Table,
    rules: Vec<(When, Table)>,
    /// Of every theme that a profile or rule names.
    colors: BTreeMap<String, Colors>,
}

impl Looks {
    /// The name of the theme where neither the profile nor a rule names one.
    pub fn theme(&self, dark: bool) -> &str {
        self.theme.name(dark)
    }

    /// What applies outside of panes, in the dark and in the light mode.
    fn outside(&self) -> (Arc<Appearance>, Arc<Appearance>) {
        let outside = |dark| {
            Arc::new(self.appearance(&Conditions {
                dark,
                focused: None,
                process: "",
                cwd: None,
                host: None,
                host_tags: &[],
            }))
        };
        (outside(true), outside(false))
    }

    /// Later rules win over earlier ones, and all of them over the profile.
    pub fn appearance(&self, conditions: &Conditions) -> Appearance {
        let mut merged = Table::new();
        for (when, profile) in self.rules.iter().rev() {
            if when.matches(conditions) {
                fill(&mut merged, profile);
            }
        }
        fill(&mut merged, &self.profile);
        let profile: Profile = merged.try_into().expect("every part was checked");
        let theme = profile.theme.as_ref().unwrap_or(&self.theme);
        let theme = theme.name(conditions.dark);
        let mut appearance = Appearance {
            font: profile.font,
            text: profile.text,
            cursor: profile.cursor,
            window: profile.window,
            background: profile.background,
            pane: profile.pane,
            tab_bar: profile.tab_bar,
            command_blocks: profile.command_blocks,
            colors: self.colors[theme].clone(),
        };
        if conditions.focused == Some(false) {
            appearance.desaturate(appearance.pane.inactive_saturation);
        }
        appearance
    }
}

impl Appearance {
    fn desaturate(&mut self, saturation: f32) {
        self.colors.desaturate(saturation);
        let own = [
            &mut self.window.padding_color,
            &mut self.background.gradient_color,
            &mut self.command_blocks.separator_color,
            &mut self.command_blocks.failed_color,
        ];
        for color in own.into_iter().flatten() {
            *color = desaturate(*color, saturation);
        }
    }
}

/// A terminal that a key opens over any other app.
#[derive(Clone, Debug, PartialEq, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct QuickTerminal {
    /// Shows and hides it from anywhere, such as `alt-space`. `none` turns it off.
    pub hotkey: String,
    /// The edge of the screen it is attached to.
    pub position: QuickTerminalPosition,
    /// The part of the screen it covers, from 0.1 to 1.
    #[schemars(range(min = *QUICK_TERMINAL_SIZES.start(), max = *QUICK_TERMINAL_SIZES.end()))]
    pub size: f32,
    pub monitor: QuickTerminalMonitor,
    /// Whether it hides when another window gets the keyboard.
    pub auto_hide: bool,
}

impl Default for QuickTerminal {
    fn default() -> Self {
        // Alt+Space opens the window menu on Windows.
        let hotkey = if cfg!(windows) { "ctrl-`" } else { "alt-space" };
        Self {
            hotkey: hotkey.into(),
            position: QuickTerminalPosition::Top,
            size: 0.4,
            monitor: QuickTerminalMonitor::Mouse,
            auto_hide: true,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum QuickTerminalPosition {
    Top,
    Bottom,
    Left,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum QuickTerminalMonitor {
    /// The one with the mouse pointer.
    Mouse,
    Primary,
}

/// Which new versions of the app are looked for.
#[derive(Clone, Debug, PartialEq, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Update {
    /// Whether new versions are looked for and downloaded. They are never started unasked.
    pub check: bool,
    pub channel: UpdateChannel,
}

impl Default for Update {
    fn default() -> Self {
        Self {
            check: true,
            channel: UpdateChannel::Stable,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum UpdateChannel {
    Stable,
    Nightly,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Teleport {
    /// The full path of `tsh`, if it is not found by itself.
    pub tsh_path: Option<PathBuf>,
}

const RECORDING_DAYS: RangeInclusive<u32> = 1..=3650;
const RECORDING_MEGABYTES: RangeInclusive<u32> = 1..=1024 * 1024;

/// Which panes are recorded unasked, and how long recordings stay.
#[derive(Clone, Debug, PartialEq, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Recording {
    /// Whether a recording starts once a coding agent runs in a pane.
    pub agents: bool,
    /// Folders where a recording starts once a pane enters them, as full paths or ones that start
    /// with `~/`. `*` stands for any part of a name. Everywhere below them counts too.
    #[schemars(with = "Vec<String>")]
    workspaces: Vec<Directories>,
    /// Days until a recording is removed.
    #[schemars(range(min = *RECORDING_DAYS.start(), max = *RECORDING_DAYS.end()))]
    pub keep_days: u32,
    /// For all recordings together: the oldest ones are removed first. A single one ends when it
    /// gets this large.
    #[schemars(range(min = *RECORDING_MEGABYTES.start(), max = *RECORDING_MEGABYTES.end()))]
    pub max_megabytes: u32,
}

impl Recording {
    /// Patterns of full paths.
    pub fn workspaces(&self) -> impl Iterator<Item = &str> {
        self.workspaces.iter().map(|folders| folders.0.as_str())
    }
}

impl Default for Recording {
    fn default() -> Self {
        Self {
            agents: false,
            workspaces: Vec::new(),
            keep_days: 30,
            max_megabytes: 1024,
        }
    }
}

/// The process that runs the sessions.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Mux {
    /// Whether the sessions go on after the last window closes or the app quits. After a restart
    /// of the computer, the same tabs and splits open with new shells.
    pub keep_alive: bool,
    /// Whether the panes also show their output again after a restart of the computer. It is
    /// saved to disk for that while sessions are kept running.
    pub restore_scrollback: bool,
}

impl Default for Mux {
    fn default() -> Self {
        Self {
            keep_alive: false,
            restore_scrollback: true,
        }
    }
}

const PARALLEL_TRANSFERS: RangeInclusive<u32> = 1..=10;

/// The file panel.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Files {
    /// How many files are copied at the same time over one connection. The others wait.
    #[schemars(range(min = *PARALLEL_TRANSFERS.start(), max = *PARALLEL_TRANSFERS.end()))]
    pub parallel_transfers: u32,
}

impl Default for Files {
    fn default() -> Self {
        Self {
            parallel_transfers: 3,
        }
    }
}

/// The settings, with the appearance outside of panes resolved for both of the system's modes.
#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    pub dark: Arc<Appearance>,
    pub light: Arc<Appearance>,
    pub looks: Looks,
    pub terminal: Terminal,
    pub notifications: Notifications,
    pub mcp: Mcp,
    pub quick_terminal: QuickTerminal,
    pub update: Update,
    pub teleport: Teleport,
    pub recording: Recording,
    pub mux: Mux,
    pub files: Files,
    /// Without those that only `~/.ssh/config` has. See `all_hosts`.
    pub hosts: Vec<Host>,
    pub snippets: Vec<Snippet>,
    pub acp_agents: Vec<AcpAgent>,
    /// Whether Ctrl+C copies while text is selected, except on macOS.
    pub copy_on_ctrl_c: bool,
    pub confirm_paste: ConfirmPaste,
    /// Whether `#` at an empty prompt asks an agent for commands.
    pub suggest_on_hash: bool,
    /// The defaults, then the user's. Later ones win.
    pub keybindings: Vec<KeyBinding>,
}

/// A command that the command palette types at the prompt, without running it.
#[derive(Clone, Debug, PartialEq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Snippet {
    pub name: String,
    /// One line. `{{host}}` becomes the host of the pane, or `localhost`.
    pub command: String,
}

fn check_snippets(snippets: &[Snippet]) -> Result<(), String> {
    let mut names = std::collections::HashSet::new();
    for Snippet { name, command } in snippets {
        if name.trim().is_empty() || !names.insert(name) {
            return Err(format!(
                "{FILE}: every snippet needs a name of its own, unlike \"{name}\""
            ));
        }
        // A line break would run the command.
        if command.trim().is_empty() || command.contains(char::is_control) {
            return Err(format!(
                "{FILE}: the command of the snippet \"{name}\" must be one line"
            ));
        }
    }
    Ok(())
}

/// A coding agent for the Agent Panel.
#[derive(Clone, Debug, PartialEq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AcpAgent {
    pub name: String,
    /// The program and its arguments. It must speak the Agent Client Protocol on its standard
    /// input and output.
    pub command: Vec<String>,
    /// The shell command that goes on with a conversation in a terminal, such as
    /// `claude --resume {{session}}`.
    pub resume: Option<String>,
}

fn check_acp_agents(agents: &[AcpAgent]) -> Result<(), String> {
    let mut names = std::collections::HashSet::new();
    for AcpAgent {
        name,
        command,
        resume,
    } in agents
    {
        if name.trim().is_empty() || !names.insert(name) {
            return Err(format!(
                "{FILE}: every ACP agent needs a name of its own, unlike \"{name}\""
            ));
        }
        let has_program = command.first().is_some_and(|program| !program.is_empty());
        if !has_program || command.iter().any(|arg| arg.contains('\0')) {
            return Err(format!(
                "{FILE}: the command of the ACP agent \"{name}\" must start with a program"
            ));
        }
        let is_wrong =
            |resume: &String| !resume.contains("{{session}}") || resume.contains(char::is_control);
        if resume.as_ref().is_some_and(is_wrong) {
            return Err(format!(
                "{FILE}: `resume` of the ACP agent \"{name}\" must be one line with {{{{session}}}}"
            ));
        }
    }
    Ok(())
}

impl Default for Config {
    fn default() -> Self {
        // Built-in themes are not read from the directory.
        resolve("", Path::new("")).expect("the defaults are valid")
    }
}

// Unknown keys are errors, so that a misspelled or unsupported setting is not silently ignored.
#[derive(Default, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
struct ConfigFile {
    appearance: AppearanceTable,
    terminal: TerminalTable,
    notifications: Notifications,
    mcp: Mcp,
    quick_terminal: QuickTerminal,
    update: Update,
    teleport: Teleport,
    recording: Recording,
    mux: Mux,
    files: Files,
    hosts: Vec<Host>,
    snippets: Vec<Snippet>,
    acp_agents: Vec<AcpAgent>,
    keys: KeysTable,
    /// Win over the default ones.
    #[schemars(with = "Vec<KeyBindingTable>")]
    keybindings: Vec<KeyBinding>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
struct KeysTable {
    /// Has no effect on macOS.
    copy_on_ctrl_c: CopyOnCtrlC,
    confirm_paste: ConfirmPaste,
    /// Whether `#` at an empty prompt asks the first ACP agent for commands. Has no effect
    /// without such an agent, or if the shell does not mark its prompts.
    suggest_on_hash: bool,
}

impl Default for KeysTable {
    fn default() -> Self {
        Self {
            copy_on_ctrl_c: CopyOnCtrlC::default(),
            confirm_paste: ConfirmPaste::default(),
            suggest_on_hash: true,
        }
    }
}

#[derive(Default, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum CopyOnCtrlC {
    #[default]
    WhenSelected,
    Never,
}

#[derive(Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
struct TerminalTable {
    /// The full path of a program, or `auto` for the login shell.
    shell: String,
    /// Lines kept above the screen.
    #[schemars(range(max = MAX_SCROLLBACK))]
    scrollback: u32,
    /// Whether shells report their directory and prompts.
    shell_integration: bool,
    /// What programs write and read, such as `UTF-8`, `EUC-KR` or `Shift_JIS`. A session can have
    /// its own.
    encoding: String,
}

impl Default for TerminalTable {
    fn default() -> Self {
        Self {
            shell: AUTO_SHELL.into(),
            scrollback: 10_000,
            shell_integration: true,
            encoding: "UTF-8".into(),
        }
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
struct AppearanceTable {
    /// For profiles that name no theme.
    theme: ThemeChoice,
    /// The name of the profile in use.
    profile: String,
    // Only checked here, where mistakes still have a line. `profile` reads them again, to tell
    // what each leaves out.
    #[serde(rename = "profiles")]
    _profiles: BTreeMap<String, Profile>,
    /// Change the profile where they match. Later ones win.
    rules: Vec<Rule>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Rule {
    when: When,
    profile: ProfileChoice,
}

/// All that is set has to match.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
struct When {
    os_appearance: Option<Mode>,
    focused: Option<bool>,
    /// As the system names it, which is cut off after 15 bytes on Linux and 16 on macOS.
    process: Option<String>,
    /// A full path, or one that starts with `~/`, where `*` stands for any part of a name. Matches
    /// in that directory and everywhere below it.
    #[schemars(with = "Option<String>")]
    workspace: Option<Directories>,
    /// The name of the host that the pane was opened for.
    host: Option<String>,
    /// One of the tags of that host.
    host_tag: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(try_from = "String")]
struct Directories(glob::Pattern);

impl TryFrom<String> for Directories {
    type Error = String;

    fn try_from(text: String) -> Result<Self, String> {
        let full = match text.strip_prefix('~') {
            Some(rest) if rest.is_empty() || rest.starts_with(std::path::is_separator) => {
                // The name of the home directory is not a pattern.
                env::home_dir().and_then(|home| Some(glob::Pattern::escape(home.to_str()?) + rest))
            }
            _ => Some(text.clone()),
        };
        let full = full
            .filter(|full| Path::new(full).is_absolute())
            .ok_or_else(|| format!("\"{text}\" is not a full path"))?;
        let full = full.trim_end_matches(std::path::is_separator);
        glob::Pattern::new(full)
            .map(Self)
            .map_err(|error| format!("\"{text}\" is not a valid pattern: {error}"))
    }
}

impl Directories {
    fn contain(&self, path: &Path) -> bool {
        let options = glob::MatchOptions {
            require_literal_separator: true,
            ..glob::MatchOptions::new()
        };
        path.ancestors()
            .any(|path| self.0.matches_path_with(path, options))
    }
}

impl When {
    fn matches(&self, conditions: &Conditions) -> bool {
        self.os_appearance
            .is_none_or(|mode| (mode == Mode::Dark) == conditions.dark)
            && (self.focused.is_none() || self.focused == conditions.focused)
            && (self.process.as_deref()).is_none_or(|name| name == conditions.process)
            && (self.workspace.as_ref()).is_none_or(|directories| {
                conditions.cwd.is_some_and(|cwd| directories.contain(cwd))
            })
            && (self.host.is_none() || self.host.as_deref() == conditions.host)
            && (self.host_tag.as_ref()).is_none_or(|tag| conditions.host_tags.contains(tag))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum Mode {
    Dark,
    Light,
}

#[derive(Deserialize, JsonSchema)]
#[serde(untagged, expecting = "expected the name of a profile or its settings")]
enum ProfileChoice {
    Named(String),
    Inline(#[schemars(with = "Profile")] Table),
}

impl Default for AppearanceTable {
    fn default() -> Self {
        Self {
            theme: ThemeChoice::BySystem {
                dark: theme::DARK.into(),
                light: theme::LIGHT.into(),
            },
            profile: DEFAULT_PROFILE.into(),
            _profiles: BTreeMap::new(),
            rules: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize, JsonSchema)]
#[serde(
    untagged,
    expecting = "expected a theme name or { dark = \"...\", light = \"...\" }"
)]
enum ThemeChoice {
    Always(String),
    BySystem { dark: String, light: String },
}

impl ThemeChoice {
    fn name(&self, is_dark: bool) -> &str {
        match self {
            Self::Always(theme) => theme,
            Self::BySystem { dark, .. } if is_dark => dark,
            Self::BySystem { light, .. } => light,
        }
    }
}

#[derive(Default, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
struct Profile {
    #[serde(rename = "inherits")]
    _inherits: Option<String>,
    /// Instead of the theme for all profiles.
    theme: Option<ThemeChoice>,
    font: Font,
    text: Text,
    cursor: Cursor,
    window: Window,
    background: Background,
    pane: Pane,
    tab_bar: TabBar,
    command_blocks: CommandBlocks,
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
    resolve(&read(dir)?, dir)
}

fn read(dir: &Path) -> Result<String, String> {
    match fs::read_to_string(dir.join(FILE)) {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(String::new()),
        result => result.map_err(|error| format!("{FILE}: {error}")),
    }
}

/// The settings as they would be with this theme. Where the theme follows the system, only the one
/// for the given mode changes.
pub fn preview_theme(dir: &Path, name: &str, dark: bool) -> Result<Config, String> {
    resolve(&with_theme(&read(dir)?, name, dark)?, dir)
}

/// Like `preview_theme`, but also changes the file, unless the settings would have a mistake.
pub fn save_theme(dir: &Path, name: &str, dark: bool) -> Result<Config, String> {
    save(dir, with_theme(&read(dir)?, name, dark)?)
}

/// Puts a host in the file, unless the settings would have a mistake. It takes the place of the
/// one named `replaced`, if the file has that.
pub fn save_host(dir: &Path, host: &Host, replaced: Option<&str>) -> Result<Config, String> {
    save(dir, with_host(&read(dir)?, host, replaced)?)
}

pub fn remove_host(dir: &Path, name: &str) -> Result<Config, String> {
    save(dir, without_host(&read(dir)?, name)?)
}

/// Changes what programs write and read in the file, unless the settings would have a mistake.
pub fn save_encoding(dir: &Path, name: &str) -> Result<Config, String> {
    save(
        dir,
        with_value(&read(dir)?, &["terminal", "encoding"], name)?,
    )
}

/// Changes the font size of the profile in use in the file, unless the settings would have a mistake.
pub fn save_font_size(dir: &Path, size: f32) -> Result<Config, String> {
    let text = read(dir)?;
    let file: ConfigFile = parse(&text, FILE)?;
    let profile = &file.appearance.profile;
    let path = ["appearance", "profiles", profile, "font", "size"];
    save(dir, with_value(&text, &path, f64::from(size))?)
}

/// Leaves everything that `change` does not touch as it is, with the comments.
fn edit(
    text: &str,
    change: impl FnOnce(&mut DocumentMut) -> Result<(), String>,
) -> Result<String, String> {
    let mut file = document(text)?;
    // Comments in a file without settings count as its end, and would move below the first one.
    let comments = if file.is_empty() {
        let comments = file.trailing().as_str().unwrap_or_default().to_owned();
        file.set_trailing("");
        comments
    } else {
        String::new()
    };
    change(&mut file)?;
    if !comments.is_empty() && !comments.ends_with('\n') {
        return Ok(format!("{comments}\n{file}"));
    }
    Ok(format!("{comments}{file}"))
}

fn with_value(
    text: &str,
    path: &[&str],
    value: impl Into<toml_edit::Value>,
) -> Result<String, String> {
    edit(text, |file| {
        let (last, tables) = path.split_last().expect("the path has a key");
        let mut item = file.as_item_mut();
        for key in tables {
            // Only values fit in an inline table.
            let is_inline = item.is_inline_table();
            let table = item.as_table_like_mut();
            let table = table.ok_or_else(|| format!("{FILE}: \"{key}\" must be in a table"))?;
            item = table.entry(key).or_insert_with(|| {
                if is_inline {
                    return toml_edit::value(InlineTable::new());
                }
                let mut table = toml_edit::Table::new();
                table.set_implicit(true);
                Item::Table(table)
            });
        }
        let table = item.as_table_like_mut();
        let table = table.ok_or_else(|| format!("{FILE}: \"{last}\" must be in a table"))?;
        let mut value = value.into();
        let item = table.entry(last).or_insert(Item::None);
        if let Some(old) = item.as_value() {
            *value.decor_mut() = old.decor().clone();
        }
        *item = Item::Value(value);
        Ok(())
    })
}

fn save(dir: &Path, text: String) -> Result<Config, String> {
    save_checked(dir, text, |_| Ok(()))
}

/// `check` finds mistakes that only the app knows of, before the file changes.
fn save_checked(
    dir: &Path,
    text: String,
    check: impl FnOnce(&Config) -> Result<(), String>,
) -> Result<Config, String> {
    let config = resolve(&text, dir)?;
    check(&config)?;
    fs::write(dir.join(FILE), text).map_err(|error| format!("{FILE}: {error}"))?;
    Ok(config)
}

/// Leaves everything else in the file as it is, with the comments.
fn without_value(text: &str, path: &[&str]) -> Result<String, String> {
    let mut file = document(text)?;
    let (last, tables) = path.split_last().expect("the path has a key");
    let mut item = Some(file.as_item_mut());
    for key in tables {
        item = item.and_then(|item| item.as_table_like_mut()?.get_mut(key));
    }
    if let Some(table) = item.and_then(Item::as_table_like_mut) {
        table.remove(last);
    }
    Ok(file.to_string())
}

fn document(text: &str) -> Result<DocumentMut, String> {
    text.parse()
        .map_err(|error: TomlError| format!("{FILE}: {}", error.message().replace('\n', " ")))
}

/// Leaves everything else in the file as it is, with the comments.
fn with_host(text: &str, host: &Host, replaced: Option<&str>) -> Result<String, String> {
    let mut file = document(text)?;
    let hosts = file
        .entry("hosts")
        .or_insert_with(|| Item::ArrayOfTables(ArrayOfTables::new()));
    let is_replaced = |table: &dyn TableLike| replaced.is_some() && host_name(table) == replaced;
    match hosts {
        Item::ArrayOfTables(hosts) => {
            let index = hosts.iter().position(|table| is_replaced(table));
            match index.and_then(|index| hosts.get_mut(index)) {
                Some(table) => fill_host(table, host),
                None => {
                    let mut table = toml_edit::Table::new();
                    fill_host(&mut table, host);
                    hosts.push(table);
                }
            }
        }
        Item::Value(toml_edit::Value::Array(hosts)) => {
            let index = hosts.iter().position(|host| {
                host.as_inline_table()
                    .is_some_and(|table| is_replaced(table))
            });
            let old = index.and_then(|index| hosts.get_mut(index));
            match old.and_then(|host| host.as_inline_table_mut()) {
                Some(table) => fill_host(table, host),
                None => {
                    let mut table = InlineTable::new();
                    fill_host(&mut table, host);
                    hosts.push(table);
                }
            }
        }
        _ => return Err(format!("{FILE}: the hosts must be a list")),
    }
    Ok(file.to_string())
}

/// Leaves everything else in the file as it is, with the comments.
fn without_host(text: &str, name: &str) -> Result<String, String> {
    let mut file = document(text)?;
    match file.get_mut("hosts") {
        Some(Item::ArrayOfTables(hosts)) => {
            hosts.retain(|table| host_name(table) != Some(name));
        }
        Some(Item::Value(toml_edit::Value::Array(hosts))) => hosts.retain(|host| {
            host.as_inline_table()
                .is_none_or(|table| host_name(table) != Some(name))
        }),
        _ => {}
    }
    Ok(file.to_string())
}

fn host_name(table: &dyn TableLike) -> Option<&str> {
    table.get("name")?.as_str()
}

fn fill_host(table: &mut dyn TableLike, host: &Host) {
    let Host {
        name,
        kind,
        target,
        port,
        identity_file,
        directory,
        command,
        danger,
        save_password,
        allow_plain_ftp,
        record,
        tags,
        forwards,
        ssh_options: _,
        sftp_command: _,
    } = host;
    let text = |text: &Option<String>| text.as_ref().map(toml_edit::Value::from);
    let values = [
        ("name", Some(name.into())),
        ("kind", (*kind == HostKind::Ftp).then(|| "ftp".into())),
        ("target", text(target)),
        ("identity_file", text(identity_file)),
        ("directory", text(directory)),
        ("command", text(command)),
        ("port", port.map(|port| i64::from(port.get()).into())),
        ("danger", danger.then(|| true.into())),
        ("save_password", save_password.then(|| true.into())),
        ("allow_plain_ftp", allow_plain_ftp.then(|| true.into())),
        ("record", record.then(|| true.into())),
        (
            "tags",
            (!tags.is_empty()).then(|| Array::from_iter(tags).into()),
        ),
        (
            "forwards",
            (!forwards.is_empty()).then(|| Array::from_iter(forwards).into()),
        ),
    ];
    for (key, value) in values {
        let Some(mut value) = value else {
            table.remove(key);
            continue;
        };
        if let Some(old) = table.get(key).and_then(Item::as_value) {
            *value.decor_mut() = old.decor().clone();
        }
        table.insert(key, Item::Value(value));
    }
}

/// Leaves everything else in the file as it is, with the comments.
fn with_theme(text: &str, name: &str, dark: bool) -> Result<String, String> {
    fn set(item: &mut Item, name: &str) {
        let mut value = toml_edit::Value::from(name);
        if let Some(old) = item.as_value() {
            *value.decor_mut() = old.decor().clone();
        }
        *item = Item::Value(value);
    }
    let mut file = document(text)?;
    let appearance = file.entry("appearance").or_insert_with(toml_edit::table);
    let appearance = appearance
        .as_table_like_mut()
        .ok_or_else(|| format!("{FILE}: the appearance must be a table"))?;
    let theme = appearance.entry("theme").or_insert_with(|| {
        let by_system = [("dark", theme::DARK), ("light", theme::LIGHT)];
        toml_edit::value(InlineTable::from_iter(by_system))
    });
    match theme.as_table_like_mut() {
        Some(by_system) => {
            let mode = if dark { "dark" } else { "light" };
            set(by_system.entry(mode).or_insert(Item::None), name);
        }
        None => set(theme, name),
    }
    Ok(file.to_string())
}

/// Puts a profile on top of those it inherits from.
fn profile(choice: ProfileChoice, file: &Table) -> Result<Table, String> {
    const INHERITS: &str = "inherits";
    let profiles = file
        .get("appearance")
        .and_then(|appearance| appearance.get("profiles"));
    let mut merged = match choice {
        ProfileChoice::Named(name) => Table::from_iter([(INHERITS.into(), Value::String(name))]),
        ProfileChoice::Inline(table) => table,
    };
    let mut names = Vec::new();
    while let Some(parent) = merged.remove(INHERITS) {
        let Value::String(name) = parent else {
            return Err(format!("{FILE}: a profile inherits another one by name"));
        };
        if names.contains(&name) {
            return Err(format!("{FILE}: the profile \"{name}\" inherits itself"));
        }
        let found = profiles.and_then(|profiles| profiles.get(&name)?.as_table());
        match found {
            Some(table) => fill(&mut merged, table),
            None if name == DEFAULT_PROFILE => {}
            None => return Err(format!("{FILE}: there is no profile \"{name}\"")),
        }
        names.push(name);
    }
    Ok(merged)
}

/// Adds what `table` leaves out, also in the tables inside.
fn fill(table: &mut Table, from: &Table) {
    for (key, value) in from {
        match (table.get_mut(key), value) {
            (Some(Value::Table(table)), Value::Table(from)) => fill(table, from),
            (Some(_), _) => {}
            (None, value) => {
                table.insert(key.clone(), value.clone());
            }
        }
    }
}

fn looks(table: AppearanceTable, file: &Table, dir: &Path) -> Result<Looks, String> {
    let base = profile(ProfileChoice::Named(table.profile), file)?;
    let mut rules = Vec::new();
    for rule in table.rules {
        rules.push((rule.when, profile(rule.profile, file)?));
    }
    // Settings do not depend on each other, so parts that are valid alone are valid together.
    let mut themes = vec![table.theme.clone()];
    for part in rules.iter().map(|(_, profile)| profile).chain([&base]) {
        let part: Profile = part
            .clone()
            .try_into()
            .map_err(|error: toml::de::Error| format!("{FILE}: {}", error.message()))?;
        check_profile(&part)?;
        themes.extend(part.theme);
    }
    let mut colors = BTreeMap::new();
    for theme in themes {
        let names = match theme {
            ThemeChoice::Always(theme) => vec![theme],
            ThemeChoice::BySystem { dark, light } => vec![dark, light],
        };
        for name in names {
            if let btree_map::Entry::Vacant(entry) = colors.entry(name) {
                let loaded = theme::load(entry.key(), dir)?;
                entry.insert(loaded);
            }
        }
    }
    Ok(Looks {
        theme: table.theme,
        profile: base,
        rules,
        colors,
    })
}

fn check_profile(profile: &Profile) -> Result<(), String> {
    let Profile {
        font,
        text,
        cursor,
        window,
        background,
        pane,
        tab_bar,
        command_blocks,
        ..
    } = profile;
    check("font size", font.size, FONT_SIZES)?;
    check("line height", font.line_height, LINE_HEIGHTS)?;
    check("letter spacing", font.letter_spacing, LETTER_SPACINGS)?;
    check("font offset", font.offset, FONT_OFFSETS)?;
    check("font weight", font.weight, FONT_WEIGHTS)?;
    check("bold font weight", font.bold_weight, FONT_WEIGHTS)?;
    for tag in &font.features {
        if tag.len() != 4 || !tag.chars().all(|c| c.is_ascii_alphanumeric()) {
            return Err(format!(
                "{FILE}: a font feature is four letters or digits, not \"{tag}\""
            ));
        }
    }
    check("minimum contrast", text.minimum_contrast, CONTRASTS)?;
    check("opacity of dim text", text.dim_opacity, FRACTIONS)?;
    check("cursor thickness", cursor.thickness, CURSOR_THICKNESSES)?;
    check(
        "cursor blink interval",
        cursor.blink_interval,
        BLINK_INTERVALS,
    )?;
    for padding in window.padding {
        check("window padding", padding, PADDINGS)?;
    }
    for length in window.size {
        check("window size", length, WINDOW_SIZES)?;
    }
    for offset in window.position.into_iter().flatten() {
        check("window position", offset, WINDOW_POSITIONS)?;
    }
    check("window opacity", window.opacity, FRACTIONS)?;
    check("window border", window.border.width, DIVIDERS)?;
    check("gradient angle", background.gradient_angle, ANGLES)?;
    check(
        "opacity of the background image",
        background.opacity,
        FRACTIONS,
    )?;
    check("blur of the background image", background.blur, IMAGE_BLURS)?;
    check(
        "opacity of cell backgrounds",
        background.cell_opacity,
        FRACTIONS,
    )?;
    check("dimming of inactive panes", pane.inactive_dim, FRACTIONS)?;
    check(
        "saturation of inactive panes",
        pane.inactive_saturation,
        FRACTIONS,
    )?;
    check("pane divider", pane.divider, DIVIDERS)?;
    check("border of the focused pane", pane.focused_border, DIVIDERS)?;
    check("command separator", command_blocks.separator, DIVIDERS)?;
    for (place, template) in [("tab", &tab_bar.title), ("pane", &pane.title)] {
        fill_in(template, "", "", None, None)
            .map_err(|name| format!("{FILE}: {place} titles have no \"{{{name}}}\""))?;
    }
    Ok(())
}

fn resolve(text: &str, dir: &Path) -> Result<Config, String> {
    let file: ConfigFile = parse(text, FILE)?;
    let looks = looks(file.appearance, &parse(text, FILE)?, dir)?;
    let (dark, light) = looks.outside();
    let terminal = terminal(file.terminal)?;
    hosts::check(&file.hosts)?;
    check_snippets(&file.snippets)?;
    check_acp_agents(&file.acp_agents)?;
    if !APPROVAL_TIMEOUTS.contains(&file.mcp.approval_timeout_seconds) {
        let (start, end) = APPROVAL_TIMEOUTS.into_inner();
        return Err(format!(
            "{FILE}: the approval timeout must be from {start} to {end} seconds"
        ));
    }
    for (name, value, range) in [
        ("keep_days", file.recording.keep_days, RECORDING_DAYS),
        (
            "max_megabytes",
            file.recording.max_megabytes,
            RECORDING_MEGABYTES,
        ),
    ] {
        if !range.contains(&value) {
            let (start, end) = range.into_inner();
            return Err(format!(
                "{FILE}: {name} of recordings must be from {start} to {end}"
            ));
        }
    }
    if !PARALLEL_TRANSFERS.contains(&file.files.parallel_transfers) {
        let (start, end) = PARALLEL_TRANSFERS.into_inner();
        return Err(format!(
            "{FILE}: parallel_transfers must be from {start} to {end}"
        ));
    }
    check(
        "size of the quick terminal",
        file.quick_terminal.size,
        QUICK_TERMINAL_SIZES,
    )?;
    let mut keybindings = parse::<ConfigFile>(DEFAULT_KEYMAP, "the default keymap")?.keybindings;
    keybindings.extend(file.keybindings);
    Ok(Config {
        dark,
        light,
        looks,
        terminal,
        notifications: file.notifications,
        mcp: file.mcp,
        quick_terminal: file.quick_terminal,
        update: file.update,
        teleport: file.teleport,
        recording: file.recording,
        mux: file.mux,
        files: file.files,
        hosts: file.hosts,
        snippets: file.snippets,
        acp_agents: file.acp_agents,
        copy_on_ctrl_c: file.keys.copy_on_ctrl_c == CopyOnCtrlC::WhenSelected,
        confirm_paste: file.keys.confirm_paste,
        suggest_on_hash: file.keys.suggest_on_hash,
        keybindings,
    })
}

fn check(name: &str, value: f32, range: RangeInclusive<f32>) -> Result<(), String> {
    if range.contains(&value) {
        return Ok(());
    }
    let (start, end) = range.into_inner();
    Err(format!("{FILE}: the {name} must be from {start} to {end}"))
}

fn terminal(table: TerminalTable) -> Result<Terminal, String> {
    let TerminalTable {
        shell,
        scrollback,
        shell_integration,
        encoding,
    } = table;
    let found = Encoding::for_label(encoding.as_bytes());
    // Others would change what escape sequences are made of.
    let Some(found) = found.filter(|found| found.is_ascii_compatible()) else {
        return Err(format!(
            "{FILE}: \"{encoding}\" is not an encoding for terminals"
        ));
    };
    if scrollback > MAX_SCROLLBACK {
        return Err(format!(
            "{FILE}: the scrollback can be at most {MAX_SCROLLBACK} lines"
        ));
    }
    let shell = (shell != AUTO_SHELL).then_some(shell);
    // Checked here, because without a shell to run no window could open.
    if let Some(shell) = &shell
        && !is_program(Path::new(shell))
    {
        return Err(format!(
            "{FILE}: the shell must be \"{AUTO_SHELL}\" or the full path of a program, not \"{shell}\""
        ));
    }
    Ok(Terminal {
        shell,
        scrollback,
        shell_integration,
        encoding: found.name().into(),
    })
}

fn is_program(path: &Path) -> bool {
    let Ok(file) = path.metadata() else {
        return false;
    };
    #[cfg(unix)]
    let runs = std::os::unix::fs::PermissionsExt::mode(&file.permissions()) & 0o111 != 0;
    #[cfg(not(unix))]
    let runs = true;
    path.is_absolute() && file.is_file() && runs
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
    fn the_chosen_profile_applies() {
        let text = r##"
            [appearance]
            theme = "null-light"
            profile = "big"
            [appearance.profiles.default]
            font = { size = 10 }
            [appearance.profiles.big]
            cursor = { shape = "bar", inactive_shape = "underline", thickness = 3, blink = true, blink_interval = 600, smooth = true }
            window = { padding = [0, 4.5], opacity = 0.9, blur = true, size = [800, 600], position = [10, 20], border = { width = 2, color = "#0a0b0c" }, titlebar = "integrated", padding_color = "#0b0c0d" }
            pane = { inactive_dim = 0.25, inactive_saturation = 0.5, divider = 3, divider_color = "#010203", focused_border = 2, focused_border_color = "#040506", title = "in {process}" }
            tab_bar = { color = "#070809", title = "{process}: {title}" }
            text = { minimum_contrast = 4.5, bold = "both", dim_opacity = 0.4 }
            background = { gradient_color = "#101112", gradient_angle = 45, image = "~/p.png", opacity = 0.5, fit = "tile", blur = 3, cell_opacity = 0.7 }
            command_blocks = { separator = 1.5, separator_color = "#0a0b0c", failed_color = "#0d0e0f", marker = "dot" }
            [appearance.profiles.big.font]
            family = "Mono"
            bold_family = "Mono B"
            italic_family = "Mono I"
            bold_italic_family = "Mono BI"
            weight = 300
            bold_weight = 600
            size = 20.5
            line_height = 1.5
            letter_spacing = 0.5
            offset = -1
            fallback = ["Hangul"]
            ligatures = true
            features = ["zero", "ss01"]
        "##;
        let config = load_files("profile", &[(FILE, text)]).unwrap();
        assert_eq!(config.dark, config.light);
        assert_eq!(
            config.dark.font,
            Font {
                family: "Mono".into(),
                bold_family: Some("Mono B".into()),
                italic_family: Some("Mono I".into()),
                bold_italic_family: Some("Mono BI".into()),
                weight: 300.,
                bold_weight: 600.,
                size: 20.5,
                line_height: 1.5,
                letter_spacing: 0.5,
                offset: -1.,
                fallback: vec!["Hangul".into()],
                ligatures: true,
                features: vec!["zero".into(), "ss01".into()],
            }
        );
        assert_eq!(
            config.dark.cursor,
            Cursor {
                shape: CursorShape::Bar,
                inactive_shape: CursorShape::Underline,
                thickness: 3.,
                blink: true,
                blink_interval: 600.,
                smooth: true,
            }
        );
        assert_eq!(
            config.dark.window,
            Window {
                padding: [0., 4.5],
                opacity: 0.9,
                blur: true,
                size: [800., 600.],
                position: Some([10., 20.]),
                border: WindowBorder {
                    width: 2.,
                    color: Some(0x0a0b0c),
                },
                titlebar: Titlebar::Integrated,
                padding_color: Some(0x0b0c0d),
            }
        );
        assert_eq!(config.dark.pane.inactive_dim, 0.25);
        assert_eq!(config.dark.pane.inactive_saturation, 0.5);
        assert_eq!(config.dark.pane.divider_color, Some(0x010203));
        assert_eq!(config.dark.pane.focused_border, 2.);
        assert_eq!(config.dark.pane.focused_border_color, Some(0x040506));
        assert_eq!(config.dark.pane.title("", "vim", None, None), "in vim");
        assert_eq!(config.dark.pane.divider, 3.);
        assert_eq!(
            config.dark.background,
            Background {
                gradient_color: Some(0x101112),
                gradient_angle: 45.,
                image: Some(env::home_dir().unwrap().join("p.png")),
                opacity: 0.5,
                fit: Fit::Tile,
                blur: 3.,
                cell_opacity: 0.7,
            }
        );
        assert_eq!(
            config.dark.command_blocks,
            CommandBlocks {
                separator: 1.5,
                separator_color: Some(0x0a0b0c),
                failed_color: Some(0x0d0e0f),
                marker: Marker::Dot,
            }
        );
        assert_eq!(config.dark.tab_bar.color, Some(TabColor::Fixed(0x070809)));
        // What a program puts in its title is not a template.
        let title = config.dark.tab_bar.title("{process} }{", "vim", None, None);
        assert_eq!(title, "vim: {process} }{");
        let tab_bar = TabBar {
            title: "{host}: {title}".into(),
            ..TabBar::default()
        };
        assert_eq!(tab_bar.title("top", "ssh", None, Some("web")), "web: top");
        assert_eq!(tab_bar.title("top", "zsh", None, None), ": top");
        let tab_bar = TabBar {
            title: "{cwd_short} {cwd}".into(),
            ..TabBar::default()
        };
        let home = env::home_dir().unwrap();
        let inside = Path::new("~").join("a").join("b");
        for (cwd, expected) in [
            (home.join("a").join("b"), format!("b {}", inside.display())),
            (home, "~ ~".into()),
            ("/".into(), "/ /".into()),
        ] {
            assert_eq!(tab_bar.title("", "", Some(&cwd), None), expected);
        }
        assert_eq!(
            config.dark.text,
            Text {
                minimum_contrast: 4.5,
                bold: Bold::Both,
                dim_opacity: 0.4,
            }
        );
    }

    #[test]
    fn profiles_inherit_what_they_leave_out() {
        let text = r#"
            [appearance]
            profile = "child"
            [appearance.profiles.default]
            font = { family = "Mono", size = 20 }
            pane = { inactive_dim = 0.5 }
            [appearance.profiles.parent]
            inherits = "default"
            theme = "null-light"
            font = { size = 10, fallback = ["Hangul"] }
            [appearance.profiles.child]
            inherits = "parent"
            font = { fallback = [] }
            cursor = { shape = "bar" }
        "#;
        let config = load_files("profiles", &[(FILE, text)]).unwrap();
        let defaults = Config::default();
        assert_eq!(config.dark.colors, defaults.light.colors);
        assert_eq!(config.dark, config.light);
        let font = Font {
            family: "Mono".into(),
            size: 10.,
            ..Font::default()
        };
        assert_eq!(config.dark.font, font);
        assert_eq!(config.dark.cursor.shape, CursorShape::Bar);
        assert_eq!(config.dark.pane.inactive_dim, 0.5);

        // The default profile is there to inherit even if nothing sets it up.
        let text = "appearance = { profile = \"a\", profiles.a.inherits = \"default\" }";
        let config = load_files("profiles", &[(FILE, text)]);
        assert_eq!(config, Ok(defaults));
    }

    #[test]
    fn rules_change_the_profile_where_they_match() {
        let text = r#"
            [appearance.profiles.default]
            font = { family = "Mono", size = 20 }
            [appearance.profiles.quiet]
            theme = "null-light"
            font = { size = 10 }
            [[appearance.rules]]
            when = { focused = false }
            profile = "quiet"
            [[appearance.rules]]
            when = { os_appearance = "light" }
            profile = { font = { size = 30 }, pane = { inactive_dim = 0.5 } }
            [[appearance.rules]]
            when = { os_appearance = "dark", focused = true }
            profile = { cursor = { shape = "bar" } }
            [[appearance.rules]]
            when = { process = "vim", focused = true }
            profile = { font = { size = 40 } }
        "#;
        let config = load_files("rules", &[(FILE, text)]).unwrap();
        let running = |process, dark, focused| {
            config.looks.appearance(&Conditions {
                dark,
                focused,
                process,
                cwd: None,
                host: None,
                host_tags: &[],
            })
        };
        let look = |dark, focused| running("sh", dark, focused);
        let defaults = Config::default();
        assert_eq!(*config.dark, look(true, None));
        assert_eq!(config.dark.font.size, 20.);
        assert_eq!(config.light.font.size, 30.);

        let front = look(true, Some(true));
        assert_eq!(front.cursor.shape, CursorShape::Bar);
        assert_eq!(front.font, config.dark.font);
        assert_eq!(front.colors, defaults.dark.colors);

        let back = look(true, Some(false));
        assert_eq!((back.font.family.as_str(), back.font.size), ("Mono", 10.));
        assert_eq!(back.colors, defaults.light.colors);
        assert_eq!(back.cursor.shape, CursorShape::Block);

        // The later rule wins where both set something.
        let back = look(false, Some(false));
        assert_eq!((back.font.size, back.pane.inactive_dim), (30., 0.5));

        assert_eq!(running("vim", true, Some(true)).font.size, 40.);
        assert_eq!(running("vim", true, Some(false)).font.size, 10.);
    }

    #[test]
    fn workspace_rules_match_in_and_below_the_directory() {
        let text = r#"
            [[appearance.rules]]
            when = { workspace = "~/work/null-*" }
            profile = { font = { size = 30 } }
        "#;
        let config = load_files("workspace", &[(FILE, text)]).unwrap();
        let matches = |cwd: Option<&Path>| {
            let look = config.looks.appearance(&Conditions {
                dark: true,
                focused: Some(true),
                process: "",
                cwd,
                host: None,
                host_tags: &[],
            });
            look.font.size == 30.
        };
        let work = env::home_dir().unwrap().join("work");
        for (cwd, expected) in [
            (work.join("null-term"), true),
            (work.join("null-term").join("src"), true),
            (work.clone(), false),
            (work.join("other"), false),
            (work.join("other").join("null-term"), false),
        ] {
            assert_eq!(matches(Some(&cwd)), expected, "{}", cwd.display());
        }
        assert!(!matches(None));

        for (pattern, problem) in [
            ("work/*", "is not a full path"),
            ("~/work/[", "is not a valid pattern"),
        ] {
            let error = Directories::try_from(pattern.to_owned()).unwrap_err();
            assert!(error.contains(problem), "{error}");
        }
    }

    #[test]
    fn host_rules_match_the_name_or_a_tag() {
        let text = r#"
            [[hosts]]
            name = "web"
            tags = ["prod"]
            [[appearance.rules]]
            when = { host_tag = "prod" }
            profile = { font = { size = 30 } }
            [[appearance.rules]]
            when = { host = "db" }
            profile = { font = { size = 40 } }
        "#;
        let config = load_files("host-rules", &[(FILE, text)]).unwrap();
        let size = |host, host_tags: &[String]| {
            let conditions = Conditions {
                dark: true,
                focused: Some(true),
                process: "",
                cwd: None,
                host,
                host_tags,
            };
            config.looks.appearance(&conditions).font.size
        };
        let default = Config::default().dark.font.size;
        assert_eq!(size(Some("web"), &config.hosts[0].tags), 30.);
        assert_eq!(size(Some("db"), &[]), 40.);
        assert_eq!(size(Some("other"), &["test".into()]), default);
        assert_eq!(size(None, &[]), default);

        let twice = "hosts = [{ name = 'web' }, { name = 'web' }]";
        let error = load_files("host-twice", &[(FILE, twice)]).unwrap_err();
        assert!(error.contains("two hosts"), "{error}");
    }

    #[test]
    fn automatic_tab_colors_depend_on_the_directory() {
        let text = "appearance.profiles.default.tab_bar.color = \"auto\"";
        let config = load_files("tab-color", &[(FILE, text)]).unwrap();
        let color = config.dark.tab_bar.color.unwrap();
        let colors = &config.dark.colors;
        let of = |cwd: &str| color.resolve(Some(Path::new(cwd)), colors).unwrap();
        assert_eq!(color.resolve(None, colors), None);
        assert_eq!(of("/work/0"), of("/work/0"));
        let picked: Vec<_> = (0..50).map(|n| of(&format!("/work/{n}"))).collect();
        assert!(
            picked
                .iter()
                .all(|color| colors.palette[1..7].contains(color))
        );
        assert!(picked.iter().any(|color| *color != picked[0]));
        assert_eq!(
            TabColor::Fixed(0x010203).resolve(None, colors),
            Some(0x010203)
        );
    }

    #[test]
    fn only_panes_without_the_focus_lose_their_color() {
        let text = r##"
            [appearance.profiles.default]
            pane = { inactive_saturation = 0 }
            window = { padding_color = "#ff0000" }
        "##;
        let config = load_files("saturation", &[(FILE, text)]).unwrap();
        let look = |focused| {
            config.looks.appearance(&Conditions {
                dark: true,
                focused,
                process: "",
                cwd: None,
                host: None,
                host_tags: &[],
            })
        };
        for focused in [None, Some(true)] {
            let look = look(focused);
            assert_eq!(look.colors, Config::default().dark.colors);
            assert_eq!(look.window.padding_color, Some(0xff0000));
        }
        let back = look(Some(false));
        assert_eq!(back.window.padding_color, Some(0x4d4d4d));
        for color in back.colors.palette {
            let [_, r, g, b] = color.to_be_bytes();
            assert!(r == g && g == b, "{color:06x}");
        }
    }

    #[test]
    fn choosing_a_theme_keeps_the_rest_of_the_file() {
        for (dark, before, after) in [
            (
                true,
                "",
                "[appearance]\ntheme = { dark = \"new\", light = \"null-light\" }\n",
            ),
            (
                true,
                "# mine\n[appearance]\ntheme = \"old\" # why\nprofile = \"default\"\n",
                "# mine\n[appearance]\ntheme = \"new\" # why\nprofile = \"default\"\n",
            ),
            (
                false,
                "appearance.theme = { dark = \"a\", light = \"b\" } # both\n",
                "appearance.theme = { dark = \"a\", light = \"new\" } # both\n",
            ),
        ] {
            assert_eq!(with_theme(before, "new", dark).unwrap(), after);
        }
        // Wherever the table ends up, the file stays valid.
        let text = "terminal.scrollback = 5\n[appearance.profiles.default]\nfont.size = 20\n";
        let config = resolve(
            &with_theme(text, "null-light", true).unwrap(),
            Path::new(""),
        );
        let config = config.unwrap();
        assert_eq!(config.looks.theme(true), "null-light");
        assert_eq!(
            (config.terminal.scrollback, config.dark.font.size),
            (5, 20.)
        );
        assert!(with_theme("appearance = 3", "new", true).is_err());
    }

    #[test]
    fn saved_hosts_leave_the_rest_of_the_file() {
        let mut host = Host::named("web".into());
        host.target = Some("me@10.0.0.1".into());
        host.port = std::num::NonZeroU16::new(2222);
        host.tags = vec!["prod".into()];
        let added = "[[hosts]]\nname = \"web\"\ntarget = \"me@10.0.0.1\"\nport = 2222\n\
                     tags = [\"prod\"]\n";
        assert_eq!(with_host("", &host, None).unwrap(), added);
        for before in [
            "# mine\nterminal.scrollback = 5 # few\n",
            "[terminal]\nscrollback = 5\n",
            "[[hosts]]\nname = \"db\" # old\n\n[terminal]\nscrollback = 5\n",
            "hosts = [{ name = \"db\" }] # all\nterminal.scrollback = 5\n",
        ] {
            let after = with_host(before, &host, None).unwrap();
            let config = resolve(&after, Path::new("")).unwrap();
            assert_eq!(config.hosts.last(), Some(&host), "{after}");
            assert_eq!(config.terminal.scrollback, 5, "{after}");
            for comment in before.lines().filter_map(|line| line.split_once('#')) {
                assert!(after.contains(comment.1), "{after}");
            }
        }
        assert!(with_host("hosts = 3", &host, None).is_err());

        let dir = env::temp_dir().join(format!("nt-config-host-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let saved = save_host(&dir, &host, None).unwrap();
        assert_eq!(load(&dir), Ok(saved));
        let error = save_host(&dir, &host, None).unwrap_err();
        assert!(error.contains("two hosts"), "{error}");
        assert_eq!(fs::read_to_string(dir.join(FILE)).unwrap(), added);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn dangerous_hosts_use_no_saved_password() {
        let mut host = Host::named("web".into());
        host.port = std::num::NonZeroU16::new(2222);
        host.save_password = true;
        let text = with_host("", &host, None).unwrap();
        assert_eq!(resolve(&text, Path::new("")).unwrap().hosts, [host.clone()]);
        assert!(host.uses_saved_password());
        assert_eq!(host.address(), "ssh://web:2222");
        assert_eq!(host.query_argv(), ["ssh", "-p", "2222", "-G", "web"]);
        host.danger = true;
        assert!(!host.uses_saved_password());
        host.identity_file = Some("~/.ssh/web".into());
        assert_eq!(host.address(), "key:~/.ssh/web");
    }

    #[test]
    fn acp_agents_have_a_name_and_a_program() {
        let text = "[[acp_agents]]\nname = 'Gemini'\ncommand = ['gemini', '--acp']";
        let agents = resolve(text, Path::new("")).unwrap().acp_agents;
        assert_eq!(agents[0].command, ["gemini", "--acp"]);
        for wrong in [
            format!("{text}\n{text}"),
            "[[acp_agents]]\nname = ''\ncommand = ['a']".into(),
            "[[acp_agents]]\nname = 'a'\ncommand = []".into(),
            "[[acp_agents]]\nname = 'a'\ncommand = ['']".into(),
            format!("{text}\nresume = 'gemini --resume'"),
        ] {
            assert!(resolve(&wrong, Path::new("")).is_err(), "{wrong}");
        }
    }

    #[test]
    fn snippets_are_one_line_with_a_name() {
        let text = "[[snippets]]\nname = 'ping'\ncommand = 'ping {{host}}'";
        let snippets = resolve(text, Path::new("")).unwrap().snippets;
        assert_eq!(snippets[0].command, "ping {{host}}");
        for wrong in [
            format!("{text}\n{text}"),
            "[[snippets]]\nname = ''\ncommand = 'ls'".into(),
            "[[snippets]]\nname = 'a'\ncommand = ' '".into(),
            "[[snippets]]\nname = 'a'\ncommand = \"ls\\n\"".into(),
        ] {
            assert!(resolve(&wrong, Path::new("")).is_err(), "{wrong}");
        }
    }

    #[test]
    fn hosts_forward_ports() {
        let mut host = Host::named("web".into());
        host.port = std::num::NonZeroU16::new(2222);
        host.forwards = [
            "L 8080:localhost:80",
            "L [::1]:8081:[fe80::1]:80",
            "R 9000:localhost:3000",
            "D 1080",
        ]
        .map(String::from)
        .into();
        let text = with_host("", &host, None).unwrap();
        assert_eq!(resolve(&text, Path::new("")).unwrap().hosts, [host.clone()]);
        let argv = host.forward_argv(&host.forwards[0]).unwrap();
        assert_eq!(argv[..3], ["ssh", "-p", "2222"]);
        assert_eq!(
            argv[argv.len() - 4..],
            ["-N", "-L", "8080:localhost:80", "web"]
        );
        // A session on the host does not take the ports.
        assert_eq!(host.argv(), ["ssh", "-p", "2222", "web"]);
        for wrong in [
            "forwards = ['8080:localhost:80']",
            "forwards = ['X 8080:localhost:80']",
            "forwards = ['L 8080']",
            "forwards = ['L 0:localhost:80']",
            "forwards = ['L 8080::80']",
            "forwards = ['D 1080 -v']",
            "forwards = ['D 70000']",
            "forwards = ['D 1080', 'D 1080']",
            "kind = 'ftp'\nforwards = ['D 1080']",
        ] {
            let text = format!("[[hosts]]\nname = 'a'\n{wrong}");
            assert!(resolve(&text, Path::new("")).is_err(), "{wrong}");
        }
    }

    #[test]
    fn ftp_is_encrypted_unless_the_host_says_otherwise() {
        let mut host = Host::named("files".into());
        host.kind = HostKind::Ftp;
        host.target = Some("me@ftp.example.com".into());
        assert_eq!(host.address(), "ftps://me@ftp.example.com");
        assert_eq!(host.ftp_login(), ("me", "ftp.example.com"));
        host.allow_plain_ftp = true;
        assert_eq!(host.address(), "ftp://me@ftp.example.com");
        let text = with_host("", &host, None).unwrap();
        assert_eq!(resolve(&text, Path::new("")).unwrap().hosts, [host.clone()]);
        host.target = None;
        assert_eq!(host.ftp_login(), ("anonymous", "files"));
        for wrong in [
            "name = 'a'\nallow_plain_ftp = true",
            "name = 'a'\nkind = 'ftp'\ncommand = 'ls'",
            "name = 'a'\nkind = 'ftp'\nidentity_file = 'key'",
            "name = 'a'\nkind = 'ftp'\ntarget = 'me@'",
        ] {
            let text = format!("[[hosts]]\n{wrong}");
            assert!(resolve(&text, Path::new("")).is_err(), "{wrong}");
        }
    }

    #[test]
    fn hosts_are_changed_and_removed_in_place() {
        let mut host = Host::named("web".into());
        host.target = Some("me@new".into());
        for (before, changed, removed) in [
            (
                "[[hosts]]\nname = \"old\" # mine\nport = 22\n\n[[hosts]]\nname = \"db\" # keep\n",
                "[[hosts]]\nname = \"web\" # mine\ntarget = \"me@new\"\n\n[[hosts]]\nname = \"db\" # keep\n",
                "\n[[hosts]]\nname = \"db\" # keep\n",
            ),
            (
                "hosts = [{ name = \"old\", port = 22 }, { name = \"db\" }] # all\n",
                "hosts = [{ name = \"web\", target = \"me@new\" }, { name = \"db\" }] # all\n",
                "hosts = [ { name = \"db\" }] # all\n",
            ),
        ] {
            assert_eq!(with_host(before, &host, Some("old")).unwrap(), changed);
            assert_eq!(without_host(before, "old").unwrap(), removed);
            assert_eq!(without_host(before, "none").unwrap(), before);
            // One that only `~/.ssh/config` has is added.
            let added = with_host(before, &host, Some("none")).unwrap();
            assert_eq!(resolve(&added, Path::new("")).unwrap().hosts.len(), 3);
            // The name of another host is refused.
            let taken = with_host(before, &Host::named("db".into()), Some("old")).unwrap();
            assert!(resolve(&taken, Path::new("")).is_err());
        }
        assert_eq!(without_host("# mine\n", "old").unwrap(), "# mine\n");
    }

    #[test]
    fn saved_values_leave_the_rest_of_the_file() {
        let dir = env::temp_dir().join(format!("nt-config-value-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        for before in [
            "",
            "# mine\nterminal.scrollback = 5 # few\nappearance.profiles.default.font.size = 9 # old\n",
            "[terminal]\nencoding = \"UTF-8\" # old\n[appearance]\nprofile = \"big\" # mine\n\
             [appearance.profiles.big]\ncursor.blink = false\n",
            "terminal = { scrollback = 5 } # few\nappearance = { profile = \"default\" } # mine\n",
        ] {
            fs::write(dir.join(FILE), before).unwrap();
            save_encoding(&dir, "EUC-KR").unwrap();
            let saved = save_font_size(&dir, 18.).unwrap();
            let after = fs::read_to_string(dir.join(FILE)).unwrap();
            assert_eq!(load(&dir).as_ref(), Ok(&saved), "{after}");
            assert_eq!(saved.terminal.encoding, "EUC-KR", "{after}");
            assert_eq!(saved.dark.font.size, 18., "{after}");
            for comment in before.lines().filter_map(|line| line.split_once('#')) {
                assert!(after.contains(comment.1), "{after}");
            }
        }
        let before = fs::read_to_string(dir.join(FILE)).unwrap();
        assert!(save_font_size(&dir, 1000.).is_err());
        assert_eq!(fs::read_to_string(dir.join(FILE)).unwrap(), before);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn only_themes_that_work_are_saved() {
        let dir = env::temp_dir().join(format!("nt-config-save-{}", std::process::id()));
        fs::create_dir_all(dir.join("themes")).unwrap();
        fs::write(dir.join("themes/mine.toml"), "").unwrap();
        fs::write(dir.join("themes/broken.toml"), "kind = 3").unwrap();
        fs::write(dir.join("themes/notes.txt"), "").unwrap();
        let names = themes(&dir);
        assert_eq!(names[0], "null-dark");
        assert_eq!(names[5..], ["broken", "mine"]);

        assert!(save_theme(&dir, "broken", true).is_err());
        assert!(!dir.join(FILE).exists());
        let saved = save_theme(&dir, "mine", true).unwrap();
        assert_eq!(saved.looks.theme(true), "mine");
        assert_eq!(load(&dir), Ok(saved));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn built_in_themes_are_readable() {
        // The least contrast of text, and of the colors other than black.
        for (name, text, color) in [
            ("null-dark", 7., 1.),
            ("null-light", 7., 1.),
            ("null-high-contrast-dark", 15., 7.),
            ("null-high-contrast-light", 15., 7.),
            ("null-color-blind", 7., 4.5),
        ] {
            let config = format!("appearance.theme = \"{name}\"");
            let config = load_files(name, &[(FILE, &config)]).unwrap();
            let colors = &config.dark.colors;
            let reached = contrast(colors.foreground, colors.background);
            assert!(reached >= text, "{name}: {reached}");
            for (index, each) in colors.palette.iter().enumerate().skip(1) {
                let reached = contrast(*each, colors.background);
                assert!(reached >= color, "{name}, color {index}: {reached}");
            }
        }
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
            link = "#444444"
            indexed = { 16 = "#555555" }
            [ui]
            tab.active.background = "#1a1d26"
            status_bar.background = "#0b0d12"
            agent.waiting = "#ebcb8b"
        "##;
        let parent = r##"
            kind = "light"
            [terminal]
            cursor = "#ffffff"
            cursor_text = "#333333"
            search_match = "#666666"
            current_match = "#777777"
            indexed = { 16 = "#888888", 255 = "#999999" }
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
        assert_eq!(colors.cursor_text, 0x333333);
        assert_eq!(colors.link, 0x444444);
        assert_eq!(light.link, light.accent);
        assert_eq!(colors.search_match, 0x666666);
        assert_eq!(colors.current_match, 0x777777);
        assert_eq!(colors.indexed, [(16, 0x555555), (255, 0x999999)].into());
        assert_eq!(light.cursor_text, light.background);
        assert_eq!(colors.foreground, 0x111111);
        assert_eq!(colors.background, light.background);
        assert_eq!(colors.palette, light.palette);
        assert_eq!(colors.active_tab, 0x1a1d26);
        assert_eq!(colors.border, 0x222222);
        // Nothing sets the accent, so it comes from the palette.
        assert_eq!(colors.accent, light.palette[4]);
    }

    #[test]
    fn the_terminal_can_be_set_up() {
        let auto = Config::default().terminal;
        assert_eq!((auto.shell, auto.scrollback), (None, 10_000));
        assert!(auto.shell_integration);
        // Any program will do, and this one exists on every system.
        let shell = env::current_exe().unwrap().to_str().unwrap().to_owned();
        let text = format!(
            "[terminal]\nshell = '{shell}'\nscrollback = 1000000\nshell_integration = false\nencoding = 'euc-kr'"
        );
        let set = load_files("terminal", &[(FILE, &text)]).unwrap().terminal;
        assert_eq!((set.shell, set.scrollback), (Some(shell), 1_000_000));
        assert!(!set.shell_integration);
        assert_eq!(
            (auto.encoding, set.encoding),
            ("UTF-8".into(), "EUC-KR".into())
        );
        assert!(load_files("encoding", &[(FILE, "terminal.encoding = 'utf-16'")]).is_err());
    }

    #[test]
    fn the_quick_terminal_can_be_changed() {
        let load = |text: &str| {
            let text = format!("[quick_terminal]\n{text}");
            load_files("quick", &[(FILE, &text)]).map(|config| config.quick_terminal)
        };
        let set = "hotkey = \"none\"\nposition = \"left\"\nsize = 0.5\nmonitor = \"primary\"\nauto_hide = false";
        let expected = QuickTerminal {
            hotkey: "none".into(),
            position: QuickTerminalPosition::Left,
            size: 0.5,
            monitor: QuickTerminalMonitor::Primary,
            auto_hide: false,
        };
        assert_eq!(load(set), Ok(expected));
        assert_eq!(load(""), Ok(QuickTerminal::default()));
        assert!(load("size = 0.05").unwrap_err().contains("quick terminal"));
        assert!(load("position = \"middle\"").is_err());
    }

    #[test]
    fn updates_can_be_chosen() {
        let load = |text: &str| {
            let text = format!("[update]\n{text}");
            load_files("update", &[(FILE, &text)]).map(|config| config.update)
        };
        let expected = Update {
            check: false,
            channel: UpdateChannel::Nightly,
        };
        assert_eq!(load("check = false\nchannel = \"nightly\""), Ok(expected));
        assert_eq!(load(""), Ok(Update::default()));
        assert!(load("channel = \"beta\"").is_err());
    }

    #[test]
    fn tsh_can_be_elsewhere() {
        let load = |text: &str| {
            let text = format!("[teleport]\n{text}");
            load_files("teleport", &[(FILE, &text)]).map(|config| config.teleport.tsh_path)
        };
        assert_eq!(load(""), Ok(None));
        assert_eq!(load("tsh_path = \"/opt/tsh\""), Ok(Some("/opt/tsh".into())));
        assert!(load("tsh = \"/opt/tsh\"").is_err());
    }

    #[test]
    fn panes_can_be_recorded_unasked() {
        let load = |text: &str| load_files("recording", &[(FILE, text)]);
        assert_eq!(load("").unwrap().recording, Recording::default());
        let set = "[recording]\nagents = true\nkeep_days = 1\nmax_megabytes = 5\n\
                   [[hosts]]\nname = 'web'\nrecord = true";
        let set = load(set).unwrap();
        let expected = Recording {
            agents: true,
            workspaces: Vec::new(),
            keep_days: 1,
            max_megabytes: 5,
        };
        assert_eq!(set.recording, expected);
        assert!(set.hosts[0].record);
        let text = with_host("", &set.hosts[0], None).unwrap();
        assert_eq!(resolve(&text, Path::new("")).unwrap().hosts, set.hosts);
        let work = load("[recording]\nworkspaces = [\"~/work/*\"]").unwrap();
        let home = glob::Pattern::escape(env::home_dir().unwrap().to_str().unwrap());
        let folders: Vec<_> = work.recording.workspaces().collect();
        assert_eq!(folders, [format!("{home}/work/*")]);
        for wrong in [
            "keep_days = 0",
            "max_megabytes = 0",
            "agent = true",
            "workspaces = [\"work\"]",
        ] {
            assert!(load(&format!("[recording]\n{wrong}")).is_err(), "{wrong}");
        }
    }

    #[test]
    fn sessions_can_outlive_the_windows() {
        let load =
            |text: &str| load_files("mux", &[(FILE, text)]).map(|config| config.mux.keep_alive);
        assert_eq!(load(""), Ok(false));
        assert_eq!(load("[mux]\nkeep_alive = true"), Ok(true));
        assert!(load("[mux]\nkeep = true").is_err());
        let config = load_files("mux", &[(FILE, "[mux]\nrestore_scrollback = false")]);
        assert!(!config.unwrap().mux.restore_scrollback);
    }

    #[test]
    fn transfers_at_the_same_time_can_be_limited() {
        let load = |text: &str| {
            let config = load_files("files", &[(FILE, text)]);
            config.map(|config| config.files.parallel_transfers)
        };
        assert_eq!(load(""), Ok(3));
        assert_eq!(load("[files]\nparallel_transfers = 1"), Ok(1));
        assert_eq!(load("[files]\nparallel_transfers = 10"), Ok(10));
        for wrong in [
            "parallel_transfers = 0",
            "parallel_transfers = 11",
            "parallel = 1",
        ] {
            assert!(load(&format!("[files]\n{wrong}")).is_err(), "{wrong}");
        }
    }

    #[test]
    fn mcp_can_be_limited() {
        let load = |text: &str| {
            let text = format!("[mcp]\n{text}");
            load_files("mcp", &[(FILE, &text)]).map(|config| config.mcp)
        };
        assert_eq!(load("").unwrap(), Mcp::default());
        let set = "enabled = false\ndefault_policy = \"deny\"\npolicy.read = \"allow\"\n\
                   approval_timeout_seconds = 30";
        let expected = Mcp {
            enabled: false,
            default_policy: McpPolicy::Deny,
            policy: McpRules {
                read: McpRule::Allow,
                ..McpRules::default()
            },
            approval_timeout_seconds: 30,
        };
        assert_eq!(load(set).unwrap(), expected);
        assert_eq!(expected.policy.read.or(McpPolicy::Deny), McpPolicy::Allow);
        assert_eq!(expected.policy.run.or(McpPolicy::Deny), McpPolicy::Deny);
        for wrong in [
            "approval_timeout_seconds = 29",
            "approval_timeout_seconds = 86401",
            "default_policy = \"maybe\"",
            "default_policy = \"default\"",
            "policy.read = \"maybe\"",
            "policy.erase = \"deny\"",
            "policy.harmful = \"allow\"",
        ] {
            assert!(load(wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn notifications_can_pause_for_a_part_of_the_day() {
        let load = |hours: &str| {
            let text = format!("[notifications]\nquiet_hours = \"{hours}\"");
            let config = load_files("quiet", &[(FILE, &text)]);
            config.map(|config| config.notifications.quiet_hours.unwrap())
        };
        let night = load("22:00-08:30").unwrap();
        for (hour, minute, expected) in [
            (21, 59, false),
            (22, 0, true),
            (0, 0, true),
            (8, 29, true),
            (8, 30, false),
        ] {
            assert_eq!(night.contains(hour, minute), expected, "{hour}:{minute}");
        }
        let noon = load("12:00-13:00").unwrap();
        assert!(noon.contains(12, 59));
        assert!(!noon.contains(13, 0) && !noon.contains(0, 0));
        for wrong in [
            "",
            "22:00",
            "22-08",
            "24:00-08:00",
            "22:60-08:00",
            "+1:00-08:00",
            "8:00-9:00",
            "08:00-08:00",
        ] {
            assert!(load(wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn notifications_can_differ_by_folder() {
        let text = r#"
            [notifications]
            bell = true
            [[notifications.workspaces]]
            path = "~/work/*"
            agents = false
            bell = false
            [[notifications.workspaces]]
            path = "~/work/loud"
            agents = true
        "#;
        let set = load_files("folders", &[(FILE, text)])
            .unwrap()
            .notifications;
        let home = env::home_dir().unwrap();
        let chosen = |folder: Option<&str>| {
            let folder = folder.map(|folder| home.join(folder));
            let chosen = set.clone().in_folder(folder.as_deref());
            (chosen.agents, chosen.bell, chosen.long_commands)
        };
        assert_eq!(chosen(None), (true, true, true));
        assert_eq!(chosen(Some("other")), (true, true, true));
        assert_eq!(chosen(Some("work/quiet/src")), (false, false, true));
        assert_eq!(chosen(Some("work/loud")), (true, false, true));
        for wrong in [
            "path = \"work\"",
            "bell = true",
            "path = \"~/a\"\ntransfers = true",
        ] {
            let text = format!("[[notifications.workspaces]]\n{wrong}");
            assert!(load_files("folders", &[(FILE, &text)]).is_err(), "{wrong}");
        }
    }

    #[test]
    fn notifications_can_be_chosen() {
        let text = "[notifications]\nlong_command_seconds = 60\nbell = true";
        let set = load_files("notifications", &[(FILE, text)]).unwrap();
        let expected = Notifications {
            long_command_seconds: 60,
            bell: true,
            ..Notifications::default()
        };
        assert_eq!(set.notifications, expected);
    }

    #[test]
    fn confirming_pastes_can_be_limited() {
        let confirm = |value: &str| {
            let text = format!("keys.confirm_paste = \"{value}\"");
            load_files("paste", &[(FILE, &text)]).map(|config| config.confirm_paste)
        };
        assert_eq!(Config::default().confirm_paste, ConfirmPaste::MultiLine);
        assert_eq!(confirm("when_unsafe"), Ok(ConfirmPaste::WhenUnsafe));
        assert_eq!(confirm("never"), Ok(ConfirmPaste::Never));
        assert!(confirm("no").unwrap_err().contains("line 1: "));
    }

    #[test]
    fn copying_with_ctrl_c_can_be_turned_off() {
        let copies = |value: &str| {
            let text = format!("keys.copy_on_ctrl_c = \"{value}\"");
            load_files("ctrl-c", &[(FILE, &text)]).map(|config| config.copy_on_ctrl_c)
        };
        assert!(Config::default().copy_on_ctrl_c);
        assert!(Config::default().suggest_on_hash);
        let off = load_files("hash", &[(FILE, "keys.suggest_on_hash = false")]);
        assert!(!off.unwrap().suggest_on_hash);
        assert_eq!(copies("when_selected"), Ok(true));
        assert_eq!(copies("never"), Ok(false));
        assert!(copies("always").unwrap_err().contains("line 1: "));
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
                config("appearance.profiles.default.inherits = \"none\""),
                "no profile \"none\"",
            ),
            (
                config("appearance.profiles.default.inherits = \"default\""),
                "profile \"default\" inherits itself",
            ),
            (
                config("\nappearance.profiles.unused.font.sise = 3"),
                "config.toml, line 2: ",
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
                config("appearance.profiles.default.font.line_height = 0.5"),
                "line height must be from 0.8 to 3",
            ),
            (
                config("appearance.profiles.default.font.letter_spacing = -6"),
                "letter spacing must be from -5 to 20",
            ),
            (
                config("appearance.profiles.default.font.offset = 21"),
                "font offset must be from -20 to 20",
            ),
            (
                config("appearance.profiles.default.font.weight = 0"),
                "the font weight must be from 100 to 900",
            ),
            (
                config("appearance.profiles.default.font.bold_weight = 1000"),
                "bold font weight must be from 100 to 900",
            ),
            (
                config("appearance.profiles.default.font.features = [\"zero=1\"]"),
                "four letters or digits, not \"zero=1\"",
            ),
            (
                config("appearance.profiles.default.cursor.thickness = 0"),
                "cursor thickness must be from 1 to 10",
            ),
            (
                config("appearance.profiles.default.cursor.blink_interval = 0"),
                "cursor blink interval must be from 100 to 5000",
            ),
            (
                config("appearance.profiles.default.cursor.shape = \"beam\""),
                "line 1: ",
            ),
            (
                config("appearance.profiles.default.window.padding = [0, -1]"),
                "window padding must be from 0 to 200",
            ),
            (
                config("appearance.profiles.default.window.opacity = 1.5"),
                "window opacity must be from 0 to 1",
            ),
            (
                config("appearance.profiles.default.window.border.width = 21"),
                "window border must be from 0 to 20",
            ),
            (
                config("appearance.profiles.default.text.minimum_contrast = 0"),
                "minimum contrast must be from 1 to 21",
            ),
            (
                config("appearance.profiles.default.text.dim_opacity = 2"),
                "opacity of dim text must be from 0 to 1",
            ),
            (
                config("appearance.profiles.default.pane.divider = 21"),
                "pane divider must be from 0 to 20",
            ),
            (
                config("appearance.profiles.default.tab_bar.title = \"{title} {branch}\""),
                "tab titles have no \"{branch}\"",
            ),
            (
                config("appearance.profiles.default.pane.title = \"{branch}\""),
                "pane titles have no \"{branch}\"",
            ),
            (
                config("appearance.profiles.default.pane.inactive_dim = -0.1"),
                "dimming of inactive panes must be from 0 to 1",
            ),
            (
                config("[[appearance.rules]]\nprofile = \"default\""),
                "missing field `when`",
            ),
            (
                config("[[appearance.rules]]\nwhen.moon = 1\nprofile = \"default\""),
                "line 2: ",
            ),
            (
                config("[[appearance.rules]]\nwhen = {}\nprofile = \"none\""),
                "no profile \"none\"",
            ),
            (
                config("[[appearance.rules]]\nwhen = {}\nprofile.font.sise = 3"),
                "unknown field `sise`",
            ),
            (
                config("[[appearance.rules]]\nwhen = {}\nprofile.font.size = 0"),
                "from 4 to 128",
            ),
            (
                config("[[appearance.rules]]\nwhen = {}\nprofile.theme = \"none\""),
                "themes/none.toml: ",
            ),
            (
                config("[[appearance.rules]]\nwhen = {}\nprofile.theme.dark = \"null-dark\""),
                "expected a theme name",
            ),
            (
                config("[[appearance.rules]]\nwhen = {}\nprofile.inherits = 3"),
                "inherits another one by name",
            ),
            (config("terminal.scrollback = 1000001"), "at most 1000000"),
            (
                config("appearance.profiles.default.pane.focused_border = 21"),
                "the border of the focused pane must be from 0 to 20",
            ),
            (
                config("appearance.profiles.default.pane.divider_color = \"red\""),
                "\"red\" is not a color",
            ),
            (
                config("appearance.profiles.default.command_blocks.separator = 21"),
                "command separator must be from 0 to 20",
            ),
            (
                config("appearance.profiles.default.background.gradient_angle = 361"),
                "gradient angle must be from 0 to 360",
            ),
            (
                config("appearance.profiles.default.background.image = \"p.png\""),
                "\"p.png\" is not a full path",
            ),
            (
                config("appearance.profiles.default.background.blur = 101"),
                "must be from 0 to 100",
            ),
            (
                config("appearance.profiles.default.window.size = [100, 600]"),
                "window size must be from 200 to 10000",
            ),
            (
                config("appearance.profiles.default.window.position = [0, -1]"),
                "window position must be from 0 to 10000",
            ),
            (config("terminal.scrollback = -1"), "line 1: "),
            (config("terminal.shell = \"zsh\""), "not \"zsh\""),
            (config("terminal.shell = \"/\""), "not \"/\""),
            (
                theme("[terminal]\ncursor = \"red\""),
                "themes/mine.toml, line 2: \"red\" is not a color",
            ),
            (theme("terminal.palette = [\"#000000\"]"), "line 1: "),
            (
                theme("terminal.indexed.15 = \"#000000\""),
                "\"15\" is not a color number from 16 to 255",
            ),
            (theme("inherits = \"mine\""), "inherits itself"),
        ] {
            assert!(error.contains(expected), "{error:?} lacks {expected:?}");
            assert!(!error.contains('\n'), "{error:?}");
        }
    }
}
