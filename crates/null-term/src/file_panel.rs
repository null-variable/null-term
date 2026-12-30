//! The File Panel for this computer: the files around the focused pane.

use crate::{
    chrome::{Shades, right_panel, text},
    file_view::Source,
    workspace::{Workspace, short_path},
};
use gpui::{
    Context, InteractiveElement, IntoElement, ParentElement, Role, StatefulInteractiveElement,
    Styled, div, px,
};

use std::{
    fs,
    path::{Path, PathBuf},
};

pub const WIDTH: f32 = 320.;
/// Each one takes time to lay out.
const MOST_FILES: usize = 500;
/// What a directory of this computer has in it.
#[derive(Debug, PartialEq)]
pub struct Folder {
    pub path: PathBuf,
    /// Directories first.
    pub files: Vec<LocalFile>,
    /// How many files are left out.
    pub more: usize,
}

#[derive(Debug, PartialEq)]
pub struct LocalFile {
    pub name: String,
    pub path: PathBuf,
    /// `None` for a directory.
    pub size: Option<u64>,
}

/// Reads the disk, so not for the main thread.
pub fn read_folder(path: &Path) -> Option<Folder> {
    let mut files: Vec<_> = fs::read_dir(path)
        .ok()?
        .flatten()
        .map(|file| {
            let path = file.path();
            // Follows links. One that leads nowhere counts as an empty file.
            let size = match fs::metadata(&path) {
                Ok(data) if data.is_dir() => None,
                Ok(data) => Some(data.len()),
                Err(_) => Some(0),
            };
            LocalFile {
                name: file.file_name().to_string_lossy().into_owned(),
                path,
                size,
            }
        })
        .collect();
    files.sort_by_cached_key(|file| (file.size.is_some(), file.name.to_lowercase()));
    let more = files.len().saturating_sub(MOST_FILES);
    files.truncate(MOST_FILES);
    Some(Folder {
        path: path.to_owned(),
        files,
        more,
    })
}

pub fn size_text(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut size = bytes as f64 / 1024.;
    let mut unit = 0;
    // What would be written as 1024.0 goes to the next unit.
    while size >= 1023.95 && unit + 1 < UNITS.len() {
        size /= 1024.;
        unit += 1;
    }
    format!("{size:.1} {}", UNITS[unit])
}

/// The files around the focused pane. A click opens a directory here, and a file in
/// place of the terminals. `no_folder` is what to say without one.
pub fn folder_panel(
    folder: Option<&Folder>,
    no_folder: &str,
    shades: &Shades,
    cx: &mut Context<Workspace>,
) -> impl IntoElement + use<> {
    let raised = shades.raised;
    let row = |index: usize, icon, name: String, size: String, color| {
        div()
            .id(("local-file", index))
            .role(Role::Button)
            .aria_label(name.clone())
            .debug_selector({
                let name = name.clone();
                move || format!("local-file-{name}")
            })
            .flex()
            .flex_none()
            .items_center()
            .gap(px(8.))
            .h(px(26.))
            .px(px(14.))
            .cursor_pointer()
            .hover(move |row| row.bg(raised))
            .child(text(12.5, shades.muted, icon).flex_none().w(px(14.)))
            .child(text(12.5, color, name).flex_1().min_w_0().truncate())
            .child(text(11.5, shades.muted, size).flex_none())
    };
    let mut rows = Vec::new();
    if let Some(parent) = folder.and_then(|folder| folder.path.parent()) {
        let parent = parent.to_owned();
        rows.push(
            row(0, "↰", "..".into(), String::new(), shades.foreground)
                .on_click(cx.listener(move |this, _, _, cx| this.browse(parent.clone(), cx))),
        );
    }
    for (index, file) in folder.iter().flat_map(|folder| &folder.files).enumerate() {
        let is_hidden = file.name.starts_with('.');
        let color = if is_hidden {
            shades.muted
        } else {
            shades.foreground
        };
        let path = file.path.clone();
        let is_folder = file.size.is_none();
        let icon = if is_folder { "▸" } else { "·" };
        let size = file.size.map(size_text).unwrap_or_default();
        rows.push(
            row(index + 1, icon, file.name.clone(), size, color).on_click(cx.listener(
                move |this, _, window, cx| {
                    if is_folder {
                        this.browse(path.clone(), cx);
                    } else {
                        this.open_file(Source::File(path.clone()), window, cx);
                    }
                },
            )),
        );
    }
    let note = match folder {
        None => Some(no_folder.to_owned()),
        Some(folder) if folder.more > 0 => Some(format!("{} more files", folder.more)),
        Some(_) => None,
    };
    let note = note.map(|note| text(11.5, shades.muted, note).px(px(14.)).py(px(8.)));
    let place = folder.map(|folder| short_path(&folder.path));
    right_panel(WIDTH, shades)
        .debug_selector(|| "file-panel".into())
        .children(place.map(|place| {
            text(11.5, shades.muted, place)
                .flex_none()
                .px(px(14.))
                .py(px(8.))
                .truncate()
        }))
        .child(
            div()
                .id("local-files")
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .children(rows)
                .children(note),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_come_before_files() {
        let dir = std::env::temp_dir().join(format!("nt-folder-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::create_dir_all(dir.join("Docs")).unwrap();
        fs::write(dir.join("b.txt"), "12345").unwrap();
        fs::write(dir.join("A.txt"), "").unwrap();
        let folder = read_folder(&dir).unwrap();
        let files = folder.files.iter();
        let files: Vec<_> = files.map(|file| (file.name.as_str(), file.size)).collect();
        assert_eq!(
            files,
            [
                ("Docs", None),
                ("src", None),
                ("A.txt", Some(0)),
                ("b.txt", Some(5))
            ]
        );
        assert_eq!(folder.more, 0);

        for index in 0..MOST_FILES {
            fs::write(dir.join(format!("{index}.log")), "").unwrap();
        }
        let folder = read_folder(&dir).unwrap();
        assert_eq!((folder.files.len(), folder.more), (MOST_FILES, 4));
        fs::remove_dir_all(&dir).unwrap();
        assert_eq!(read_folder(&dir), None);
    }

    #[test]
    fn sizes_are_short() {
        let sizes = [0, 1023, 1024, 1024 * 1024 - 1, 5 * 1024 * 1024 * 1024];
        let sizes = sizes.map(size_text);
        assert_eq!(sizes, ["0 B", "1023 B", "1.0 KB", "1.0 MB", "5.0 GB"]);
    }
}
