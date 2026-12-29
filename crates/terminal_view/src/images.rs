//! Pictures that programs show between the text.

use crate::TerminalView;
use anyhow::{Context as _, Result, ensure};
use flate2::read::ZlibDecoder;
use futures::channel::oneshot;
use gpui::{Context, RenderImage, Window};
use image::{Frame, Rgba, RgbaImage, imageops};
use mux_protocol::{
    Background, Image, ImageFormat, Picture, PictureStep, Play, Playback, Request, Response,
};
use std::{
    collections::BTreeMap,
    io::Read,
    sync::Arc,
    time::{Duration, Instant},
};

/// An animation that is later than this goes on from where it was, as nobody has seen it.
const MAX_DELAY: Duration = Duration::from_secs(1);

/// A picture in view.
#[derive(Default)]
pub struct Shown {
    /// The version that the rows show.
    wanted: u32,
    version: u32,
    /// How many steps `frames` are made of.
    steps: u32,
    /// On the way. Stays so for those that are broken.
    is_busy: bool,
    frames: Vec<Arc<RenderImage>>,
    playback: Playback,
    player: Player,
}

impl Shown {
    /// `None` if it is not there yet.
    pub fn frame(&self) -> Option<&Arc<RenderImage>> {
        self.frames.get(self.player.frame)
    }
}

#[derive(Default)]
struct Player {
    frame: usize,
    /// When `frame` began to show. `None` while nothing plays.
    since: Option<Instant>,
    /// How often the animation has started over.
    rounds: u32,
    /// Shows the last frame until there is another one.
    is_waiting: bool,
    jumps: u32,
}

impl Player {
    /// Goes to the frame that has to show now. Returns how long until the next one.
    fn advance(&mut self, playback: &Playback, now: Instant) -> Option<Duration> {
        if playback.jumps != self.jumps {
            *self = Self {
                frame: playback.current as usize,
                jumps: playback.jumps,
                ..Self::default()
            };
        }
        if playback.play == Play::Stopped {
            self.since = None;
            self.rounds = 0;
            return None;
        }
        let timed = |(_, gap): &(usize, &u32)| **gap > 0;
        let gaps = || playback.gaps.iter().enumerate().filter(timed);
        let (first, _) = gaps().next()?;
        let mut since = *self.since.get_or_insert(now);
        loop {
            let gap = playback.gaps.get(self.frame).copied().unwrap_or(0);
            let end = since + Duration::from_millis(gap.into());
            if now < end {
                self.since = Some(since);
                return Some(end - now);
            }
            let next = gaps().find(|(index, _)| *index > self.frame);
            self.frame = match next {
                Some((index, _)) => index,
                None if playback.play == Play::Looping
                    && (playback.times == 0 || self.rounds + 1 < playback.times) =>
                {
                    self.rounds = self.rounds.wrapping_add(1);
                    first
                }
                None => {
                    self.is_waiting = true;
                    self.since = Some(since);
                    return None;
                }
            };
            let is_late = std::mem::take(&mut self.is_waiting) || now - end > MAX_DELAY;
            since = if is_late { now } else { end };
        }
    }
}

impl TerminalView {
    /// Gets the pictures that came into view or changed, and forgets those that left it.
    pub(crate) fn update_images(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let shown = self.grid.shown_images();
        let old = self
            .grid
            .images
            .extract_if(|key, _| !shown.contains_key(key));
        for image in old.flat_map(|(_, image)| image.frames).collect::<Vec<_>>() {
            cx.drop_image(image, Some(window));
        }
        for (key, version) in shown {
            self.grid.images.entry(key).or_default().wanted = version;
            self.fetch_image(key, cx);
        }
    }

    fn fetch_image(&mut self, key: u32, cx: &mut Context<Self>) {
        let Some(shown) = self.grid.images.get_mut(&key) else {
            return;
        };
        let is_current = shown.steps > 0 && shown.version >= shown.wanted;
        if shown.is_busy || is_current {
            return;
        }
        shown.is_busy = true;
        let (pane, since) = (self.pane, shown.steps);
        let (reply, response) = oneshot::channel();
        let request = Request::GetImage { pane, key, since };
        self.client.request(request, move |result| {
            let _ = reply.send(result);
        });
        cx.spawn(async move |view, cx| {
            // Without an answer, the program has deleted it, or the pane is gone.
            let Ok(Ok(Response::Image(Some(picture)))) = response.await else {
                return;
            };
            // It may have left the view in the meantime, and even be back.
            let frames = view.update(cx, |view, _| {
                let shown = view.grid.images.get(&key);
                let shown = shown.filter(|shown| shown.steps == since);
                shown.map(|shown| shown.frames.clone())
            });
            let Ok(Some(frames)) = frames else {
                return;
            };
            let (version, playback) = (picture.version, picture.playback.clone());
            let steps = since + picture.steps.len() as u32;
            let made = cx
                .background_executor()
                .spawn(async move { compose(frames, picture) });
            let frames = match made.await {
                Ok(frames) => frames,
                Err(error) => {
                    eprintln!("could not show a picture in pane {pane}: {error:#}");
                    return;
                }
            };
            let _ = view.update(cx, |view, cx| {
                let shown = view.grid.images.get_mut(&key);
                let Some(shown) = shown.filter(|shown| shown.steps == since) else {
                    return;
                };
                let old = std::mem::replace(&mut shown.frames, frames);
                let replaced = old.into_iter().zip(&shown.frames);
                let replaced = replaced.filter(|(old, new)| !Arc::ptr_eq(old, new));
                let replaced: Vec<_> = replaced.map(|(old, _)| old).collect();
                (shown.version, shown.steps) = (version, steps);
                shown.playback = playback;
                shown.is_busy = false;
                for image in replaced {
                    cx.drop_image(image, None);
                }
                view.fetch_image(key, cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Call on every paint. Like with the cursor, each one asks for the next change only.
    pub(crate) fn animate(&mut self, cx: &mut Context<Self>) {
        let now = Instant::now();
        let shown = self.grid.images.values_mut();
        let waits = shown.filter_map(|shown| shown.player.advance(&shown.playback, now));
        self.animation = waits.min().map(|wait| {
            cx.spawn(async move |view, cx| {
                cx.background_executor().timer(wait).await;
                let _ = view.update(cx, |_, cx| cx.notify());
            })
        });
    }

    pub(crate) fn drop_images(&mut self, cx: &mut gpui::App) {
        for image in self.grid.images.drain().flat_map(|(_, image)| image.frames) {
            cx.drop_image(image, None);
        }
    }
}

/// Goes on from `frames`. Those that do not change stay the same.
fn compose(mut frames: Vec<Arc<RenderImage>>, picture: Picture) -> Result<Vec<Arc<RenderImage>>> {
    let (width, height) = (picture.width, picture.height);
    let mut changed = BTreeMap::<u32, RgbaImage>::new();
    let load = |changed: &BTreeMap<u32, RgbaImage>, frame: u32| {
        if let Some(pixels) = changed.get(&frame) {
            return Ok(pixels.clone());
        }
        let bytes = frames.get(frame as usize).and_then(|old| old.as_bytes(0));
        let bytes = bytes.context("a frame is missing")?.to_vec();
        RgbaImage::from_raw(width, height, bytes).context("a frame has another size")
    };
    for step in picture.steps {
        match step {
            PictureStep::Draw {
                frame,
                background,
                at,
                image,
                blends,
            } => {
                let mut pixels = match (load(&changed, frame), background) {
                    (Ok(pixels), _) => pixels,
                    (Err(_), Background::Frame(below)) => load(&changed, below)?,
                    (Err(_), Background::Color([r, g, b, a])) => {
                        RgbaImage::from_pixel(width, height, Rgba([b, g, r, a]))
                    }
                };
                match decode(image) {
                    Ok(image) => draw(&mut pixels, &image, at, blends),
                    Err(error) if frame == 0 => return Err(error),
                    // The others still play.
                    Err(error) => eprintln!("could not draw a frame of a picture: {error:#}"),
                }
                changed.insert(frame, pixels);
            }
            PictureStep::Copy {
                from,
                from_at,
                to,
                to_at,
                size,
                blends,
            } => {
                let from = load(&changed, from)?;
                let part = imageops::crop_imm(&from, from_at.0, from_at.1, size.0, size.1);
                let mut pixels = load(&changed, to)?;
                draw(&mut pixels, &part.to_image(), to_at, blends);
                changed.insert(to, pixels);
            }
        }
    }
    for (frame, pixels) in changed {
        let image = Arc::new(RenderImage::new(vec![Frame::new(pixels)]));
        match frames.get_mut(frame as usize) {
            Some(old) => *old = image,
            None => frames.push(image),
        }
    }
    ensure!(
        frames.len() == picture.playback.gaps.len(),
        "a frame is missing"
    );
    Ok(frames)
}

fn draw(on: &mut RgbaImage, image: &RgbaImage, at: (u32, u32), blends: bool) {
    let (x, y) = (at.0.into(), at.1.into());
    if blends {
        imageops::overlay(on, image, x, y);
    } else {
        imageops::replace(on, image, x, y);
    }
}

/// With blue first, as GPUI wants it.
fn decode(image: Image) -> Result<RgbaImage> {
    let (width, height) = (image.width, image.height);
    let mut data = image.data;
    let channels = match image.format {
        ImageFormat::Png => {
            let picture = image::load_from_memory_with_format(&data, image::ImageFormat::Png)?;
            return Ok(blue_first(picture.into_rgba8()));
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
    Ok(blue_first(picture))
}

fn blue_first(mut picture: RgbaImage) -> RgbaImage {
    for pixel in picture.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    picture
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

    fn draw_step(frame: u32, background: Background, x: u32, pixels: &[u8]) -> PictureStep {
        let width = pixels.len() as u32 / 4;
        PictureStep::Draw {
            frame,
            background,
            at: (x, 0),
            image: Image {
                width,
                ..image(ImageFormat::Rgba, false, pixels)
            },
            blends: true,
        }
    }

    fn picture(steps: Vec<PictureStep>, frames: usize) -> Picture {
        Picture {
            version: 0,
            width: 2,
            height: 1,
            steps,
            playback: Playback {
                gaps: vec![0; frames],
                ..Playback::default()
            },
        }
    }

    #[test]
    fn frames_are_drawn_on_others() {
        let clear = Background::Color([0; 4]);
        let first = draw_step(0, clear, 0, &[1, 2, 3, 255, 4, 5, 6, 255]);
        let second = draw_step(1, Background::Frame(0), 1, &[7, 8, 9, 255]);
        let third = draw_step(2, Background::Color([10, 11, 12, 255]), 0, &[0; 4]);
        let frames = compose(Vec::new(), picture(vec![first, second], 2)).unwrap();
        let bytes = |frame: &Arc<RenderImage>| frame.as_bytes(0).unwrap().to_vec();
        assert_eq!(bytes(&frames[1]), [3, 2, 1, 255, 9, 8, 7, 255]);

        // The rest arrives later.
        let copy = PictureStep::Copy {
            from: 1,
            from_at: (1, 0),
            to: 0,
            to_at: (0, 0),
            size: (1, 1),
            blends: false,
        };
        let later = compose(frames.clone(), picture(vec![third, copy], 3)).unwrap();
        assert_eq!(bytes(&later[0]), [9, 8, 7, 255, 6, 5, 4, 255]);
        assert!(Arc::ptr_eq(&later[1], &frames[1]));
        assert_eq!(bytes(&later[2]), [12, 11, 10, 255, 12, 11, 10, 255]);

        // A broken frame does not take the others away.
        let mut broken = draw_step(3, Background::Frame(1), 0, &[0; 4]);
        if let PictureStep::Draw { image, .. } = &mut broken {
            image.data.pop();
        }
        let all = compose(later, picture(vec![broken], 4)).unwrap();
        assert_eq!(bytes(&all[3]), bytes(&all[1]));
    }

    #[test]
    fn animations_play_as_often_as_wanted() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let wait = |ms| Some(Duration::from_millis(ms));
        let mut playback = Playback {
            // The first and the third do not show.
            gaps: vec![0, 100, 0, 50],
            play: Play::Looping,
            times: 2,
            ..Playback::default()
        };
        let mut player = Player::default();
        let mut step = |playback: &Playback, ms| {
            let wait = player.advance(playback, at(ms));
            (player.frame, wait)
        };
        assert_eq!(step(&playback, 0), (1, wait(100)));
        assert_eq!(step(&playback, 110), (3, wait(40)));
        assert_eq!(step(&playback, 150), (1, wait(100)));
        assert_eq!(step(&playback, 260), (3, wait(40)));
        // The second round was the last.
        assert_eq!(step(&playback, 300), (3, None));
        assert_eq!(step(&playback, 9000), (3, None));

        // The program starts it again, without an end.
        (playback.times, playback.current, playback.jumps) = (0, 1, 1);
        assert_eq!(step(&playback, 9000), (1, wait(100)));
        // Out of view for a long time.
        assert_eq!(step(&playback, 90_000), (3, wait(50)));

        // More frames are on the way.
        playback.play = Play::Loading;
        assert_eq!(step(&playback, 90_060), (3, None));
        playback.gaps.push(70);
        assert_eq!(step(&playback, 90_500), (4, wait(70)));

        playback.play = Play::Stopped;
        assert_eq!(step(&playback, 99_000), (4, None));
        // Without any time to show, nothing plays.
        (playback.play, playback.gaps) = (Play::Looping, vec![0; 5]);
        assert_eq!(step(&playback, 99_000), (4, None));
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
            assert_eq!(decoded.as_raw()[..], [3, 2, 1, 255, 6, 5, 4, 255]);
        }
        // Longer or shorter than the program said.
        assert!(decode(image(ImageFormat::Rgb, true, &packed)).is_err());
        assert!(decode(image(ImageFormat::Rgba, false, &rgba[1..])).is_err());
        assert!(decode(image(ImageFormat::Png, false, &rgba)).is_err());
    }
}
