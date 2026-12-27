//! Finds the link at a cell: one the program marked with OSC 8, or a URL in the text.

use crate::search::SearchText;
use alacritty_terminal::term::cell::{Cell, Flags};
use mux_protocol::{Link, TextPoint, TextRange};
use regex::Regex;
use std::sync::LazyLock;

/// In bytes. Longer links are ignored.
pub(crate) const MAX_LEN: usize = 4096;

/// Only what a browser or mail program opens: any program can print a link, and other schemes
/// may start other applications.
static URL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)\b(?:https?://|mailto:)[^\s<>"`{}|\\^\x00-\x1f\x7f]+"#).unwrap()
});

/// `rows` are numbered rows that the terminal wrapped from one line.
pub(crate) fn find(rows: Vec<(u32, Vec<Cell>)>, at: TextPoint) -> Option<Link> {
    let row = &rows.iter().find(|(line, _)| *line == at.line)?.1;
    let marked = row.get(at.col as usize)?.hyperlink();
    if let Some(marked) =
        marked.filter(|link| !crate::osc::is_prompt(link) && !crate::graphics::is_mark(link))
    {
        let uri = marked.uri();
        let whole = URL
            .find(uri)
            .is_some_and(|url| url.range() == (0..uri.len()));
        if !whole || uri.len() > MAX_LEN {
            return None;
        }
        let cells: Vec<_> = rows
            .iter()
            .flat_map(|(line, row)| (0..).zip(row).map(|(col, cell)| (*line, col, cell)))
            .map(|(line, col, cell)| (TextPoint { line, col }, cell))
            .collect();
        let index = cells.iter().position(|(point, _)| *point == at)?;
        let other = |(_, cell): &(TextPoint, &Cell)| cell.hyperlink().as_ref() != Some(&marked);
        let first = cells[..index].iter().rposition(other).map_or(0, |i| i + 1);
        let after = cells[index..].iter().position(other);
        let last = after.map_or(cells.len(), |i| index + i) - 1;
        return Some(Link {
            uri: uri.to_owned(),
            range: TextRange {
                start: cells[first].0,
                end: cells[last].0,
                block: false,
            },
        });
    }
    let mut text = SearchText::default();
    for (line, row) in rows {
        text.push_row(line, row.into_iter());
    }
    URL.find_iter(&text.text).find_map(|found| {
        let uri = trim(found.as_str());
        let range = text.range(found.start(), found.start() + uri.len());
        let here = (range.start..=range.end).contains(&at) && uri.len() <= MAX_LEN;
        here.then(|| Link {
            uri: uri.to_owned(),
            range,
        })
    })
}

/// Leaves out punctuation that belongs to the sentence around the URL.
fn trim(mut url: &str) -> &str {
    while let Some(last) = url.chars().next_back() {
        let count = |c| url.matches(c).count();
        let extra = match last {
            '.' | ',' | ';' | ':' | '!' | '?' | '\'' | '*' => true,
            ')' => count(')') > count('('),
            ']' => count(']') > count('['),
            _ => false,
        };
        if !extra {
            break;
        }
        url = &url[..url.len() - last.len_utf8()];
    }
    url
}

pub(crate) fn wraps(row: &[Cell]) -> bool {
    row.last()
        .is_some_and(|cell| cell.flags.contains(Flags::WRAPLINE))
}
