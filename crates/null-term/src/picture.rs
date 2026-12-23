//! Pictures behind the text of panes.

use anyhow::{Context as _, Result, ensure};
use config::Fit;
use futures::future::lazy;
use gpui::{
    App, Asset, Bounds, Global, IntoElement, ObjectFit, ParentElement, Pixels, RenderImage,
    SharedString, Styled, Window, canvas, div, point, px, size,
};
use image::{
    DynamicImage, Frame, ImageDecoder, ImageReader, RgbaImage,
    imageops::{fast_blur, tile},
};
use std::{collections::HashSet, fs, path::PathBuf, sync::Arc};

/// Larger pictures are scaled down to fit.
const MAX_SIZE: (u32, u32) = (7680, 4320);
const MAX_DECODED_BYTES: u64 = 512 * 1024 * 1024;
/// Smaller tiles are repeated up to this size once, so that few of them fill a pane.
const MIN_TILE: u32 = 256;

#[derive(Clone, PartialEq, Eq, Hash)]
struct Picture {
    path: PathBuf,
    /// The bits of an `f32`.
    blur: u32,
    tiled: bool,
}

impl Asset for Picture {
    type Source = Self;
    type Output = Result<Arc<RenderImage>, SharedString>;

    fn load(source: Self, _: &mut App) -> impl Future<Output = Self::Output> + Send + 'static {
        lazy(move |_| {
            let image = source.read().map_err(|error| {
                format!("background image {}: {error:#}", source.path.display())
            })?;
            Ok(Arc::new(RenderImage::new(vec![Frame::new(image)])))
        })
    }
}

impl Picture {
    /// The colors are in the order that GPUI wants: blue, green, red, alpha.
    fn read(&self) -> Result<RgbaImage> {
        // Opening a named pipe could block forever.
        ensure!(fs::metadata(&self.path)?.is_file(), "not a file");
        let reader = ImageReader::open(&self.path)?.with_guessed_format()?;
        let mut decoder = reader.into_decoder()?;
        ensure!(decoder.total_bytes() <= MAX_DECODED_BYTES, "too large");
        let orientation = decoder.orientation()?;
        let mut image = DynamicImage::from_decoder(decoder).context("broken")?;
        image.apply_orientation(orientation);
        if image.width() > MAX_SIZE.0 || image.height() > MAX_SIZE.1 {
            image = image.thumbnail(MAX_SIZE.0, MAX_SIZE.1);
        }
        let mut image = image.into_rgba8();
        let blur = f32::from_bits(self.blur);
        if blur > 0. {
            image = fast_blur(&image, blur);
        }
        if self.tiled {
            let repeated = |length: u32| length * MIN_TILE.div_ceil(length);
            let mut tiles = RgbaImage::new(repeated(image.width()), repeated(image.height()));
            tile(&mut tiles, &image);
            image = tiles;
        }
        for pixel in image.pixels_mut() {
            pixel.0.swap(0, 2);
        }
        Ok(image)
    }
}

#[derive(Default)]
struct Used(HashSet<Picture>);

impl Global for Used {}

/// Frees all pictures. Those still in use are read again.
pub fn forget(cx: &mut App) {
    for picture in std::mem::take(&mut cx.default_global::<Used>().0) {
        if let Some(Ok(image)) = cx.fetch_asset::<Picture>(&picture) {
            cx.drop_image(image, None);
        }
        cx.remove_asset::<Picture>(&picture);
    }
}

/// Nothing without a picture and while it loads, after which the current view renders again.
pub fn behind(
    look: &config::Appearance,
    window: &mut Window,
    cx: &mut App,
) -> Result<Option<impl IntoElement + use<>>, SharedString> {
    let background = &look.background;
    let Some(path) = &background.image else {
        return Ok(None);
    };
    let picture = Picture {
        path: path.clone(),
        blur: background.blur.to_bits(),
        tiled: background.fit == Fit::Tile,
    };
    let loaded = window.use_asset::<Picture>(&picture, cx);
    cx.default_global::<Used>().0.insert(picture);
    let Some(image) = loaded.transpose()? else {
        return Ok(None);
    };
    let fit = background.fit;
    let paint = move |area, _, window: &mut Window, _: &mut App| {
        for place in places(fit, area, &image) {
            if let Err(error) =
                window.paint_image(area, place, Default::default(), image.clone(), 0, false)
            {
                eprintln!("cannot draw the background image: {error:#}");
            }
        }
    };
    let picture = div()
        .absolute()
        .inset_0()
        .opacity(background.opacity * look.window.opacity)
        .child(canvas(|_, _, _| (), paint).size_full());
    Ok(Some(picture))
}

/// Where to draw the image. What is outside of the area gets cut off.
fn places(fit: Fit, area: Bounds<Pixels>, image: &RenderImage) -> Vec<Bounds<Pixels>> {
    let pixels = image.size(0);
    let shown = pixels.map(|length| px(length.0 as f32));
    match fit {
        Fit::Fill => vec![ObjectFit::Cover.get_bounds(area, pixels)],
        Fit::Fit => vec![ObjectFit::Contain.get_bounds(area, pixels)],
        Fit::Center => {
            let center = area.center();
            let start = point(center.x - shown.width / 2., center.y - shown.height / 2.);
            vec![Bounds::new(start, shown)]
        }
        Fit::Tile => {
            let columns = (area.size.width / shown.width).ceil() as u32;
            let rows = (area.size.height / shown.height).ceil() as u32;
            let tiles = (0..rows).flat_map(|row| (0..columns).map(move |column| (column, row)));
            let place = |(column, row)| {
                let offset = size(shown.width * column as f32, shown.height * row as f32);
                Bounds::new(area.origin + point(offset.width, offset.height), shown)
            };
            tiles.map(place).collect()
        }
    }
}

/// Whether the window has drawn a picture that is still in use.
#[cfg(all(test, unix))]
pub fn is_drawn(window: &Window, cx: &mut App) -> bool {
    let used = cx.default_global::<Used>().0.clone();
    used.iter().any(|picture| {
        let image = cx.fetch_asset::<Picture>(picture);
        image.is_some_and(|image| image.is_ok_and(|image| window.has_image_atlas_entry(&image)))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    #[test]
    fn pictures_are_read_within_limits() {
        let dir = std::env::temp_dir().join(format!("nt-pictures-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let read = |name: &str, blur: f32, tiled| {
            let (path, blur) = (dir.join(name), blur.to_bits());
            Picture { path, blur, tiled }.read()
        };
        let color = Rgba([1, 2, 3, 255]);
        let save = |name, width, height| {
            let image = RgbaImage::from_pixel(width, height, color);
            image.save(dir.join(name)).unwrap();
        };
        save("small.png", 3, 300);
        save("wide.png", 15360, 2);

        let small = read("small.png", 0., false).unwrap();
        assert_eq!(small.dimensions(), (3, 300));
        assert_eq!(small.get_pixel(0, 0), &Rgba([3, 2, 1, 255]));
        let blurred = read("small.png", 2., false).unwrap();
        assert_eq!(blurred.dimensions(), (3, 300));
        let tiles = read("small.png", 0., true).unwrap();
        assert_eq!(tiles.dimensions(), (258, 300));
        assert_eq!(tiles.get_pixel(257, 299), &Rgba([3, 2, 1, 255]));
        assert_eq!(read("wide.png", 0., false).unwrap().dimensions(), (7680, 1));

        fs::write(dir.join("text.png"), "text").unwrap();
        for name in ["text.png", "none.png", ""] {
            assert!(read(name, 0., false).is_err(), "{name:?}");
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn pictures_go_where_the_settings_say() {
        let image = RenderImage::new(vec![Frame::new(RgbaImage::new(40, 20))]);
        let bounds = |x: f32, y: f32, width: f32, height: f32| {
            Bounds::new(point(px(x), px(y)), size(px(width), px(height)))
        };
        let area = bounds(10., 10., 100., 100.);
        let places = |fit| places(fit, area, &image);
        assert_eq!(places(Fit::Fill), [bounds(-40., 10., 200., 100.)]);
        assert_eq!(places(Fit::Fit), [bounds(10., 35., 100., 50.)]);
        assert_eq!(places(Fit::Center), [bounds(40., 50., 40., 20.)]);
        let tiles = places(Fit::Tile);
        assert_eq!(tiles.len(), 15);
        assert_eq!(tiles[0], bounds(10., 10., 40., 20.));
        assert_eq!(tiles[14], bounds(90., 90., 40., 20.));
    }
}
