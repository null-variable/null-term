//! A file in place of the terminals: text to edit, what changed in it, or a picture.

#[cfg(target_os = "macos")]
use crate::video_view::{Player, VideoView};
use crate::{
    chrome::{Shades, button, main_button, text},
    pdf_view::{self, PdfView},
    remote_files::{RemoteFiles, Sent},
};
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
    text::TextView,
};
use percent_encoding::percent_decode_str;
use std::{
    fs, io,
    path::{Component, Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant, SystemTime},
};

actions!(file, [SaveFile]);

/// How often to look whether a file has reached its host.
const SENDING: Duration = Duration::from_millis(50);
/// How long closing a file waits for it to reach its host before it asks.
const PATIENCE: Duration = Duration::from_secs(3);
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
    /// The copy of a file of a host, which is sent back when it is saved.
    Remote {
        host: String,
        path: String,
        local: PathBuf,
    },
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
            Self::Remote { path, .. } | Self::Changes { path, .. } => Path::new(path),
        };
        let name = path.file_name().unwrap_or(path.as_os_str());
        agent::visible(&name.to_string_lossy()).to_string()
    }

    /// The file as it is now, which may be gone.
    fn file(&self) -> PathBuf {
        match self {
            Self::File(path) | Self::Remote { local: path, .. } => path.clone(),
            Self::Changes { root, path, .. } => {
                agent::worktree::root(root).unwrap_or(root).join(path)
            }
        }
    }

    /// Reads the disk and may run git.
    fn read(&self) -> Loaded {
        let loaded = match self {
            Self::File(path) | Self::Remote { local: path, .. } => read_file(path),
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
    Pdf(Vec<u8>),
    /// With when it was written, as the player reads it.
    Video(Option<SystemTime>),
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

fn has_extension(path: &Path, extensions: &[&str]) -> bool {
    let extension = path.extension().and_then(|extension| extension.to_str());
    extension.is_some_and(|own| extensions.iter().any(|one| own.eq_ignore_ascii_case(one)))
}

fn is_markdown(path: &Path) -> bool {
    has_extension(path, &["md", "markdown"])
}

fn is_video(path: &Path) -> bool {
    has_extension(path, &["mp4", "m4v", "mov", "webm", "mkv", "avi"])
}

/// How large the file may be to be shown.
pub fn most(path: &Path) -> u64 {
    match picture_format(path).is_some() || has_extension(path, &["pdf"]) || is_video(path) {
        true => MAX_PICTURE,
        false => MAX_TEXT,
    }
}

/// Where a link or picture of a Markdown file in `dir` leads to, if that is a file.
fn linked_file(dir: &Path, link: &str) -> Option<PathBuf> {
    let link = link.split(['#', '?']).next()?;
    let link = percent_decode_str(link).decode_utf8().ok()?;
    // On Windows, a path can lead to a server, which even looking for the file would contact.
    let mut parts = Path::new(&*link).components();
    if parts.any(|part| matches!(part, Component::Prefix(_) | Component::RootDir)) {
        return None;
    }
    let path = dir.join(&*link);
    // Reading a pipe may never end.
    (!link.is_empty() && path.is_file()).then_some(path)
}

fn stamp(path: &Path) -> Option<(SystemTime, u64)> {
    let data = fs::metadata(path).ok()?;
    Some((data.modified().ok()?, data.len()))
}

fn read_file(path: &Path) -> io::Result<Loaded> {
    let data = fs::metadata(path)?;
    // Reading a pipe may never end.
    if !data.is_file() {
        return Ok(Loaded::Other("This is not a file.".into()));
    }
    // The player only reads what it needs.
    if is_video(path) {
        return Ok(Loaded::Video(data.modified().ok()));
    }
    let format = picture_format(path);
    if data.len() > most(path) {
        let size = crate::file_panel::size_text(data.len());
        return Ok(Loaded::Other(format!(
            "This file is too large to show ({size})."
        )));
    }
    let bytes = fs::read(path)?;
    if let Some(format) = format {
        return Ok(Loaded::Picture(format, bytes));
    }
    if has_extension(path, &["pdf"]) {
        return Ok(Loaded::Pdf(bytes));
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
    Pdf(Entity<PdfView>),
    #[cfg(target_os = "macos")]
    Video(Entity<VideoView>),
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
    /// Whether Markdown is shown as it is meant to look.
    is_preview: bool,
    /// Sends the copy of a file of a host back.
    remote: Option<Entity<RemoteFiles>>,
    /// Of a large file when it was last read, which is not read again before it changes.
    stamp: Option<(SystemTime, u64)>,
    /// Whether it is in view, as only then it follows the disk.
    is_shown: bool,
    _check: Task<()>,
}

impl EventEmitter<OpenFile> for FileView {}

impl Focusable for FileView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        match &self.content {
            Content::Text(editor) if !self.is_preview => editor.focus_handle(cx),
            Content::Changes(diff) => diff.focus_handle(cx),
            #[cfg(target_os = "macos")]
            Content::Video(video) => video.focus_handle(cx),
            _ => self.focus.clone(),
        }
    }
}

impl FileView {
    pub fn new(
        source: Source,
        remote: Option<Entity<RemoteFiles>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        if let Some(remote) = &remote {
            cx.observe(remote, |_, _, cx| cx.notify()).detach();
        }
        let check = cx.spawn_in(window, async move |this, cx| {
            loop {
                let Ok(source) = this.update(cx, |this, _| {
                    let is_first = this.loaded.is_none();
                    let follows = this.is_shown && !this.is_edited && !this.is_saving;
                    (is_first || follows).then(|| (this.source.clone(), this.stamp))
                }) else {
                    return;
                };
                if let Some((source, before)) = source {
                    let reading = async move {
                        let now = stamp(&source.file());
                        let is_same = before.is_some() && before == now;
                        (!is_same).then(|| (source.read(), now))
                    };
                    let read = cx.background_executor().spawn(reading).await;
                    let Some((loaded, now)) = read else {
                        cx.background_executor().timer(CHECK_INTERVAL).await;
                        continue;
                    };
                    let is_large = matches!(
                        loaded,
                        Loaded::Picture(..) | Loaded::Pdf(_) | Loaded::Video(_)
                    );
                    let taken = this.update_in(cx, |this, window, cx| {
                        this.stamp = now.filter(|_| is_large);
                        this.take(loaded, window, cx);
                    });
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
            is_preview: false,
            remote,
            stamp: None,
            is_shown: true,
            _check: check,
        }
    }

    pub fn is_edited(&self) -> bool {
        self.is_edited
    }

    /// Whether something is lost if the app quits now.
    pub fn is_unsaved(&self, cx: &App) -> bool {
        self.is_edited || !matches!(self.sent(cx), Sent::Yes)
    }

    pub fn sent(&self, cx: &App) -> Sent {
        match (&self.source, &self.remote) {
            (Source::Remote { local, .. }, Some(remote)) => remote.read(cx).sent(local, cx),
            _ => Sent::Yes,
        }
    }

    /// Waits until it is known whether the host got what was saved, but not for long. `None` if
    /// nothing is on its way.
    pub fn settles(&self, cx: &mut Context<Self>) -> Option<Task<()>> {
        if !matches!(self.sent(cx), Sent::Sending) {
            return None;
        }
        let begin = Instant::now();
        Some(cx.spawn(async move |this, cx| {
            let is_sending = |this: &Self, cx: &App| matches!(this.sent(cx), Sent::Sending);
            while begin.elapsed() < PATIENCE && this.read_with(cx, is_sending).unwrap_or(false) {
                cx.background_executor().timer(SENDING).await;
            }
        }))
    }

    /// Sends what was saved to the host, over what is there now.
    pub fn send_anyway(&self, cx: &mut Context<Self>) {
        let (Source::Remote { local, .. }, Some(remote)) = (&self.source, &self.remote) else {
            return;
        };
        let sent = self.sent(cx);
        remote.update(cx, |remote, cx| match sent {
            Sent::Conflict(transfer) => remote.overwrite(transfer, cx),
            Sent::No => remote.send_again(local, cx),
            Sent::Yes | Sent::Sending => {}
        });
    }

    /// Gives up what did not reach the host.
    pub fn discard(&self, cx: &mut Context<Self>) {
        if let (Source::Remote { local, .. }, Some(remote)) = (&self.source, &self.remote)
            && !matches!(self.sent(cx), Sent::Yes)
        {
            remote.update(cx, |remote, cx| remote.discard(local, cx));
        }
    }

    /// Switches between Markdown and what it looks like.
    pub fn toggle_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.is_preview = !self.is_preview;
        window.focus(&self.focus_handle(cx), cx);
        cx.notify();
    }

    /// What kind of view it is, and its text.
    #[cfg(all(test, unix))]
    pub fn content(&self, cx: &App) -> (&'static str, String) {
        match &self.content {
            Content::Loading => ("loading", String::new()),
            Content::Text(editor) => ("text", editor.read(cx).value().to_string()),
            Content::Changes(_) => ("changes", String::new()),
            Content::Picture(_) => ("picture", String::new()),
            #[cfg(target_os = "macos")]
            Content::Video(_) => ("video", String::new()),
            Content::Pdf(pdf) => ("pdf", pdf.read(cx).drawn().to_string()),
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
            (Loaded::Pdf(bytes), _) => {
                let bytes = bytes.clone();
                let opening = cx.background_spawn(async move { pdf_view::open(bytes) });
                cx.spawn_in(window, async move |this, cx| {
                    let pdf = opening.await;
                    let _ = this.update(cx, |this, cx| {
                        if !matches!(this.loaded, Some(Loaded::Pdf(_))) {
                            return;
                        }
                        this.forget_picture(cx);
                        this.content = match pdf {
                            Some(pdf) => {
                                let pdf = cx.new(|_| PdfView::new(pdf));
                                cx.observe(&pdf, |_, _, cx| cx.notify()).detach();
                                Content::Pdf(pdf)
                            }
                            None => {
                                Content::Note("This PDF file is broken or needs a password.".into())
                            }
                        };
                        cx.notify();
                    });
                })
                .detach();
                Content::Loading
            }
            #[cfg(target_os = "macos")]
            (Loaded::Video(_), _) => match Player::new(&name) {
                Some(player) => Content::Video(cx.new(|cx| VideoView::new(player, cx))),
                None => Content::Note("This video cannot be shown.".into()),
            },
            // shortcut: only macOS has a player that comes with the system and that GPUI can show.
            #[cfg(not(target_os = "macos"))]
            (Loaded::Video(_), _) => Content::Note("Videos play in another app.".into()),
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
        let path = match &self.source {
            Source::File(path) | Source::Remote { local: path, .. } => path,
            Source::Changes { .. } => return Task::ready(false),
        };
        let (Content::Text(editor), Some(Loaded::Text(before))) = (&self.content, &self.loaded)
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
                    if let (Source::Remote { local, .. }, Some(remote)) =
                        (&this.source, &this.remote)
                    {
                        remote.update(cx, |remote, cx| remote.send_saved(local, cx));
                    }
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

    /// A video goes on only while it is in view.
    pub fn set_shown(&mut self, is_shown: bool, _cx: &mut Context<Self>) {
        self.is_shown = is_shown;
        #[cfg(target_os = "macos")]
        if let Content::Video(video) = &self.content
            && !is_shown
        {
            video.update(_cx, |video, cx| video.pause(cx));
        }
    }

    /// Frees the picture. Call before the view goes away.
    pub fn forget_picture(&self, cx: &mut App) {
        if let Content::Picture(picture) = &self.content {
            picture.clone().remove_asset(cx);
        }
        if let Content::Pdf(pdf) = &self.content {
            pdf.update(cx, |pdf, cx| pdf.forget(cx));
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
            Source::Remote { host, path, .. } => {
                agent::visible(&format!("{host}:{path}")).to_string()
            }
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
        let can_preview = matches!(self.content, Content::Text(_)) && is_markdown(&file);
        let preview = can_preview.then(|| {
            let label = if self.is_preview { "Edit" } else { "Preview" };
            small("file-preview", label)
                .on_click(cx.listener(|this, _, window, cx| this.toggle_preview(window, cx)))
        });
        let place = match &self.content {
            Content::Pdf(pdf) => {
                let (page, all) = pdf.read(cx).place();
                Some(text(11.5, shades.muted, format!("{page} / {all}")).flex_none())
            }
            _ => None,
        };
        let is_sending = matches!(self.sent(cx), Sent::Sending);
        let sending = is_sending.then(|| text(11.5, shades.muted, "Sending…").flex_none());
        let open = matches!(self.source, Source::Changes { .. }).then(|| {
            let file = file.clone();
            small("file-open", "Open File")
                .on_click(cx.listener(move |_, _, _, cx| cx.emit(OpenFile(file.clone()))))
        });
        let save = self.is_edited.then(|| {
            small("file-save", "Save")
                .on_click(cx.listener(|this, _, _, cx| this.save(false, cx).detach()))
        });
        // Not for the copy of a file of a host, which is only there for a while.
        let is_remote = matches!(self.source, Source::Remote { .. });
        let reveal = (!is_remote).then(|| {
            small("file-reveal", "Show in Folder")
                .on_click(move |_: &ClickEvent, _, cx| cx.reveal_path(&file))
        });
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
            .children(place)
            .children(sending)
            .children(save)
            .children(preview)
            .children(split)
            .children(open)
            .children(reveal)
    }

    fn problem(&self, shades: &Shades, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let row = |problem: SharedString| {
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
        };
        let Some(problem) = self.problem.clone() else {
            let (Source::Remote { host, local, .. }, Some(remote)) = (&self.source, &self.remote)
            else {
                return None;
            };
            let (remote, local) = (remote.clone(), local.clone());
            return match self.sent(cx) {
                Sent::Yes | Sent::Sending => None,
                Sent::Conflict(transfer) => {
                    let replace = button("file-send-anyway", "Overwrite", shades)
                        .debug_selector(|| "file-send-anyway".into())
                        .on_click(move |_, _, cx| {
                            let transfer = transfer.clone();
                            remote.update(cx, |remote, cx| remote.overwrite(transfer, cx));
                        });
                    let problem = format!("The file on {host} has changed in the meantime.");
                    Some(row(problem.into()).child(replace))
                }
                Sent::No => {
                    let again = button("file-send-again", "Try Again", shades)
                        .debug_selector(|| "file-send-again".into())
                        .on_click(move |_, _, cx| {
                            remote.update(cx, |remote, cx| remote.send_again(&local, cx));
                        });
                    let problem = format!("What you saved has not reached {host}.");
                    Some(row(problem.into()).child(again))
                }
            };
        };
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
        Some(row(problem).children(choices))
    }

    fn markdown(&self, source: String, cx: &mut Context<Self>) -> AnyElement {
        let dir = self
            .source
            .file()
            .parent()
            .unwrap_or(Path::new(""))
            .to_owned();
        let pictures = dir.clone();
        let this = cx.weak_entity();
        let view = TextView::markdown("markdown", source)
            .scrollable(true)
            .image_source(move |link| match linked_file(&pictures, link.as_ref()) {
                Some(path) => path.into(),
                None => link.clone().into(),
            })
            .on_link_click(move |link, _, _, cx| {
                // The file may come from anywhere, so other kinds of links do nothing.
                let is_web = ["https://", "http://", "mailto:"];
                if is_web.iter().any(|start| link.starts_with(start)) {
                    cx.open_url(link);
                } else if let Some(path) = linked_file(&dir, link) {
                    let _ = this.update(cx, |_, cx| cx.emit(OpenFile(path)));
                }
            });
        div()
            .debug_selector(|| "file-markdown".into())
            .size_full()
            .px(px(24.))
            .py(px(12.))
            .child(view)
            .into_any_element()
    }

    fn body(&self, shades: &Shades, cx: &mut Context<Self>) -> AnyElement {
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
            Content::Text(editor) if self.is_preview => {
                let source = editor.read(cx).value().to_string();
                self.markdown(source, cx)
            }
            Content::Pdf(pdf) => pdf.clone().into_any_element(),
            #[cfg(target_os = "macos")]
            Content::Video(video) => video.clone().into_any_element(),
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
                // The system would run some files of the host instead of showing them.
                let is_safe = !matches!(self.source, Source::Remote { .. })
                    || is_video(&file)
                    || has_extension(&file, &["pdf"]);
                let open = is_safe.then(|| {
                    main_button("file-external", "Open in Another App", shades)
                        .on_click(move |_, _, cx| cx.open_with_system(&file))
                });
                middle()
                    .debug_selector(|| "file-note".into())
                    .child(text(12.5, shades.muted, note.clone()))
                    .children(open)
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
    fn links_only_lead_to_files() {
        let dir = std::env::temp_dir().join(format!("nt-file-links-{}", std::process::id()));
        fs::create_dir_all(dir.join("sub")).unwrap();
        let file = dir.join("a b.md");
        fs::write(&file, "").unwrap();
        assert_eq!(linked_file(&dir, "a%20b.md#part"), Some(file));
        for link in [
            "sub",
            "gone.md",
            "#part",
            "https://example.com",
            "/etc/hosts",
            "//host/a.md",
        ] {
            assert_eq!(linked_file(&dir, link), None);
        }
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
