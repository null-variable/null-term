//! `null-term mux --stdio`, which `ssh` runs on a host to reach the mux there.

use crate::gui::connect_or_start_mux;
use anyhow::Result;
use std::io::{self, Read, Write};

/// Connects stdin and stdout with the mux of this computer, which goes on when they close.
pub fn relay() -> Result<()> {
    let socket = ipc::socket_path()?;
    let stream = connect_or_start_mux(|| ipc::connect(&socket))?;
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let _ = io::copy(&mut io::stdin().lock(), &mut &stream);
            // The other side is gone. Nothing else would end the wait for the mux.
            std::process::exit(0);
        });
        let mut stdout = io::stdout().lock();
        let mut buffer = vec![0; 64 * 1024];
        loop {
            let count = (&stream).read(&mut buffer)?;
            if count == 0 {
                // The other thread still waits for stdin.
                std::process::exit(0);
            }
            stdout.write_all(&buffer[..count])?;
            // It would hold back what follows the last line break.
            stdout.flush()?;
        }
    })
}
