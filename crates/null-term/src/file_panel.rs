//! The File Panel: the files around the focused pane. For hosts there is only the design yet.

use crate::{
    chrome::{Shades, button, not_ready, panel_header, preview_notice, right_panel, text},
    workspace::{Workspace, short_path},
};
use gpui::{
    Context, Div, Hsla, InteractiveElement, IntoElement, ParentElement, StatefulInteractiveElement,
    Styled, div, prelude::FluentBuilder, px, relative,
};

use std::{
    fs,
    path::{Path, PathBuf},
};

pub const WIDTH: f32 = 320.;
/// Each one takes time to lay out.
const MOST_FILES: usize = 500;
const FEATURE: &str = "The File Panel";

/// Icon, name, size and time.
const FILES: [[&str; 4]; 8] = [
    ["↰", "..", "", ""],
    ["▸", "2026-08-14_0912", "—", "Today 09:12"],
    ["▸", "2026-08-12_1730", "—", "Aug 12"],
    ["▸", "2026-08-09_1044", "—", "Aug 9"],
    ["↪", "current → 2026-08-14_0912", "—", "Today 09:12"],
    ["·", "app.env", "2.1 KB", "Today 09:10"],
    ["·", "release.json", "486 B", "Today 09:12"],
    ["·", "app-2026-08-14.tar.zst", "38.4 MB", "Today 09:11"],
];

/// What a directory of this computer has in it.
#[derive(Debug, PartialEq)]
pub struct Folder {
    path: PathBuf,
    /// Directories first.
    files: Vec<LocalFile>,
    /// How many files are left out.
    more: usize,
}

#[derive(Debug, PartialEq)]
struct LocalFile {
    name: String,
    path: PathBuf,
    /// `None` for a directory.
    size: Option<u64>,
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

fn size_text(bytes: u64) -> String {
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

/// The files around the focused pane. A click opens a directory here, and shows a file in the file
/// manager.
pub fn folder_panel(
    folder: Option<&Folder>,
    shades: &Shades,
    cx: &mut Context<Workspace>,
) -> impl IntoElement + use<> {
    let raised = shades.raised;
    let row = |index: usize, icon, name: String, size: String, color| {
        div()
            .id(("local-file", index))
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
                move |this, _, _, cx| {
                    if is_folder {
                        this.browse(path.clone(), cx);
                    } else {
                        cx.reveal_path(&path);
                    }
                },
            )),
        );
    }
    let note = match folder {
        None => Some("The folder of this session is not known.".to_owned()),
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

/// What the File Panel will be for a host.
pub fn file_panel(shades: &Shades) -> impl IntoElement + use<> {
    let act = |id: &'static str, label: &'static str| {
        not_ready(button(id, label, shades).px(px(10.)), FEATURE)
    };
    let tools = div()
        .flex()
        .flex_none()
        .flex_wrap()
        .gap(px(6.))
        .px(px(14.))
        .py(px(8.))
        .border_b_1()
        .border_color(shades.border)
        .child(act("files-upload", "↑ Upload"))
        .child(act("files-download", "↓ Download"))
        .child(act("files-folder", "+ Folder"))
        .child(act("files-swap", "Local ⇄ Remote").ml_auto());

    let files = FILES.iter().enumerate().map(|(index, cells)| {
        let raised = shades.raised;
        let is_link = cells[0] == "↪";
        let color = if is_link {
            shades.accent
        } else {
            shades.foreground
        };
        let row = file(*cells, color, shades)
            .id(("file", index))
            .cursor_pointer()
            .hover(move |row| row.bg(raised))
            .when(cells[1] == "app.env", |row| row.bg(raised));
        not_ready(row, FEATURE)
    });
    let list = div()
        .id("files-list")
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .py(px(6.))
        .overflow_y_scroll()
        .child(
            file(["", "Name", "Size", "Modified"], shades.dim, shades)
                .border_b_1()
                .border_color(shades.border),
        )
        .children(files)
        .child(
            div()
                .flex()
                .flex_none()
                .justify_center()
                .m(px(14.))
                .py(px(8.))
                .rounded(px(6.))
                .border_1()
                .border_dashed()
                .border_color(shades.border)
                .child(text(11.5, shades.muted, "Drop files here to upload")),
        );

    let transfers = div()
        .flex()
        .flex_col()
        .flex_none()
        .gap(px(10.))
        .px(px(14.))
        .py(px(10.))
        .border_t_1()
        .border_color(shades.border)
        .child(
            div()
                .flex()
                .child(text(11., shades.muted, "Transfers · 2"))
                .child(text(11., shades.muted, "3 parallel").ml_auto()),
        )
        .child(transfer(
            "↓ app-2026-08-14.tar.zst",
            "62% · 18.2 MB/s",
            shades.muted,
            0.62,
            shades,
        ))
        .child(transfer(
            "↑ app.env (auto-upload after edit)",
            "Confirm overwrite",
            shades.yellow,
            0.,
            shades,
        ))
        .child(
            div()
                .flex()
                .gap(px(6.))
                .child(act("files-overwrite", "Overwrite").py(px(2.)))
                .child(act("files-skip", "Skip").py(px(2.)))
                .child(act("files-rename", "Rename").py(px(2.))),
        );

    right_panel(WIDTH, shades)
        .debug_selector(|| "file-panel".into())
        .child(
            panel_header(shades).child("Files · SFTP").child(
                text(11.5, shades.muted, "prod-web-01 · /srv/app/releases")
                    .min_w_0()
                    .truncate()
                    .ml_auto(),
            ),
        )
        .child(preview_notice(FEATURE, shades))
        .child(tools)
        .child(list)
        .child(transfers)
}

fn file([icon, name, size, time]: [&'static str; 4], color: Hsla, shades: &Shades) -> Div {
    let cell = |width: f32, label| {
        div()
            .flex()
            .flex_none()
            .justify_end()
            .w(px(width))
            .child(text(11.5, shades.muted, label))
    };
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(8.))
        .h(px(26.))
        .px(px(14.))
        .child(
            div()
                .flex_none()
                .w(px(14.))
                .text_color(shades.muted)
                .child(icon),
        )
        .child(text(12.5, color, name).flex_1().min_w_0().truncate())
        .child(cell(60., size))
        .child(cell(80., time))
}

fn transfer(
    name: &'static str,
    info: &'static str,
    info_color: Hsla,
    progress: f32,
    shades: &Shades,
) -> Div {
    let bar = div().h_full().w(relative(progress)).rounded(px(2.));
    div()
        .flex()
        .flex_col()
        .gap(px(6.))
        .child(
            div()
                .flex()
                .child(name)
                .child(text(12., info_color, info).ml_auto()),
        )
        .child(
            div()
                .h(px(4.))
                .rounded(px(2.))
                .bg(shades.border)
                .child(bar.bg(shades.accent)),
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
