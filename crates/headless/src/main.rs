//! `null-term` for hosts that show no windows. Knows the same arguments, as far as it goes.

use anyhow::{Context, Result, bail};
use mux_protocol::{MIN_PROTOCOL, PROTOCOL};

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["mux"] => headless::run_mux(),
        ["mux", "--stdio"] => headless::relay_mux(),
        // A mux of another version runs these to have this one go on with its sessions.
        #[cfg(unix)]
        ["mux", "--can-resume"] => mux::handoff::can_resume(std::io::stdin()),
        #[cfg(unix)]
        ["mux", "--resume", state] => {
            // SAFETY: only `mux::handoff` passes this, with a descriptor that it left open.
            unsafe { mux::handoff::resume(state.parse()?, mux::REATTACH_GRACE) }
        }
        ["mcp"] => {
            headless::relay_mcp(std::env::var(ipc::TOKEN_ENV).context("not in a null-term pane"))
        }
        ["cli"] => headless::call_tool(None, None),
        ["cli", "get", file] => headless::get(file),
        ["cli", "put"] => headless::put("."),
        ["cli", "put", folder] => headless::put(folder),
        ["cli", tool] => headless::call_tool(Some(tool), None),
        ["cli", tool, arguments] => headless::call_tool(Some(tool), Some(arguments)),
        ["--self-check"] => {
            println!("{} {MIN_PROTOCOL} {PROTOCOL}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        _ => bail!(
            "this null-term shows no windows; usage: null-term [mux | mux --stdio | mcp | cli [<tool> [<arguments>]] | cli get <file> | cli put [<folder>]]"
        ),
    }
}
