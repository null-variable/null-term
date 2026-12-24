//! The design of the File Panel: remote files and transfers. Nothing is behind it yet.

use crate::chrome::{Shades, button, not_ready, panel_header, preview_notice, right_panel, text};
use gpui::{
    Div, Hsla, InteractiveElement, IntoElement, ParentElement, StatefulInteractiveElement, Styled,
    div, prelude::FluentBuilder, px, relative,
};

const WIDTH: f32 = 420.;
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

pub fn file_panel(shades: &Shades) -> impl IntoElement + use<> {
    let act = |id: &'static str, label: &'static str| {
        not_ready(button(id, label, shades).px(px(10.)), FEATURE)
    };
    let tools = div()
        .flex()
        .flex_none()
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
