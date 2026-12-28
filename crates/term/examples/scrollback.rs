//! Memory of terminals with a full scrollback, before and after packing each one:
//! `scrollback <columns> <characters per line> <terminals> [<lines>]`. Needs `ps`, and `footprint` on
//! macOS, where the resident size still counts pages that were freed.

use mux_protocol::{GridSize, ScrollTo};
use std::{process::Command, time::Instant};
use term::Terminal;

fn memory() -> String {
    let pid = std::process::id().to_string();
    let run = |program: &str, args: &[&str]| {
        let output = Command::new(program).args(args).output().ok()?;
        Some(String::from_utf8_lossy(&output.stdout).into_owned())
    };
    let resident = run("ps", &["-o", "rss=", "-p", &pid]).unwrap();
    let footprint = run("footprint", &["-p", &pid]).unwrap_or_default();
    let footprint = footprint
        .lines()
        .find_map(|line| line.split_once("Footprint: "))
        .map_or("unknown", |(_, rest)| rest);
    format!("resident {} KiB, footprint {footprint}", resident.trim())
}

fn main() {
    let mut args = std::env::args()
        .skip(1)
        .map(|arg| arg.parse::<u32>().unwrap());
    let (Some(cols), Some(length), Some(count)) = (args.next(), args.next(), args.next()) else {
        panic!("expected the columns, the characters per line and the number of terminals");
    };
    let lines = args.next().unwrap_or(10_000);
    println!("start: {}", memory());
    let line = "x".repeat(length as usize) + "\r\n";
    let mut terminals = Vec::new();
    for _ in 0..count {
        let mut term = Terminal::new(GridSize {
            cols: cols as u16,
            rows: 24,
            cell_px: (8, 16),
        });
        term.set_scrollback(lines);
        for _ in 0..lines + lines / 5 {
            term.advance(line.as_bytes());
        }
        println!("full: {}", memory());
        let start = Instant::now();
        term.pack();
        let took = start.elapsed();
        println!("packed in {took:?}: {}", memory());
        terminals.push(term);
    }
    let start = Instant::now();
    terminals[0].scroll(ScrollTo::Delta(1));
    println!("scrolled in {:?}: {}", start.elapsed(), memory());
    let start = Instant::now();
    terminals[0].scroll(ScrollTo::Line(0));
    println!("scrolled to the top in {:?}: {}", start.elapsed(), memory());
    for cols in [cols - 1, cols + 1] {
        let start = Instant::now();
        terminals[0].resize(GridSize {
            cols: cols as u16,
            rows: 24,
            cell_px: (8, 16),
        });
        println!("{cols} columns in {:?}: {}", start.elapsed(), memory());
    }
}
