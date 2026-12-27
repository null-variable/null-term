//! What null-term does without a screen: running the mux and leading others to it. The app has all of
//! it too. Hosts that show no windows get a program with nothing else, which can be linked
//! statically.

use anyhow::{Context, Result, bail, ensure};
use ipc::Listener;
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use serde_json::{Value, json};
use std::{
    io::{self, BufRead, BufReader, ErrorKind, IsTerminal, Read, Write},
    path::Path,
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

/// Calls one tool of the MCP server, as the pane that this runs in, and prints the answer as JSON.
/// The rules are those for agents, so this may wait for the user. Without a tool, lists them all.
pub fn call_tool(tool: Option<&str>, arguments: Option<&str>) -> Result<()> {
    let arguments: Value = serde_json::from_str(arguments.unwrap_or("{}"))
        .context("the arguments must be a JSON object")?;
    ensure!(arguments.is_object(), "the arguments must be a JSON object");
    let token = std::env::var(ipc::TOKEN_ENV).context("not in a null-term pane")?;
    let stream = ipc::open_mcp(&ipc::socket_path()?, token).context("could not reach null-term")?;
    let mut answers = BufReader::new(&stream).lines();
    let mut ask = |id: u64, method: &str, params: Value| {
        let request = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        writeln!(&mut &stream, "{request}")?;
        for line in answers.by_ref() {
            let mut answer: Value = serde_json::from_str(&line?)?;
            // Others are not answers.
            if answer["id"] != id || answer.get("method").is_some() {
                continue;
            }
            if let Some(message) = answer["error"]["message"].as_str() {
                bail!("{message}");
            }
            return Ok(answer["result"].take());
        }
        bail!("null-term closed the connection")
    };
    let client = json!({ "name": "null-term cli", "version": env!("CARGO_PKG_VERSION") });
    let hello = json!({
        "protocolVersion": "2025-06-18",
        "capabilities": {},
        "clientInfo": client,
    });
    ask(1, "initialize", hello)?;
    let ready = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
    writeln!(&mut &stream, "{ready}")?;
    let Some(tool) = tool else {
        let result = ask(2, "tools/list", json!({}))?;
        for tool in result["tools"].as_array().into_iter().flatten() {
            let text = |key: &str| tool[key].as_str().unwrap_or_default();
            let arguments = &tool["inputSchema"]["properties"];
            writeln!(
                io::stdout(),
                "{}\n  {}\n  {arguments}\n",
                text("name"),
                text("description")
            )?;
        }
        return Ok(());
    };
    let params = json!({ "name": tool, "arguments": arguments });
    let result = ask(2, "tools/call", params)?;
    if result["isError"] == true {
        let reason = result["content"][0]["text"].as_str();
        bail!("{}", reason.unwrap_or("the call failed"));
    }
    writeln!(io::stdout(), "{}", result["structuredContent"])?;
    Ok(())
}

/// Asks the null-term that shows this terminal to download a file of this host.
pub fn get(file: &str) -> Result<()> {
    let path = Path::new(file).canonicalize();
    let path = path.with_context(|| format!("could not find {file}"))?;
    ensure!(path.is_file(), "{file} is not a file");
    ask_to_copy("Get", &path)
}

/// The same for uploads into a folder of this host. The user picks the files there.
pub fn put(folder: &str) -> Result<()> {
    let path = Path::new(folder).canonicalize();
    let path = path.with_context(|| format!("could not find {folder}"))?;
    ensure!(path.is_dir(), "{folder} is not a folder");
    ask_to_copy("Put", &path)
}

fn ask_to_copy(kind: &str, path: &Path) -> Result<()> {
    ensure!(cfg!(unix), "this works only on hosts with Linux or macOS");
    let mut stdout = io::stdout();
    ensure!(stdout.is_terminal(), "the output has to be a terminal");
    let request = copy_request(kind, path)?;
    // Nothing answers, as other terminals ignore this.
    writeln!(
        stdout,
        "{request}Asked null-term, which copies once you allow it there."
    )?;
    Ok(())
}

fn copy_request(kind: &str, path: &Path) -> Result<String> {
    let path = path.to_str().context("the path is not valid text")?;
    ensure!(
        !path.contains(char::is_control),
        "the path has control characters"
    );
    let path = utf8_percent_encode(path, NON_ALPHANUMERIC);
    Ok(format!("\x1b]1337;NullTerm{kind}={path}\x07"))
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
    fn paths_cannot_end_the_sequence() {
        let request = copy_request("Get", Path::new("/a b;c")).unwrap();
        assert_eq!(request, "\x1b]1337;NullTermGet=%2Fa%20b%3Bc\x07");
        assert!(copy_request("Get", Path::new("/a\x07b")).is_err());
    }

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
