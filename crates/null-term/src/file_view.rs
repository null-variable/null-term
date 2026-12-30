//! A file in place of the terminals: text to edit, what changed in it, or a picture.

use crate::chrome::{Shades, button, main_button, text};
use gpui::{
    AnyElement, App, AppContext, ClickEvent, Context, Entity, EventEmitter, FocusHandle, Focusable,
    Global, Image, ImageFormat, InteractiveElement, IntoElement, KeyBinding, ObjectFit,
    ParentElement, Render, SharedString, StatefulInteractiveElement, Styled, StyledImage, Task,
    Window, actions, div, img, px, relative, rgb,
};
use gpui_component::{
    Theme, ThemeMode,
    diff::{Diff, DiffFile, DiffMode, DiffState},
    input::{self, Editor, EditorState, InputEvent},
};
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

actions!(file, [SaveFile]);

const CONTEXT: &str = "FileView";
/// The editor becomes slow with more.
const MAX_TEXT: u64 = 5 * 1024 * 1024;
const MAX_PICTURE: u64 = 64 * 1024 * 1024;
/// How often to look for changes, which agents make.
const CHECK_INTERVAL: Duration = Duration::from_secs(3);

/// The keys of the editor and the diff, which only work inside of them.
struct Keys(Vec<KeyBinding>);

impl Global for Keys {}

/// Call before the keymap is applied, which adds `keys`.
pub fn init(cx: &mut App) {
    gpui_component::init(cx);
    let save = match cfg!(target_os = "macos") {
        true => "cmd-s",
        false => "ctrl-s",
    };
    cx.bind_keys([KeyBinding::new(save, SaveFile, Some(CONTEXT))]);
    let keymap = cx.key_bindings();
    // Those without a context would also work in the terminals.
    let keymap = keymap.borrow();
    let keys = keymap.bindings().filter(|key| key.predicate().is_some());
    let keys = keys.cloned().collect();
    drop(keymap);
    cx.set_global(Keys(keys));
    apply_theme(cx);
}

pub fn keys(cx: &App) -> Vec<KeyBinding> {
    cx.try_global::<Keys>()
        .map_or_else(Vec::new, |keys| keys.0.clone())
}

/// Gives the editor and the diff the look of the terminals.
pub fn apply_theme(cx: &mut App) {
    if !cx.has_global::<Keys>() {
        return;
    }
    let look = terminal_view::appearance(cx);
    let shades = Shades::new(&look.colors);
    let mode = match shades.background.l < 0.5 {
        true => ThemeMode::Dark,
        false => ThemeMode::Light,
    };
    Theme::change(mode, None, cx);
    Theme::update(cx, |theme| {
        theme.mono_font_family = look.font.family.clone().into();
        theme.mono_font_size = px(look.font.size);
        theme.radius = px(crate::chrome::RADIUS);
        theme.background = shades.background;
        theme.foreground = shades.foreground;
        theme.border = shades.border;
        theme.muted = shades.raised;
        theme.muted_foreground = shades.muted;
        theme.popover = shades.panel;
        theme.popover_foreground = shades.foreground;
        theme.primary = shades.accent;
        theme.primary_foreground = shades.background;
        theme.caret = rgb(look.colors.cursor).into();
        theme.selection = gpui::Hsla::from(rgb(look.colors.selection)).opacity(0.6);
        theme.success = shades.green;
        theme.danger = shades.red;
    });
}

/// What to show.
#[derive(Clone, Debug, PartialEq)]
pub enum Source {
    File(PathBuf),
    /// What changed in a file since the last commit, or in that commit.
    Changes {
        root: PathBuf,
        commit: Option<String>,
        /// From the root of the repository.
        path: String,
    },
}

impl Source {
    pub fn name(&self) -> String {
        let path = match self {
            Self::File(path) => path.as_path(),
            Self::Changes { path, .. } => Path::new(path),
        };
        let name = path.file_name().unwrap_or(path.as_os_str());
        agent::visible(&name.to_string_lossy()).to_string()
    }

    /// The file as it is now, which may be gone.
    fn file(&self) -> PathBuf {
        match self {
            Self::File(path) => path.clone(),
            Self::Changes { root, path, .. } => {
                agent::worktree::root(root).unwrap_or(root).join(path)
            }
        }
    }

    /// Reads the disk and may run git.
    fn read(&self) -> Loaded {
        let loaded = match self {
            Self::File(path) => read_file(path),
            Self::Changes { root, commit, path } => {
                agent::diff::patch(root, commit.as_deref(), path).map(Loaded::Changes)
            }
        };
        loaded.unwrap_or_else(|error| Loaded::Other(error.to_string()))
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Loaded {
    Text(String),
    Changes(String),
    Picture(ImageFormat, Vec<u8>),
    /// Why it is not shown.
    Other(String),
}

fn picture_format(path: &Path) -> Option<ImageFormat> {
    let extension = path.extension()?.to_str()?.to_lowercase();
    Some(match extension.as_str() {
        "png" => ImageFormat::Png,
        "jpg" | "jpeg" => ImageFormat::Jpeg,
        "webp" => ImageFormat::Webp,
        "gif" => ImageFormat::Gif,
        "svg" => ImageFormat::Svg,
        "bmp" => ImageFormat::Bmp,
        "tif" | "tiff" => ImageFormat::Tiff,
        "ico" => ImageFormat::Ico,
        _ => return None,
    })
}

fn read_file(path: &Path) -> io::Result<Loaded> {
    let data = fs::metadata(path)?;
    // Reading a pipe may never end.
    if !data.is_file() {
        return Ok(Loaded::Other("This is not a file.".into()));
    }
    let format = picture_format(path);
    let most = if format.is_some() {
        MAX_PICTURE
    } else {
        MAX_TEXT
    };
    if data.len() > most {
        let size = crate::file_panel::size_text(data.len());
        return Ok(Loaded::Other(format!(
            "This file is too large to show ({size})."
        )));
    }
    let bytes = fs::read(path)?;
    if let Some(format) = format {
        return Ok(Loaded::Picture(format, bytes));
    }
    Ok(match String::from_utf8(bytes) {
        Ok(text) if !text.contains('\0') => Loaded::Text(text),
        _ => Loaded::Other("This file is not text.".into()),
    })
}

/// Whether every line ends as on Windows. The editor gets such text without the `\r`.
fn has_crlf(text: &str) -> bool {
    let lines = text.matches('\n').count();
    lines > 0 && text.matches("\r\n").count() == lines
}

fn for_editor(text: &str) -> String {
    match has_crlf(text) {
        true => text.replace("\r\n", "\n"),
        false => text.to_owned(),
    }
}

/// Fails with `None` if the file is no longer what it was when it was read.
fn write(path: &Path, before: Option<&str>, text: &str) -> Result<(), Option<io::Error>> {
    if let Some(before) = before
        && fs::read(path).map_err(Some)? != before.as_bytes()
    {
        return Err(None);
    }
    fs::write(path, text).map_err(Some)
}

enum Content {
    Loading,
    Text(Entity<EditorState>),
    Changes(Entity<DiffState>),
    Picture(Arc<Image>),
    Note(SharedString),
}

/// The user wants to see the file itself instead of its changes.
pub struct OpenFile(pub PathBuf);

pub struct FileView {
    pub source: Source,
    focus: FocusHandle,
    /// As last read or written.
    loaded: Option<Loaded>,
    content: Content,
    is_edited: bool,
    is_saving: bool,
    /// Whether the file changed on the disk while it was edited here.
    has_conflict: bool,
    problem: Option<SharedString>,
    is_split: bool,
    /// Whether it is in view, as only then it follows the disk.
    pub is_shown: bool,
    _check: Task<()>,
}

impl EventEmitter<OpenFile> for FileView {}

impl Focusable for FileView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        match &self.content {
            Content::Text(editor) => editor.focus_handle(cx),
            Content::Changes(diff) => diff.focus_handle(cx),
            _ => self.focus.clone(),
        }
    }
}

impl FileView {
    pub fn new(source: Source, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let check = cx.spawn_in(window, async move |this, cx| {
            loop {
                let Ok(source) = this.update(cx, |this, _| {
                    let is_first = this.loaded.is_none();
                    let follows = this.is_shown && !this.is_edited && !this.is_saving;
                    (is_first || follows).then(|| this.source.clone())
                }) else {
                    return;
                };
                if let Some(source) = source {
                    let reading = async move { source.read() };
                    let loaded = cx.background_executor().spawn(reading).await;
                    let taken =
                        this.update_in(cx, |this, window, cx| this.take(loaded, window, cx));
                    if taken.is_err() {
                        return;
                    }
                }
                cx.background_executor().timer(CHECK_INTERVAL).await;
            }
        });
        Self {
            source,
            focus: cx.focus_handle(),
            loaded: None,
            content: Content::Loading,
            is_edited: false,
            is_saving: false,
            has_conflict: false,
            problem: None,
            is_split: false,
            is_shown: true,
            _check: check,
        }
    }

    pub fn is_edited(&self) -> bool {
        self.is_edited
    }

    /// What kind of view it is, and its text.
    #[cfg(all(test, unix))]
    pub fn content(&self, cx: &App) -> (&'static str, String) {
        match &self.content {
            Content::Loading => ("loading", String::new()),
            Content::Text(editor) => ("text", editor.read(cx).value().to_string()),
            Content::Changes(_) => ("changes", String::new()),
            Content::Picture(_) => ("picture", String::new()),
            Content::Note(note) => ("note", note.to_string()),
        }
    }

    pub fn has_focus(&self, window: &Window, cx: &App) -> bool {
        self.focus.contains_focused(window, cx)
    }

    fn take(&mut self, loaded: Loaded, window: &mut Window, cx: &mut Context<Self>) {
        // It may have been edited while the disk was read.
        if self.is_edited || self.is_saving || self.loaded.as_ref() == Some(&loaded) {
            return;
        }
        let had_focus = self.has_focus(window, cx);
        self.forget_picture(cx);
        let name = self.source.file();
        self.content = match (&loaded, &self.content) {
            (Loaded::Text(text), Content::Text(editor)) => {
                let editor = editor.clone();
                editor.update(cx, |editor, cx| {
                    let place = editor.cursor_position();
                    editor.set_value(for_editor(text), window, cx);
                    editor.set_cursor_position(place, window, cx);
                });
                Content::Text(editor)
            }
            (Loaded::Text(text), _) => {
                let language = name.extension().or(name.file_name()).unwrap_or_default();
                let language = language.to_string_lossy().to_lowercase();
                let editor = cx.new(|cx| {
                    EditorState::new(window, cx)
                        .language(language)
                        .default_value(for_editor(text))
                });
                cx.subscribe(&editor, |this, editor, event, cx| {
                    if matches!(event, InputEvent::Change) {
                        this.compare(&editor, cx);
                    }
                })
                .detach();
                Content::Text(editor)
            }
            (Loaded::Changes(patch), _) if patch.is_empty() => {
                Content::Note("Nothing changed in this file.".into())
            }
            (Loaded::Changes(patch), shown) => match DiffFile::parse(patch) {
                Ok(files) if files.iter().any(DiffFile::is_binary) => {
                    Content::Note("This file is not text.".into())
                }
                Ok(files) => match shown {
                    Content::Changes(diff) => {
                        diff.update(cx, |diff, cx| diff.set_files(files, cx));
                        Content::Changes(diff.clone())
                    }
                    _ => Content::Changes(cx.new(|cx| DiffState::new(files, cx))),
                },
                Err(error) => Content::Note(error.to_string().into()),
            },
            (Loaded::Picture(format, bytes), _) => {
                Content::Picture(Arc::new(Image::from_bytes(*format, bytes.clone())))
            }
            (Loaded::Other(reason), _) => Content::Note(reason.clone().into()),
        };
        self.loaded = Some(loaded);
        if had_focus {
            window.focus(&self.focus_handle(cx), cx);
        }
        cx.notify();
    }

    fn compare(&mut self, editor: &Entity<EditorState>, cx: &mut Context<Self>) {
        let Some(Loaded::Text(before)) = &self.loaded else {
            return;
        };
        let is_edited = editor.read(cx).value().as_ref() != for_editor(before);
        if self.is_edited != is_edited {
            self.is_edited = is_edited;
            self.has_conflict &= is_edited;
            cx.notify();
        }
    }

    /// Whether it worked. `anyway` replaces what others wrote meanwhile.
    pub fn save(&mut self, anyway: bool, cx: &mut Context<Self>) -> Task<bool> {
        let (Source::File(path), Content::Text(editor), Some(Loaded::Text(before))) =
            (&self.source, &self.content, &self.loaded)
        else {
            return Task::ready(false);
        };
        if self.is_saving {
            return Task::ready(false);
        }
        let mut text = editor.read(cx).value().to_string();
        if has_crlf(before) {
            text = text.replace('\n', "\r\n");
        }
        let (path, editor) = (path.clone(), editor.clone());
        let before = (!anyway).then(|| before.clone());
        self.is_saving = true;
        cx.notify();
        let writing = cx.background_executor().spawn(async move {
            let result = write(&path, before.as_deref(), &text);
            (result, text)
        });
        cx.spawn(async move |this, cx| {
            let (result, text) = writing.await;
            this.update(cx, |this, cx| {
                this.is_saving = false;
                this.has_conflict = matches!(result, Err(None));
                this.problem = match &result {
                    Ok(()) => None,
                    Err(None) => Some("The file was changed by another program.".into()),
                    Err(Some(error)) => Some(format!("Could not save: {error}").into()),
                };
                if result.is_ok() {
                    this.loaded = Some(Loaded::Text(text));
                    this.compare(&editor, cx);
                }
                cx.notify();
                result.is_ok()
            })
            .unwrap_or(false)
        })
    }

    /// Takes what is on the disk instead of what was edited.
    fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let source = self.source.clone();
        let reading = async move { source.read() };
        let reading = cx.background_executor().spawn(reading);
        cx.spawn_in(window, async move |this, cx| {
            let loaded = reading.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.is_edited = false;
                this.has_conflict = false;
                this.problem = None;
                this.loaded = None;
                this.take(loaded, window, cx);
            });
        })
        .detach();
    }

    pub fn toggle_split(&mut self, cx: &mut Context<Self>) {
        self.is_split = !self.is_split;
        let mode = match self.is_split {
            true => DiffMode::Split,
            false => DiffMode::Unified,
        };
        if let Content::Changes(diff) = &self.content {
            diff.update(cx, |diff, cx| diff.set_mode(mode, cx));
        }
        cx.notify();
    }

    /// Frees the picture. Call before the view goes away.
    pub fn forget_picture(&self, cx: &mut App) {
        if let Content::Picture(picture) = &self.content {
            picture.clone().remove_asset(cx);
        }
    }

    fn header(&self, shades: &Shades, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let small = |id: &'static str, label: &'static str| {
            button(id, label, shades)
                .debug_selector(move || id.into())
                .text_size(px(11.))
                .px(px(7.))
                .py(px(1.))
        };
        let file = self.source.file();
        let place = agent::visible(&file.to_string_lossy()).to_string();
        let about = match &self.source {
            Source::File(_) => place,
            Source::Changes { commit: None, .. } => format!("{place} (changes)"),
            Source::Changes {
                commit: Some(id), ..
            } => format!("{place} ({})", id.chars().take(7).collect::<String>()),
        };
        let split = matches!(self.content, Content::Changes(_)).then(|| {
            let label = if self.is_split {
                "Unified"
            } else {
                "Side by Side"
            };
            small("file-split", label).on_click(cx.listener(|this, _, _, cx| this.toggle_split(cx)))
        });
        let open = matches!(self.source, Source::Changes { .. }).then(|| {
            let file = file.clone();
            small("file-open", "Open File")
                .on_click(cx.listener(move |_, _, _, cx| cx.emit(OpenFile(file.clone()))))
        });
        let save = self.is_edited.then(|| {
            small("file-save", "Save")
                .on_click(cx.listener(|this, _, _, cx| this.save(false, cx).detach()))
        });
        let reveal = small("file-reveal", "Show in Folder")
            .on_click(move |_: &ClickEvent, _, cx| cx.reveal_path(&file));
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(8.))
            .px(px(14.))
            .py(px(6.))
            .border_b_1()
            .border_color(shades.border)
            .child(
                text(11.5, shades.muted, about)
                    .flex_1()
                    .min_w_0()
                    .truncate(),
            )
            .children(save)
            .children(split)
            .children(open)
            .child(reveal)
    }

    fn problem(&self, shades: &Shades, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let problem = self.problem.clone()?;
        let choices = self.has_conflict.then(|| {
            let reload = button("file-reload", "Discard Mine", shades)
                .debug_selector(|| "file-reload".into())
                .on_click(cx.listener(|this, _, window, cx| this.reload(window, cx)));
            let replace = button("file-replace", "Save Mine Anyway", shades)
                .debug_selector(|| "file-replace".into())
                .on_click(cx.listener(|this, _, _, cx| this.save(true, cx).detach()));
            div()
                .flex()
                .flex_none()
                .gap(px(8.))
                .child(reload)
                .child(replace)
        });
        Some(
            div()
                .debug_selector(|| "file-problem".into())
                .flex()
                .flex_none()
                .items_center()
                .gap(px(8.))
                .px(px(14.))
                .py(px(6.))
                .bg(shades.raised)
                .child(text(12., shades.red, problem).flex_1().min_w_0().truncate())
                .children(choices),
        )
    }

    fn body(&self, shades: &Shades, cx: &App) -> AnyElement {
        let middle = || {
            div()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(12.))
        };
        match &self.content {
            Content::Loading => middle()
                .child(text(12., shades.muted, "Loading…"))
                .into_any_element(),
            Content::Text(editor) => Editor::new(editor)
                .appearance(false)
                .bordered(false)
                .aria_label(self.source.name())
                .h(relative(1.))
                .into_any_element(),
            Content::Changes(diff) => {
                let look = terminal_view::appearance(cx);
                Diff::new(diff)
                    .header_visible(false)
                    .size_full()
                    .font_family(look.font.family.clone())
                    .text_size(px(look.font.size))
                    .into_any_element()
            }
            Content::Picture(picture) => middle()
                .p(px(20.))
                .child(
                    img(picture.clone())
                        .max_w_full()
                        .max_h_full()
                        .object_fit(ObjectFit::ScaleDown),
                )
                .into_any_element(),
            Content::Note(note) => {
                let file = self.source.file();
                middle()
                    .debug_selector(|| "file-note".into())
                    .child(text(12.5, shades.muted, note.clone()))
                    .child(
                        main_button("file-external", "Open in Another App", shades)
                            .on_click(move |_, _, cx| cx.open_with_system(&file)),
                    )
                    .into_any_element()
            }
        }
    }
}

impl Render for FileView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let shades = Shades::new(&terminal_view::appearance(cx).colors);
        div()
            .debug_selector(|| "file-view".into())
            .key_context(CONTEXT)
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &SaveFile, _, cx| this.save(false, cx).detach()))
            // The items of the menu bar are those of the terminals.
            .on_action(|_: &terminal_view::Copy, window, cx| {
                window.dispatch_action(Box::new(input::Copy), cx);
            })
            .on_action(|_: &terminal_view::Paste, window, cx| {
                window.dispatch_action(Box::new(input::Paste), cx);
            })
            .size_full()
            .flex()
            .flex_col()
            .bg(shades.background)
            .text_color(shades.foreground)
            .child(self.header(&shades, cx))
            .children(self.problem(&shades, cx))
            .child(div().flex_1().min_h_0().child(self.body(&shades, cx)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_are_read_by_their_kind() {
        let dir = std::env::temp_dir().join(format!("nt-file-view-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let read = |name: &str, bytes: &[u8]| {
            let path = dir.join(name);
            fs::write(&path, bytes).unwrap();
            Source::File(path).read()
        };
        assert_eq!(read("a.txt", b"one\n"), Loaded::Text("one\n".into()));
        let png = Loaded::Picture(ImageFormat::Png, vec![1, 2]);
        assert_eq!(read("A.PNG", &[1, 2]), png);
        for bytes in [&b"\xff\xfe"[..], b"a\0b"] {
            assert!(matches!(read("raw", bytes), Loaded::Other(_)));
        }
        let large = vec![b'a'; MAX_TEXT as usize + 1];
        assert!(matches!(read("large", &large), Loaded::Other(_)));
        assert!(matches!(Source::File(dir.clone()).read(), Loaded::Other(_)));
        let gone = Source::File(dir.join("gone"));
        assert!(matches!(gone.read(), Loaded::Other(_)));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn saving_keeps_what_others_wrote() {
        let path = std::env::temp_dir().join(format!("nt-file-save-{}", std::process::id()));
        fs::write(&path, "one").unwrap();
        assert!(write(&path, Some("one"), "two").is_ok());
        assert!(matches!(write(&path, Some("one"), "three"), Err(None)));
        assert_eq!(fs::read_to_string(&path).unwrap(), "two");
        assert!(write(&path, None, "three").is_ok());
        assert_eq!(fs::read_to_string(&path).unwrap(), "three");
        fs::remove_file(&path).unwrap();
    }

    #[test]
    fn only_text_with_one_kind_of_line_end_is_converted() {
        assert_eq!(for_editor("a\r\nb\r\n"), "a\nb\n");
        assert_eq!(for_editor("a\r\nb\n"), "a\r\nb\n");
        assert_eq!(for_editor("a"), "a");
    }
}
