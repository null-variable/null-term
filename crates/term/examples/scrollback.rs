//! Memory of terminals with a full scrollback, before and after packing each one:
//! `scrollback <columns> <characters per line> <terminals>`. Needs `ps`, and `footprint` on macOS,
//! where the resident size still counts pages that were freed.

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
    let mut args = std::env::args().skip(1).map(|arg| arg.parse().unwrap());
    let (Some(cols), Some(length), Some(count)) = (args.next(), args.next(), args.next()) else {
        panic!("expected the columns, the characters per line and the number of terminals");
    };
    println!("start: {}", memory());
    let line = "x".repeat(length as usize) + "\r\n";
    let mut terminals = Vec::new();
    for _ in 0..count {
        let mut term = Terminal::new(GridSize {
            cols,
            rows: 24,
            cell_px: (8, 16),
        });
        for _ in 0..12_000 {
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
    println!("unpacked in {:?}: {}", start.elapsed(), memory());
}
