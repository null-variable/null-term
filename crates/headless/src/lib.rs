//! What null-term does without a screen: running the mux and leading others to it. The app has all of
//! it too. Hosts that show no windows get a program with nothing else, which can be linked
//! statically.

use anyhow::{Context, Result, bail};
use ipc::Listener;
use serde_json::{Value, json};
use std::{
    io::{self, BufRead, ErrorKind, Read, Write},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const MUX_START_TIMEOUT: Duration = Duration::from_secs(5);

/// Runs the mux of this computer until it ends.
pub fn run_mux() -> Result<()> {
    // Leave the session of the terminal that started the GUI, so closing it does not end the mux.
    // Fails when run directly from a shell, where staying attached is what the user wants.
    #[cfg(unix)]
    let _ = rustix::process::setsid();

    let socket = ipc::socket_path()?;
    match Listener::bind(&socket) {
        Ok(listener) => mux::serve(listener, socket, mux::REATTACH_GRACE),
        // Another GUI started one at the same moment. Both can use it.
        Err(error) if error.kind() == ErrorKind::AddrInUse => {}
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

/// Starts a mux if `connect` finds none.
pub fn connect_or_start_mux<T>(connect: impl Fn() -> io::Result<T>) -> Result<T> {
    match connect() {
        Err(error) if is_absent(&error) => {}
        result => return result.context("could not connect to the mux"),
    }
    let mut mux = start_mux().context("could not start the mux")?;
    let start = Instant::now();
    loop {
        match connect() {
            Err(error) if is_absent(&error) => {
                if let Some(status) = mux.try_wait()?
                    && !status.success()
                {
                    bail!("the mux failed to start: {status}. Run `null-term mux` to see why");
                }
                if start.elapsed() > MUX_START_TIMEOUT {
                    return Err(error).context("the mux did not start in time");
                }
                thread::sleep(Duration::from_millis(5));
            }
            result => return result.context("could not connect to the mux"),
        }
    }
}

fn is_absent(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        ErrorKind::NotFound | ErrorKind::ConnectionRefused
    )
}

/// The running program has to know the argument `mux`.
fn start_mux() -> io::Result<Child> {
    let mut command = Command::new(std::env::current_exe()?);
    command
        .arg("mux")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // Packing the scrollback frees memory that the default allocator mostly keeps: about 12 MiB for
    // each full tab instead of 4 (`bench/panes.py`). It reads this only when a process starts.
    #[cfg(target_os = "macos")]
    command.env(pty::SPACE_EFFICIENT_MALLOC, "1");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command.spawn()
}

/// Connects stdin and stdout with the mux of this computer, which goes on when they close.
pub fn relay_mux() -> Result<()> {
    let socket = ipc::socket_path()?;
    let stream = connect_or_start_mux(|| ipc::connect(&socket))?;
    thread::scope(|scope| {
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

/// Connects the agent on stdin and stdout with the MCP server in the mux. Tells the agent why if
/// there is no token.
pub fn relay_mcp(token: Result<String>) -> Result<()> {
    let opened = token.and_then(|token| {
        ipc::open_mcp(&ipc::socket_path()?, token).context("could not reach null-term")
    });
    let stream = match opened {
        Ok(stream) => stream,
        Err(error) => {
            refuse(&format!("{error:#}"))?;
            return Err(error);
        }
    };
    thread::scope(|scope| {
        scope.spawn(|| {
            let _ = io::copy(&mut io::stdin().lock(), &mut &stream);
            // The agent is gone. Nothing else would end the wait for the mux.
            std::process::exit(0);
        });
        // Every message ends with a line break, at which stdout flushes.
        io::copy(&mut &stream, &mut io::stdout().lock())?;
        // The other thread still waits for the agent.
        std::process::exit(1);
    })
}

/// Answers the first request with why there is no server, for the agent to show.
fn refuse(reason: &str) -> Result<()> {
    let mut line = String::new();
    io::stdin().lock().read_line(&mut line)?;
    if let Some(answer) = refusal(&line, reason) {
        writeln!(io::stdout(), "{answer}")?;
    }
    Ok(())
}

fn refusal(request: &str, reason: &str) -> Option<Value> {
    let request: Value = serde_json::from_str(request).ok()?;
    let id = request.get("id")?;
    Some(json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": -32000, "message": reason },
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_requests_are_refused() {
        let answer = refusal(r#"{"jsonrpc":"2.0","id":"a","method":"initialize"}"#, "no").unwrap();
        assert_eq!(answer["id"], "a");
        assert_eq!(answer["error"]["message"], "no");
        for other in ["", "{", r#"{"jsonrpc":"2.0","method":"x"}"#] {
            assert_eq!(refusal(other, "no"), None);
        }
    }
}
