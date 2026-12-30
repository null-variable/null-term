//! The pages of a PDF file below each other. Only those near the view are kept as pictures.

use crate::chrome::{Shades, text};
use gpui::{
    AppContext, Context, InteractiveElement, IntoElement, ListAlignment, ListState, ParentElement,
    Render, RenderImage, Styled, Task, Window, div, img, list, px,
};
use hayro::{
    PixmapSettings, RenderCache, RenderSettings, hayro_interpret::InterpreterSettings,
    hayro_syntax::Pdf, vello_cpu::color::palette::css::WHITE,
};
use std::{
    collections::HashMap,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::Arc,
};

/// Pixels of the screen for a point of the page.
const ZOOM: f32 = 1.3;
/// More pixels than on the screen, for those with a high resolution.
const SHARPNESS: f32 = 2.;
/// No side of a picture has more pixels, whatever the file says.
const MAX_SIDE: f32 = 4096.;
/// How many pages before and after the one in view stay.
const NEAR: usize = 4;

enum Page {
    Drawing { _task: Task<()> },
    Drawn(Arc<RenderImage>),
    Failed,
}

pub struct Document {
    pdf: Arc<Pdf>,
    /// The width and height of each page in points.
    sizes: Vec<(f32, f32)>,
}

pub struct PdfView {
    document: Document,
    pages: HashMap<usize, Page>,
    list: ListState,
}

/// Takes a while for large files. `None` if the file is broken or needs a password.
pub fn open(bytes: Vec<u8>) -> Option<Document> {
    // The file may come from anywhere, and must not end the app.
    let read = AssertUnwindSafe(|| {
        let pdf = Pdf::new(bytes).ok()?;
        let pages = pdf.pages().iter();
        let sizes: Vec<_> = pages.map(|page| page.render_dimensions()).collect();
        Some((Arc::new(pdf), sizes))
    });
    let (pdf, sizes) = catch_unwind(read).ok()??;
    let is_usable = |(width, height): &(f32, f32)| *width >= 1. && *height >= 1.;
    (!sizes.is_empty() && sizes.iter().all(is_usable)).then_some(Document { pdf, sizes })
}

fn draw(pdf: &Pdf, index: usize) -> Option<RenderImage> {
    let draw = AssertUnwindSafe(|| {
        let page = pdf.pages().get(index)?;
        let (width, height) = page.render_dimensions();
        let scale = (ZOOM * SHARPNESS).min(MAX_SIDE / width.max(height));
        let settings = PixmapSettings {
            x_scale: scale,
            y_scale: scale,
            bg_color: WHITE,
        };
        let picture = hayro::render(
            page,
            &RenderCache::new(),
            &InterpreterSettings::default(),
            &RenderSettings::default(),
            &settings,
        );
        let (width, height) = (picture.width().into(), picture.height().into());
        let mut bytes = picture.data_as_u8_slice().to_vec();
        // GPUI wants blue first.
        for pixel in bytes.as_chunks_mut::<4>().0 {
            pixel.swap(0, 2);
        }
        let picture = image::RgbaImage::from_raw(width, height, bytes)?;
        Some(RenderImage::new(vec![image::Frame::new(picture)]))
    });
    catch_unwind(draw).ok()?
}

impl PdfView {
    pub fn new(document: Document) -> Self {
        Self {
            list: ListState::new(document.sizes.len(), ListAlignment::Top, px(400.)),
            document,
            pages: HashMap::new(),
        }
    }

    /// Of the page at the top, from 1, and of all.
    pub fn place(&self) -> (usize, usize) {
        let first = self.list.logical_scroll_top().item_ix + 1;
        (
            first.min(self.document.sizes.len()),
            self.document.sizes.len(),
        )
    }

    #[cfg(all(test, unix))]
    pub fn drawn(&self) -> usize {
        let pages = self.pages.values();
        pages.filter(|page| matches!(page, Page::Drawn(_))).count()
    }

    /// Call before the view goes away.
    pub fn forget(&mut self, cx: &mut gpui::App) {
        for (_, page) in self.pages.drain() {
            if let Page::Drawn(picture) = page {
                cx.drop_image(picture, None);
            }
        }
    }

    fn page(
        &mut self,
        index: usize,
        room: f32,
        shades: &Shades,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        if !self.pages.contains_key(&index) {
            let pdf = self.document.pdf.clone();
            let drawing = cx.background_spawn(async move { draw(&pdf, index) });
            let task = cx.spawn(async move |this, cx| {
                let picture = drawing.await;
                let _ = this.update(cx, |this, cx| {
                    let page = picture.map_or(Page::Failed, |one| Page::Drawn(Arc::new(one)));
                    this.pages.insert(index, page);
                    cx.notify();
                });
            });
            self.pages.insert(index, Page::Drawing { _task: task });
        }
        let (width, height) = self.document.sizes[index];
        let shown = (width * ZOOM).min(room);
        let page = div()
            .debug_selector(move || format!("pdf-page-{index}"))
            .w(px(shown))
            .h(px(shown * height / width))
            .flex()
            .items_center()
            .justify_center()
            .bg(gpui::white())
            .border_1()
            .border_color(shades.border);
        let page = match &self.pages[&index] {
            Page::Drawn(picture) => page.child(img(picture.clone()).size_full()),
            Page::Drawing { .. } => page,
            Page::Failed => page.child(text(12., shades.red, "This page cannot be shown.")),
        };
        div()
            .flex()
            .justify_center()
            .w_full()
            .py(px(8.))
            .child(page)
            .into_any_element()
    }
}

impl Render for PdfView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let top = self.list.logical_scroll_top().item_ix;
        let is_near = |index: &usize| index.abs_diff(top) <= NEAR;
        let far: Vec<_> = self.pages.keys().copied().collect();
        for index in far.into_iter().filter(|index| !is_near(index)) {
            // A task that is dropped stops, or its result is thrown away.
            if let Some(Page::Drawn(picture)) = self.pages.remove(&index) {
                cx.drop_image(picture, None);
            }
        }
        let shades = Shades::new(&terminal_view::appearance(cx).colors);
        // The list cannot be asked while it lays out its pages.
        let room = f32::from(self.list.viewport_bounds().size.width) - 40.;
        let room = if room > 0. { room } else { 800. };
        let pages = cx.processor(move |this, index, _, cx| this.page(index, room, &shades, cx));
        list(self.list.clone(), pages).size_full()
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// Two pages, the first with a black square.
    pub fn sample() -> Vec<u8> {
        let drawing = "0 0 0 rg 0 0 100 100 re f";
        let objects = [
            "<</Type/Catalog/Pages 2 0 R>>".to_owned(),
            "<</Type/Pages/Kids[3 0 R 5 0 R]/Count 2/MediaBox[0 0 200 400]>>".into(),
            "<</Type/Page/Parent 2 0 R/Contents 4 0 R>>".into(),
            format!("<</Length {}>>stream\n{drawing}\nendstream", drawing.len()),
            "<</Type/Page/Parent 2 0 R>>".into(),
        ];
        let mut file = "%PDF-1.4\n".to_owned();
        let mut places = Vec::new();
        for (index, object) in objects.iter().enumerate() {
            places.push(file.len());
            file += &format!("{} 0 obj{object}endobj\n", index + 1);
        }
        let start = file.len();
        file += "xref\n0 6\n0000000000 65535 f \n";
        for place in places {
            file += &format!("{place:010} 00000 n \n");
        }
        file += &format!("trailer<</Size 6/Root 1 0 R>>\nstartxref\n{start}\n%%EOF");
        file.into_bytes()
    }

    #[test]
    fn pages_are_drawn() {
        let Document { pdf, sizes } = open(sample()).unwrap();
        assert_eq!(sizes, [(200., 400.), (200., 400.)]);
        let page = draw(&pdf, 0).unwrap();
        let size = page.size(0);
        assert_eq!((size.width.0, size.height.0), (520, 1040));
        let bytes = page.as_bytes(0).unwrap();
        // The square is at the bottom left.
        assert_eq!(bytes[..4], [255; 4]);
        assert_eq!(bytes[1030 * 520 * 4..][..4], [0, 0, 0, 255]);
        assert!(draw(&pdf, 2).is_none());
    }

    #[test]
    fn broken_files_are_refused() {
        assert!(open(b"%PDF-1.4 nothing".to_vec()).is_none());
        assert!(open(Vec::new()).is_none());
    }
}
