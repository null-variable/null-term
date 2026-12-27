//! Pictures that programs show between the text.

use crate::TerminalView;
use anyhow::{Context as _, Result, ensure};
use flate2::read::ZlibDecoder;
use futures::channel::oneshot;
use gpui::{Context, RenderImage, Window};
use image::{Frame, RgbaImage};
use mux_protocol::{Image, ImageFormat, Request, Response};
use std::{io::Read, sync::Arc};

impl TerminalView {
    /// Gets the pictures that came into view, and forgets those that left it.
    pub(crate) fn update_images(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let shown = self.grid.shown_images();
        let old = self.grid.images.extract_if(|key, _| !shown.contains(key));
        for image in old.filter_map(|(_, image)| image).collect::<Vec<_>>() {
            cx.drop_image(image, Some(window));
        }
        for key in shown {
            if self.grid.images.contains_key(&key) {
                continue;
            }
            self.grid.images.insert(key, None);
            let (reply, response) = oneshot::channel();
            let pane = self.pane;
            let request = Request::GetImage { pane, key };
            self.client.request(request, move |result| {
                let _ = reply.send(result);
            });
            cx.spawn(async move |view, cx| {
                // Without an answer, the program has deleted it, or the pane is gone.
                let Ok(Ok(Response::Image(Some(image)))) = response.await else {
                    return;
                };
                let decoded = cx.background_executor().spawn(async move { decode(image) });
                let decoded = match decoded.await {
                    Ok(decoded) => decoded,
                    Err(error) => {
                        eprintln!("could not show a picture in pane {pane}: {error:#}");
                        return;
                    }
                };
                let _ = view.update(cx, |view, cx| {
                    // It may have left the view in the meantime.
                    if let Some(place @ None) = view.grid.images.get_mut(&key) {
                        *place = Some(decoded);
                        cx.notify();
                    }
                });
            })
            .detach();
        }
    }
}

fn decode(image: Image) -> Result<Arc<RenderImage>> {
    let (width, height) = (image.width, image.height);
    let mut data = image.data;
    let channels = match image.format {
        ImageFormat::Png => {
            let picture = image::load_from_memory_with_format(&data, image::ImageFormat::Png)?;
            return Ok(render(picture.into_rgba8()));
        }
        ImageFormat::Rgb => 3,
        ImageFormat::Rgba => 4,
    };
    let size = u64::from(width) * u64::from(height) * channels;
    if image.is_compressed {
        let mut whole = Vec::new();
        // One more than expected shows that it is too long.
        let mut decoder = ZlibDecoder::new(&data[..]).take(size + 1);
        decoder.read_to_end(&mut whole)?;
        data = whole;
    }
    ensure!(data.len() as u64 == size, "the data does not have its size");
    if channels == 3 {
        let (pixels, _) = data.as_chunks::<3>();
        data = pixels
            .iter()
            .flat_map(|[r, g, b]| [*r, *g, *b, 255])
            .collect();
    }
    let picture = RgbaImage::from_raw(width, height, data).context("bad size")?;
    Ok(render(picture))
}

fn render(mut picture: RgbaImage) -> Arc<RenderImage> {
    // GPUI wants blue first.
    for pixel in picture.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    Arc::new(RenderImage::new(vec![Frame::new(picture)]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compression, write::ZlibEncoder};
    use std::io::{Cursor, Write};

    fn image(format: ImageFormat, is_compressed: bool, data: &[u8]) -> Image {
        Image {
            format,
            is_compressed,
            width: 2,
            height: 1,
            data: data.to_vec(),
        }
    }

    #[test]
    fn all_formats_give_the_same_pixels() {
        let rgba = [1, 2, 3, 255, 4, 5, 6, 255];
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&rgba).unwrap();
        let packed = encoder.finish().unwrap();
        let mut png = Cursor::new(Vec::new());
        let picture = RgbaImage::from_raw(2, 1, rgba.to_vec()).unwrap();
        picture.write_to(&mut png, image::ImageFormat::Png).unwrap();
        for image in [
            image(ImageFormat::Rgba, false, &rgba),
            image(ImageFormat::Rgba, true, &packed),
            image(ImageFormat::Rgb, false, &[1, 2, 3, 4, 5, 6]),
            image(ImageFormat::Png, false, png.get_ref()),
        ] {
            let decoded = decode(image).unwrap();
            assert_eq!(decoded.as_bytes(0).unwrap(), [3, 2, 1, 255, 6, 5, 4, 255]);
        }
        // Longer or shorter than the program said.
        assert!(decode(image(ImageFormat::Rgb, true, &packed)).is_err());
        assert!(decode(image(ImageFormat::Rgba, false, &rgba[1..])).is_err());
        assert!(decode(image(ImageFormat::Png, false, &rgba)).is_err());
    }
}
