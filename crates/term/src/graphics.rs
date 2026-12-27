//! The kitty graphics protocol: pictures that programs send with the output.
//!
//! shortcut: only data inside the output, without animations, cut-outs and layers. Programs are
//! told so and can fall back. Files stay unread, as a remote program could name any.

use crate::sixel;
use alacritty_terminal::term::cell::Hyperlink;
use base64::{
    Engine as _,
    alphabet::STANDARD,
    engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig},
};
use mux_protocol::{Image, ImageFormat, ImageSlice};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Starts the sequences in what the scanner finds.
pub(crate) const START: &[u8] = b"\x1b_G";
/// In bytes, as sent. Has to fit into a message to the GUI.
const MAX_BYTES: usize = 12 * 1024 * 1024;
/// For all pictures of a terminal. The oldest go first.
const MAX_TOTAL_BYTES: usize = 48 * 1024 * 1024;
/// A whole picture as base64, and what describes it.
pub(crate) const MAX_SEQUENCE: usize = MAX_BYTES / 3 * 4 + 1024;
const MAX_SIDE: u32 = 10_000;
const MAX_PIXELS: u64 = 32 * 1024 * 1024;
const URI: &str = "null-term:image";

const BASE64: GeneralPurpose = GeneralPurpose::new(
    &STANDARD,
    GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
);

#[derive(Default, Serialize, Deserialize)]
pub(crate) struct Graphics {
    /// By a number that is never used again, so that clients can keep what they have.
    images: BTreeMap<u32, Image>,
    /// What the programs call them.
    names: BTreeMap<u32, u32>,
    last: u32,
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
}

/// Where the cursor is, a picture goes.
#[derive(Debug, PartialEq)]
pub(crate) struct Place {
    pub key: u32,
    pub cols: u16,
    pub rows: u16,
    pub keeps_cursor: bool,
}

#[derive(Default)]
pub(crate) struct Outcome {
    pub reply: Option<String>,
    pub place: Option<Place>,
    /// Pictures have to go from the screen.
    pub clears_screen: bool,
    /// Pictures are gone wherever they were.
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
                "x" | "y" | "w" | "h" | "U" | "P" => command.is_unsupported |= number != 0,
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

    pub fn image(&self, key: u32) -> Option<&Image> {
        self.images.get(&key)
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
        if let Some((first, before)) = self.pending.take()
            && command.action.is_none()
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
        if command.action != Some('d') {
            outcome.reply = command.reply(&result);
        }
        outcome
    }

    /// Programs get no answer about these, even if one is broken.
    pub fn sixel(&mut self, data: &[u8], cell_px: (u16, u16)) -> Option<Place> {
        let image = sixel::decode(data).filter(|image| image.data.len() <= MAX_BYTES)?;
        let key = self.add(image);
        self.place(&Command::default(), key, cell_px).ok()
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
                    'i' => {
                        let Some(key) = self.names.remove(&command.id) else {
                            return Ok(());
                        };
                        let image = self.images.remove(&key);
                        // Under another number, it is in none of the places anymore.
                        if let Some(image) = image.filter(|_| kind == 'i') {
                            let key = self.add(image);
                            self.names.insert(command.id, key);
                        }
                        outcome.is_changed = true;
                    }
                    _ => {}
                }
                Ok(())
            }
            _ => Err("EINVAL:not supported"),
        }
    }

    fn add(&mut self, image: Image) -> u32 {
        self.last += 1;
        self.images.insert(self.last, image);
        let mut total: usize = self.images.values().map(|image| image.data.len()).sum();
        while total > MAX_TOTAL_BYTES
            && let Some((_, old)) = self.images.pop_first()
        {
            total -= old.data.len();
        }
        let images = &self.images;
        self.names.retain(|_, key| images.contains_key(key));
        self.last
    }

    fn place(
        &self,
        command: &Command,
        key: u32,
        cell_px: (u16, u16),
    ) -> Result<Place, &'static str> {
        let image = self.images.get(&key).ok_or("ENOENT:no such picture")?;
        let (width, height) = (f64::from(image.width), f64::from(image.height));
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
            keeps_cursor: command.keeps_cursor,
        })
    }
}

/// Marks the first cell of each line a picture covers. As a link, the mark stays with the cell
/// wherever the grid moves it, and goes when something else is written there.
pub(crate) fn mark(place: &Place, row: u16) -> Hyperlink {
    let Place {
        key, cols, rows, ..
    } = place;
    Hyperlink::new(Some(format!("{key}/{row}/{cols}/{rows}")), URI.into())
}

pub(crate) fn is_mark(link: &Hyperlink) -> bool {
    link.uri() == URI
}

/// The part of a picture that starts at a marked cell.
pub(crate) fn slice(link: &Hyperlink, col: u16) -> Option<ImageSlice> {
    if !is_mark(link) {
        return None;
    }
    // Programs can use the same address with anything else.
    let mut parts = link.id().split('/');
    let key = parts.next()?.parse().ok()?;
    let mut count = || parts.next()?.parse::<u16>().ok();
    let (row, cols, rows) = (count()?, count()?, count()?);
    (row < rows && cols > 0).then_some(ImageSlice {
        col,
        key,
        row,
        cols,
        rows,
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
        assert_eq!(graphics.image(place.key).unwrap().data.len(), 2700);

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
            ("a=f,i=1", "EINVAL"),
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
        assert!(outcome.is_changed && graphics.image(first).is_none());
        let second = outcome.place.unwrap().key;

        assert!(run(&mut graphics, "a=d,d=i,i=1", b"").is_changed);
        assert!(graphics.image(second).is_none());
        let third = run(&mut graphics, "a=p,i=1", b"").place.unwrap().key;
        assert_eq!(graphics.image(third).unwrap().data, b"def");
        run(&mut graphics, "a=d,d=I,i=1", b"");
        assert!(graphics.images.is_empty());
    }

    #[test]
    fn marks_tell_the_part_and_nothing_else_does() {
        let place = Place {
            key: 9,
            cols: 4,
            rows: 3,
            keeps_cursor: false,
        };
        let slice_of = |link: &Hyperlink| slice(link, 2).map(|part| (part.key, part.row));
        assert_eq!(slice_of(&mark(&place, 1)), Some((9, 1)));
        for id in ["", "9", "9/3/4/3", "9/0/0/3", "x/0/4/3"] {
            assert_eq!(slice_of(&Hyperlink::new(Some(id), URI.into())), None);
        }
    }
}
