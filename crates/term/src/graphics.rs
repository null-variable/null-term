//! The kitty graphics protocol: pictures that programs send with the output.
//!
//! shortcut: only data inside the output, without places that follow text or other pictures. Programs
//! are told so and can fall back. Files stay unread, as a remote program could name any.

use crate::sixel;
use alacritty_terminal::term::cell::Hyperlink;
use base64::{
    Engine as _,
    alphabet::STANDARD,
    engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig},
};
use flate2::{Compression, write::ZlibEncoder};
use mux_protocol::{
    Background, Image, ImageFormat, ImageSlice, Picture, PictureStep, Play, Playback,
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, io::Write as _};

/// Starts the sequences in what the scanner finds.
pub(crate) const START: &[u8] = b"\x1b_G";
/// For a picture with all its frames, as sent. Has to fit into a message to the GUI.
const MAX_BYTES: usize = 12 * 1024 * 1024;
/// For all pictures of a terminal. The oldest go first.
const MAX_TOTAL_BYTES: usize = 48 * 1024 * 1024;
/// A whole picture as base64, and what describes it.
pub(crate) const MAX_SEQUENCE: usize = MAX_BYTES / 3 * 4 + 1024;
const MAX_SIDE: u32 = 10_000;
const MAX_PIXELS: u64 = 32 * 1024 * 1024;
/// For all frames of a picture, as the GUI has to keep them unpacked.
const MAX_ANIMATED_PIXELS: u64 = 64 * 1024 * 1024;
/// shortcut: changes to a frame add up as well, so a program cannot change one forever.
const MAX_STEPS: usize = 10_000;
/// In milliseconds, as the protocol says.
const DEFAULT_GAP: u32 = 40;
const URI: &str = "null-term:image";
/// For pictures that start in the same cell.
const MAX_LAYERS: usize = 8;

const BASE64: GeneralPurpose = GeneralPurpose::new(
    &STANDARD,
    GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
);

#[derive(Default, Serialize, Deserialize)]
pub(crate) struct Graphics {
    /// By a number that is never used again, so that clients can keep what they have.
    images: BTreeMap<u32, Picture>,
    /// What the programs call them.
    names: BTreeMap<u32, u32>,
    /// The names of those that programs only gave a number, by the number.
    numbers: BTreeMap<u32, u32>,
    last: u32,
    /// Whether sixel pictures go to the top of the screen and leave the cursor alone (DECSDM).
    pub sixel_at_top: bool,
    /// Waits for the rest of its data.
    pending: Option<(Command, Vec<u8>)>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct Command {
    action: Option<char>,
    delete: Option<char>,
    format: Option<u32>,
    medium: Option<char>,
    is_compressed: bool,
    size: (u32, u32),
    id: u32,
    number: u32,
    placement: u32,
    cells: (u32, u32),
    keeps_cursor: bool,
    has_more: bool,
    quiet: u32,
    is_unsupported: bool,
    at: (u32, u32),
    area: (u32, u32),
    /// Another place, or how to draw a frame.
    other: (u32, u32),
    /// How long to show a frame, or the layer of a picture.
    gap: i32,
}

/// Where the cursor is, a picture goes.
#[derive(Debug, PartialEq)]
pub(crate) struct Place {
    pub key: u32,
    pub cols: u16,
    pub rows: u16,
    /// As in `ImageSlice`.
    pub area: [u32; 4],
    pub layer: i32,
    pub keeps_cursor: bool,
    /// Whether the text goes that was there.
    pub clears: bool,
}

#[derive(Default)]
pub(crate) struct Outcome {
    pub reply: Option<String>,
    pub place: Option<Place>,
    /// Pictures have to go from the screen.
    pub clears_screen: bool,
    /// Pictures are gone or look different wherever they were.
    pub is_changed: bool,
}

impl Command {
    fn parse(text: &[u8]) -> Self {
        let mut command = Self::default();
        for pair in String::from_utf8_lossy(text).split(',') {
            let Some((key, value)) = pair.split_once('=') else {
                continue;
            };
            let number = value.parse().unwrap_or(0);
            let letter = value.chars().next();
            match key {
                "a" => command.action = letter,
                "d" => command.delete = letter,
                "f" => command.format = Some(number),
                "t" => command.medium = letter,
                "o" => command.is_compressed = value == "z",
                "s" => command.size.0 = number,
                "v" => command.size.1 = number,
                "i" => command.id = number,
                "I" => command.number = number,
                "p" => command.placement = number,
                "c" => command.cells.0 = number,
                "r" => command.cells.1 = number,
                "C" => command.keeps_cursor = number == 1,
                "m" => command.has_more = number == 1,
                "q" => command.quiet = number,
                "x" => command.at.0 = number,
                "y" => command.at.1 = number,
                "w" => command.area.0 = number,
                "h" => command.area.1 = number,
                "X" => command.other.0 = number,
                "Y" => command.other.1 = number,
                "z" => command.gap = value.parse().unwrap_or(0),
                "U" | "P" => command.is_unsupported |= number != 0,
                _ => {}
            }
        }
        command
    }

    fn reply(&self, result: &Result<(), &str>) -> Option<String> {
        let is_wanted = match result {
            Ok(()) => self.quiet == 0,
            Err(_) => self.quiet < 2,
        };
        if !is_wanted || self.id == 0 && self.number == 0 {
            return None;
        }
        let mut names = Vec::new();
        for (key, value) in [("i", self.id), ("I", self.number), ("p", self.placement)] {
            if value != 0 {
                names.push(format!("{key}={value}"));
            }
        }
        let text = result.err().unwrap_or("OK");
        Some(format!("\x1b_G{};{text}\x1b\\", names.join(",")))
    }

    fn image(&self, data: &[u8]) -> Result<Image, &'static str> {
        let data = BASE64
            .decode(data)
            .map_err(|_| "EINVAL:the data is not base64")?;
        let (format, size) = match self.format.unwrap_or(32) {
            100 => (ImageFormat::Png, png_size(&data).ok_or("EBADPNG:no PNG")?),
            24 => (ImageFormat::Rgb, self.size),
            32 => (ImageFormat::Rgba, self.size),
            _ => return Err("EINVAL:unknown format"),
        };
        let (width, height) = size;
        if ![width, height]
            .iter()
            .all(|side| (1..=MAX_SIDE).contains(side))
        {
            return Err("EINVAL:bad size");
        }
        if u64::from(width) * u64::from(height) > MAX_PIXELS {
            return Err("EFBIG:the picture is too large");
        }
        let bytes = match format {
            ImageFormat::Png => None,
            ImageFormat::Rgb => Some(3),
            ImageFormat::Rgba => Some(4),
        };
        let is_whole = |bytes| data.len() as u64 == u64::from(width) * u64::from(height) * bytes;
        if !self.is_compressed && !bytes.is_none_or(is_whole) {
            return Err("ENODATA:the data does not have this size");
        }
        Ok(Image {
            format,
            // PNG has its own compression, and the outer one is not worth supporting.
            is_compressed: self.is_compressed && format != ImageFormat::Png,
            width,
            height,
            data,
        })
    }
}

/// From the header, which always comes first.
fn png_size(data: &[u8]) -> Option<(u32, u32)> {
    let rest = data.strip_prefix(b"\x89PNG\r\n\x1a\n")?;
    let side = |at: usize| Some(u32::from_be_bytes(rest.get(at..at + 4)?.try_into().ok()?));
    (rest.get(4..8)? == b"IHDR").then_some((side(8)?, side(12)?))
}

impl Graphics {
    /// The rest of an unfinished picture will not come.
    pub fn give_up(&mut self) {
        self.pending = None;
    }

    pub fn version(&self, key: u32) -> Option<u32> {
        Some(self.images.get(&key)?.version)
    }

    pub fn picture(&self, key: u32, since: u32) -> Option<Picture> {
        let picture = self.images.get(&key)?;
        Some(Picture {
            steps: picture.steps.iter().skip(since as usize).cloned().collect(),
            playback: picture.playback.clone(),
            ..*picture
        })
    }

    /// `sequence` starts after `START`.
    pub fn run(&mut self, sequence: &[u8], cell_px: (u16, u16)) -> Outcome {
        let split = sequence.iter().position(|byte| *byte == b';');
        let (control, data) = match split {
            Some(at) => (&sequence[..at], &sequence[at + 1..]),
            None => (sequence, &[][..]),
        };
        let mut command = Command::parse(control);
        let mut all = Vec::new();
        // Only the first part has an action. Another one gives up on an unfinished picture.
        // Only frames repeat it.
        if let Some((first, before)) = self.pending.take()
            && (command.action.is_none()
                || (command.action, first.action) == (Some('f'), Some('f')))
        {
            let has_more = command.has_more;
            command = Command { has_more, ..first };
            all = before;
        }
        if all.len() + data.len() > MAX_BYTES / 3 * 4 {
            // The rest arrives as pictures without a size, which are refused in silence.
            return Outcome {
                reply: command.reply(&Err("EFBIG:the picture is too large")),
                ..Outcome::default()
            };
        }
        all.extend_from_slice(data);
        if command.has_more {
            self.pending = Some((command, all));
            return Outcome::default();
        }
        let mut outcome = Outcome::default();
        let result = self.finish(&mut command, &all, cell_px, &mut outcome);
        // Programs do not wait for an answer about how to play.
        if command.action != Some('d') && (command.action != Some('a') || result.is_err()) {
            outcome.reply = command.reply(&result);
        }
        outcome
    }

    /// Programs get no answer about these, even if one is broken.
    pub fn sixel(&mut self, sequence: &[u8], cell_px: (u16, u16)) -> Option<Place> {
        let image = sixel::decode(sequence).filter(|image| image.data.len() <= MAX_BYTES)?;
        let key = self.add(image);
        let place = self.place(&Command::default(), key, cell_px).ok()?;
        Some(Place {
            // Text that comes later replaces the picture.
            layer: -1,
            keeps_cursor: self.sixel_at_top,
            clears: !sixel::keeps_background(sequence),
            ..place
        })
    }

    fn finish(
        &mut self,
        command: &mut Command,
        data: &[u8],
        cell_px: (u16, u16),
        outcome: &mut Outcome,
    ) -> Result<(), &'static str> {
        let action = command.action.unwrap_or('t');
        if command.is_unsupported && matches!(action, 'T' | 'p') {
            return Err("EINVAL:not supported");
        }
        if command.id == 0 && !matches!(action, 't' | 'T' | 'q') {
            command.id = self.numbers.get(&command.number).copied().unwrap_or(0);
        }
        match action {
            't' | 'T' | 'q' => {
                if !matches!(command.medium, None | Some('d')) {
                    return Err("EINVAL:only direct data is supported");
                }
                let image = command.image(data)?;
                if action == 'q' {
                    return Ok(());
                }
                if command.id == 0 && command.number != 0 {
                    // Far from what programs count themselves.
                    command.id = 0x8000_0000 | (self.last + 1);
                    // Those of pictures that are gone lead nowhere.
                    let names = &self.names;
                    self.numbers.retain(|_, name| names.contains_key(name));
                    self.numbers.insert(command.number, command.id);
                }
                let key = self.add(image);
                if command.id != 0
                    && let Some(old) = self.names.insert(command.id, key)
                {
                    self.images.remove(&old);
                    outcome.is_changed = true;
                }
                if action == 'T' {
                    outcome.place = Some(self.place(command, key, cell_px)?);
                }
                Ok(())
            }
            'p' => {
                let key = self.names.get(&command.id).copied();
                let key = key.filter(|key| self.images.contains_key(key));
                let key = key.ok_or("ENOENT:no such picture")?;
                outcome.place = Some(self.place(command, key, cell_px)?);
                Ok(())
            }
            'd' => {
                let kind = command.delete.unwrap_or('a');
                match kind.to_ascii_lowercase() {
                    // shortcut: the data stays until newer pictures need the room.
                    'a' => outcome.clears_screen = true,
                    'i' | 'n' => {
                        let Some(key) = self.names.remove(&command.id) else {
                            return Ok(());
                        };
                        let image = self.images.remove(&key);
                        // Under another number, it is in none of the places anymore.
                        if let Some(image) = image.filter(|_| kind.is_ascii_lowercase()) {
                            let key = self.keep(image);
                            self.names.insert(command.id, key);
                        }
                        outcome.is_changed = true;
                    }
                    _ => {}
                }
                Ok(())
            }
            'f' | 'a' | 'c' => {
                let key = self.names.get(&command.id).copied();
                let picture = key.and_then(|key| self.images.get_mut(&key));
                let (Some(key), Some(picture)) = (key, picture) else {
                    return Err("ENOENT:no such picture");
                };
                match action {
                    'f' => add_frame(picture, command, data)?,
                    'a' => control(picture, command)?,
                    _ => copy(picture, command)?,
                }
                picture.version += 1;
                outcome.is_changed = true;
                self.make_room(key);
                Ok(())
            }
            _ => Err("EINVAL:not supported"),
        }
    }

    fn add(&mut self, image: Image) -> u32 {
        self.keep(Picture {
            version: 0,
            width: image.width,
            height: image.height,
            steps: vec![PictureStep::Draw {
                frame: 0,
                background: Background::Color([0; 4]),
                at: (0, 0),
                image,
                blends: false,
            }],
            playback: Playback {
                gaps: vec![0],
                ..Playback::default()
            },
        })
    }

    fn keep(&mut self, picture: Picture) -> u32 {
        self.last += 1;
        self.images.insert(self.last, picture);
        self.make_room(self.last);
        self.last
    }

    /// Forgets the oldest pictures if there are too many, but not `newest`.
    fn make_room(&mut self, newest: u32) {
        let mut total: usize = self.images.values().map(bytes).sum();
        while total > MAX_TOTAL_BYTES
            && let Some(oldest) = self.images.keys().copied().find(|key| *key != newest)
            && let Some(old) = self.images.remove(&oldest)
        {
            total -= bytes(&old);
        }
        let images = &self.images;
        self.names.retain(|_, key| images.contains_key(key));
    }

    fn place(
        &self,
        command: &Command,
        key: u32,
        cell_px: (u16, u16),
    ) -> Result<Place, &'static str> {
        let image = self.images.get(&key).ok_or("ENOENT:no such picture")?;
        // As much of the area as there is.
        let within = |at: u32, size: u32, side: u32| {
            let rest = side.checked_sub(at).filter(|rest| *rest > 0)?;
            Some(if size == 0 { rest } else { size.min(rest) })
        };
        let (at, area) = (command.at, command.area);
        let area = within(at.0, area.0, image.width).zip(within(at.1, area.1, image.height));
        let area = area.ok_or("EINVAL:the area is outside the picture")?;
        let (width, height) = (f64::from(area.0), f64::from(area.1));
        let cell = (f64::from(cell_px.0.max(1)), f64::from(cell_px.1.max(1)));
        let (cols, rows) = match command.cells {
            (0, 0) => (width / cell.0, height / cell.1),
            (cols, 0) => {
                let cols = f64::from(cols);
                (cols, cols * cell.0 * height / width / cell.1)
            }
            (0, rows) => {
                let rows = f64::from(rows);
                (rows * cell.1 * width / height / cell.0, rows)
            }
            (cols, rows) => (cols.into(), rows.into()),
        };
        let count = |cells: f64| cells.ceil().clamp(1., 1000.) as u16;
        Ok(Place {
            key,
            cols: count(cols),
            rows: count(rows),
            area: [at.0, at.1, area.0, area.1],
            layer: command.gap,
            keeps_cursor: command.keeps_cursor,
            clears: false,
        })
    }
}

fn bytes(picture: &Picture) -> usize {
    let steps = picture.steps.iter().map(|step| match step {
        PictureStep::Draw { image, .. } => image.data.len(),
        PictureStep::Copy { .. } => 0,
    });
    steps.sum()
}

/// Programs count from 1.
fn frame(picture: &Picture, number: u32) -> Result<u32, &'static str> {
    let is_there = (1..=picture.playback.gaps.len()).contains(&(number as usize));
    is_there.then(|| number - 1).ok_or("ENOENT:no such frame")
}

/// Whether an area lies inside the picture.
fn holds(picture: &Picture, at: (u32, u32), size: (u32, u32)) -> bool {
    let fits = |at: u32, size, side| at.checked_add(size).is_some_and(|end| end <= side);
    fits(at.0, size.0, picture.width) && fits(at.1, size.1, picture.height)
}

fn add_frame(picture: &mut Picture, command: &Command, data: &[u8]) -> Result<(), &'static str> {
    if !matches!(command.medium, None | Some('d')) {
        return Err("EINVAL:only direct data is supported");
    }
    let mut image = command.image(data)?;
    if !holds(picture, command.at, (image.width, image.height)) {
        return Err("EINVAL:the frame is larger than the picture");
    }
    let count = picture.playback.gaps.len() as u32;
    let changed = frame(picture, command.cells.1).ok();
    let background = match command.cells.0 {
        0 => Background::Color(command.other.1.to_be_bytes()),
        _ if changed.is_some() => Background::Color([0; 4]),
        number => Background::Frame(frame(picture, number)?),
    };
    if !image.is_compressed && image.format != ImageFormat::Png {
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
        let packed = encoder
            .write_all(&image.data)
            .and_then(|()| encoder.finish());
        image.data = packed.map_err(|_| "EIO:the frame could not be packed")?;
        image.is_compressed = true;
    }
    let frames = u64::from(count) + u64::from(changed.is_none());
    let pixels = u64::from(picture.width) * u64::from(picture.height) * frames;
    if picture.steps.len() >= MAX_STEPS
        || bytes(picture) + image.data.len() > MAX_BYTES
        || changed.is_none() && pixels > MAX_ANIMATED_PIXELS
    {
        return Err("ENOSPC:the animation is too large");
    }
    picture.steps.push(PictureStep::Draw {
        frame: changed.unwrap_or(count),
        background,
        at: command.at,
        image,
        blends: command.other.0 != 1,
    });
    let gaps = &mut picture.playback.gaps;
    if changed.is_none() {
        gaps.push(DEFAULT_GAP);
    }
    if command.gap != 0 {
        gaps[changed.unwrap_or(count) as usize] = command.gap.max(0) as u32;
    }
    Ok(())
}

fn control(picture: &mut Picture, command: &Command) -> Result<(), &'static str> {
    let (current, timed) = command.cells;
    let current = (current != 0)
        .then(|| frame(picture, current))
        .transpose()?;
    let timed = (timed != 0).then(|| frame(picture, timed)).transpose()?;
    let playback = &mut picture.playback;
    if let Some(timed) = timed.filter(|_| command.gap != 0) {
        playback.gaps[timed as usize] = command.gap.max(0) as u32;
    }
    if let Some(current) = current {
        playback.current = current;
        playback.jumps = playback.jumps.wrapping_add(1);
    }
    match command.size.0 {
        1 => playback.play = Play::Stopped,
        2 => playback.play = Play::Loading,
        3 => playback.play = Play::Looping,
        _ => {}
    }
    // 1 is without an end, and others are one more than the times.
    if let Some(times) = command.size.1.checked_sub(1) {
        playback.times = times;
    }
    Ok(())
}

fn copy(picture: &mut Picture, command: &Command) -> Result<(), &'static str> {
    let (to, from) = command.cells;
    let (from, to) = (frame(picture, from)?, frame(picture, to)?);
    let side = |chosen, whole| if chosen == 0 { whole } else { chosen };
    let size = (
        side(command.area.0, picture.width),
        side(command.area.1, picture.height),
    );
    let (from_at, to_at) = (command.other, command.at);
    if !holds(picture, from_at, size) || !holds(picture, to_at, size) {
        return Err("EINVAL:the area is not inside the picture");
    }
    let is_apart = from_at.0.abs_diff(to_at.0) >= size.0 || from_at.1.abs_diff(to_at.1) >= size.1;
    if from == to && !is_apart {
        return Err("EINVAL:the areas overlap");
    }
    if picture.steps.len() >= MAX_STEPS {
        return Err("ENOSPC:the animation is too large");
    }
    picture.steps.push(PictureStep::Copy {
        from,
        from_at,
        to,
        to_at,
        size,
        blends: !command.keeps_cursor,
    });
    Ok(())
}

/// Marks the first cell of each line a picture covers. As a link, the mark stays with the cell
/// wherever the grid moves it, and goes when something else is written there.
///
/// Pictures in other layers that already start in the cell stay there.
/// shortcut: a new one replaces the old one of the same layer, even where it is see-through.
pub(crate) fn mark(place: &Place, row: u16, before: Option<&Hyperlink>) -> Hyperlink {
    let Place {
        key, cols, rows, ..
    } = place;
    let ([x, y, width, height], layer) = (place.area, place.layer);
    let mut marks = vec![format!(
        "{key}/{row}/{cols}/{rows}/{x}/{y}/{width}/{height}/{layer}"
    )];
    let old = before.filter(|link| is_mark(link));
    let old = old.into_iter().flat_map(|link| link.id().split(' '));
    let others = old.filter(|mark| slice(mark, 0).is_some_and(|slice| slice.layer != layer));
    marks.extend(others.take(MAX_LAYERS - 1).map(str::to_owned));
    Hyperlink::new(Some(marks.join(" ")), URI.into())
}

pub(crate) fn is_mark(link: &Hyperlink) -> bool {
    link.uri() == URI
}

/// The parts of pictures that start at a marked cell. They do not know the version.
pub(crate) fn slices(link: &Hyperlink, col: u16) -> Vec<ImageSlice> {
    if !is_mark(link) {
        return Vec::new();
    }
    let marks = link.id().split(' ').take(MAX_LAYERS);
    marks.filter_map(|mark| slice(mark, col)).collect()
}

/// Programs can use the same address with anything else.
fn slice(mark: &str, col: u16) -> Option<ImageSlice> {
    let mut parts = mark.split('/');
    let key = parts.next()?.parse().ok()?;
    let mut count = || parts.next()?.parse::<u16>().ok();
    let (row, cols, rows) = (count()?, count()?, count()?);
    let mut pixels = || parts.next()?.parse::<u32>().ok();
    let area = [pixels()?, pixels()?, pixels()?, pixels()?];
    let layer = parts.next()?.parse().ok()?;
    let is_there = row < rows && cols > 0 && area[2] > 0 && area[3] > 0;
    is_there.then_some(ImageSlice {
        col,
        key,
        version: 0,
        row,
        cols,
        rows,
        area,
        layer,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const CELL: (u16, u16) = (10, 20);

    fn run(graphics: &mut Graphics, control: &str, data: &[u8]) -> Outcome {
        let data = BASE64.encode(data);
        graphics.run(format!("{control};{data}").as_bytes(), CELL)
    }

    fn image(graphics: &Graphics, key: u32) -> Option<&Image> {
        match graphics.images.get(&key)?.steps.first()? {
            PictureStep::Draw { image, .. } => Some(image),
            PictureStep::Copy { .. } => None,
        }
    }

    #[test]
    fn animations_get_frames_and_play() {
        let mut graphics = Graphics::default();
        // By its number only, as some programs do.
        let outcome = run(&mut graphics, "a=T,f=24,s=2,v=1,I=7", b"abcdef");
        let key = outcome.place.unwrap().key;
        let error = |outcome: Outcome| {
            let reply = outcome.reply.unwrap();
            reply
                .split_once(';')
                .unwrap()
                .1
                .split(':')
                .next()
                .unwrap()
                .to_owned()
        };

        // Each part of a frame says that it is one.
        let data = BASE64.encode(b"abcdef");
        let (first, rest) = data.split_at(4);
        let first = format!("a=f,f=24,s=2,v=1,I=7,z=100,m=1;{first}");
        assert!(graphics.run(first.as_bytes(), CELL).reply.is_none());
        let outcome = graphics.run(format!("a=f,m=0;{rest}").as_bytes(), CELL);
        assert!(outcome.is_changed && outcome.reply.unwrap().contains("OK"));
        // One pixel on what the second frame shows.
        run(&mut graphics, "a=f,f=24,s=1,v=1,x=1,c=2,X=1,I=7", b"abc");
        // The second frame changes, and does not show anymore.
        run(&mut graphics, "a=f,f=24,s=1,v=1,r=2,z=-1,I=7", b"abc");
        let picture = graphics.picture(key, 2).unwrap();
        assert_eq!((picture.version, picture.steps.len()), (3, 2));
        assert_eq!(picture.playback.gaps, [0, 0, DEFAULT_GAP]);
        let drawn = |step: &PictureStep| match step {
            PictureStep::Draw {
                frame,
                background,
                at,
                blends,
                ..
            } => (*frame, *background, *at, *blends),
            step => panic!("{step:?}"),
        };
        let third = (2, Background::Frame(1), (1, 0), false);
        assert_eq!(drawn(&picture.steps[0]), third);
        let second = (1, Background::Color([0; 4]), (0, 0), true);
        assert_eq!(drawn(&picture.steps[1]), second);

        let outcome = run(&mut graphics, "a=a,I=7,s=3,v=3,r=1,z=50,c=2", b"");
        assert!(outcome.is_changed && outcome.reply.is_none());
        let expected = Playback {
            gaps: vec![50, 0, DEFAULT_GAP],
            play: Play::Looping,
            times: 2,
            current: 1,
            jumps: 1,
        };
        assert_eq!(graphics.picture(key, 0).unwrap().playback, expected);

        run(&mut graphics, "a=c,I=7,r=1,c=3,w=1,h=1,X=1,C=1", b"");
        let copied = PictureStep::Copy {
            from: 0,
            from_at: (1, 0),
            to: 2,
            to_at: (0, 0),
            size: (1, 1),
            blends: false,
        };
        assert_eq!(graphics.picture(key, 4).unwrap().steps, [copied]);
        for (control, expected) in [
            ("a=c,I=7,r=1,c=4", "ENOENT"),
            ("a=c,I=7,r=1,c=1", "EINVAL"),
            ("a=c,I=7,r=1,c=2,x=1", "EINVAL"),
            ("a=a,I=7,c=4", "ENOENT"),
            ("a=f,I=7,f=24,s=1,v=1,x=2", "EINVAL"),
            ("a=f,I=7,f=24,s=1,v=1,x=4294967295", "EINVAL"),
            ("a=f,I=7,f=24,s=1,v=1,c=9", "ENOENT"),
        ] {
            assert_eq!(
                error(run(&mut graphics, control, b"abc")),
                expected,
                "{control}"
            );
        }
        assert_eq!(graphics.picture(key, 0).unwrap().version, 5);

        assert!(run(&mut graphics, "a=d,d=N,I=7", b"").is_changed);
        assert!(graphics.images.is_empty());
    }

    #[test]
    fn animations_have_a_limit() {
        let mut graphics = Graphics::default();
        // Packed, so that nobody has looked at the data.
        run(&mut graphics, "a=t,o=z,f=24,s=8000,v=4000,i=1", b"abc");
        let mut add = || {
            run(&mut graphics, "a=f,f=24,s=1,v=1,i=1", b"abc")
                .reply
                .unwrap()
        };
        assert!(add().contains("OK"));
        assert!(add().contains("ENOSPC"));
    }

    #[test]
    fn pictures_arrive_in_parts() {
        let mut graphics = Graphics::default();
        let data = BASE64.encode([7; 30 * 30 * 3]);
        let (first, rest) = data.split_at(400);
        let first = format!("a=T,f=24,s=30,v=30,i=5,m=1;{first}");
        assert!(graphics.run(first.as_bytes(), CELL).place.is_none());
        let outcome = graphics.run(format!("m=0;{rest}").as_bytes(), CELL);
        assert_eq!(outcome.reply.as_deref(), Some("\x1b_Gi=5;OK\x1b\\"));
        let place = outcome.place.unwrap();
        assert_eq!((place.cols, place.rows), (3, 2));
        assert_eq!(image(&graphics, place.key).unwrap().data.len(), 2700);

        // Only the width is given.
        let place = graphics.run(b"a=p,i=5,c=8,q=1", CELL).place.unwrap();
        assert_eq!((place.cols, place.rows), (8, 4));
    }

    #[test]
    fn programs_learn_what_does_not_work() {
        let mut graphics = Graphics::default();
        for (control, error) in [
            ("a=T,f=24,s=2,v=2,i=1", "ENODATA"),
            ("a=t,f=32,i=1", "EINVAL"),
            ("a=t,f=100,i=1", "EBADPNG"),
            ("a=t,t=f,i=1", "EINVAL"),
            ("a=p,i=1", "ENOENT"),
            ("a=f,i=1", "ENOENT"),
            ("a=a,i=1,s=3", "ENOENT"),
            ("a=x,i=1", "EINVAL"),
        ] {
            let reply = run(&mut graphics, control, b"abc").reply.unwrap();
            assert!(reply.starts_with(&format!("\x1b_Gi=1;{error}:")), "{reply}");
            let quiet = format!("{control},q=2");
            assert_eq!(run(&mut graphics, &quiet, b"abc").reply, None);
        }
        // Without a name, there is no way to tell what an answer is about.
        assert_eq!(run(&mut graphics, "a=T,f=24,s=2,v=2", b"abc").reply, None);
        let outcome = run(&mut graphics, "a=q,f=24,s=1,v=1,i=3", b"abc");
        assert_eq!(outcome.reply.as_deref(), Some("\x1b_Gi=3;OK\x1b\\"));
        assert!(graphics.images.is_empty());
    }

    #[test]
    fn deleted_and_replaced_pictures_leave_their_places() {
        let mut graphics = Graphics::default();
        let control = "a=T,f=24,s=1,v=1,i=1";
        let first = run(&mut graphics, control, b"abc").place.unwrap().key;
        let outcome = run(&mut graphics, control, b"def");
        assert!(outcome.is_changed && image(&graphics, first).is_none());
        let second = outcome.place.unwrap().key;

        assert!(run(&mut graphics, "a=d,d=i,i=1", b"").is_changed);
        assert!(image(&graphics, second).is_none());
        let third = run(&mut graphics, "a=p,i=1", b"").place.unwrap().key;
        assert_eq!(image(&graphics, third).unwrap().data, b"def");
        run(&mut graphics, "a=d,d=I,i=1", b"");
        assert!(graphics.images.is_empty());
    }

    #[test]
    fn a_part_of_a_picture_can_be_shown() {
        let mut graphics = Graphics::default();
        run(&mut graphics, "a=t,f=24,s=40,v=80,i=1", &[7; 40 * 80 * 3]);
        for (control, cells, area) in [
            ("a=p,i=1", (4, 4), [0, 0, 40, 80]),
            ("a=p,i=1,x=10,y=20,w=20,h=20", (2, 1), [10, 20, 20, 20]),
            // As far as the picture goes.
            ("a=p,i=1,x=30,h=20", (1, 1), [30, 0, 10, 20]),
            ("a=p,i=1,y=60,w=99,h=99", (4, 1), [0, 60, 40, 20]),
            ("a=p,i=1,w=20,h=20,c=8", (8, 4), [0, 0, 20, 20]),
        ] {
            let place = run(&mut graphics, control, b"").place.unwrap();
            assert_eq!(
                ((place.cols, place.rows), place.area),
                (cells, area),
                "{control}"
            );
        }
        for outside in ["a=p,i=1,x=40", "a=p,i=1,y=4294967295,h=2"] {
            let outcome = run(&mut graphics, outside, b"");
            assert!(outcome.place.is_none() && outcome.reply.unwrap().contains("EINVAL"));
        }
    }

    #[test]
    fn marks_tell_the_part_and_nothing_else_does() {
        let place = |key, layer| Place {
            key,
            cols: 4,
            rows: 3,
            area: [1, 2, 30, 40],
            layer,
            keeps_cursor: false,
            clears: false,
        };
        let slices_of = |link: &Hyperlink| {
            let slices = slices(link, 2).into_iter();
            slices
                .map(|part| (part.key, part.row, part.layer))
                .collect::<Vec<_>>()
        };
        let first = mark(&place(9, 0), 1, None);
        assert_eq!(slices_of(&first), [(9, 1, 0)]);
        assert_eq!(slices(&first, 2)[0].area, [1, 2, 30, 40]);
        let both = mark(&place(10, -5), 0, Some(&first));
        assert_eq!(slices_of(&both), [(10, 0, -5), (9, 1, 0)]);
        // The same layer has only one.
        let again = mark(&place(11, 0), 0, Some(&both));
        assert_eq!(slices_of(&again), [(11, 0, 0), (10, 0, -5)]);
        let mut many = again;
        for layer in 1..20 {
            many = mark(&place(12, layer), 0, Some(&many));
        }
        assert_eq!(slices_of(&many).len(), MAX_LAYERS);
        for id in [
            "",
            "9",
            "9/0/4/3",
            "9/3/4/3/0/0/1/1/0",
            "9/0/0/3/0/0/1/1/0",
            "9/0/4/3/0/0/0/1/0",
            "x/0/4/3/0/0/1/1/0",
        ] {
            assert_eq!(slices_of(&Hyperlink::new(Some(id), URI.into())), [], "{id}");
        }
    }
}
