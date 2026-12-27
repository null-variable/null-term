#[cfg(unix)]
use crate::recording::SavedRecording;
use crate::{Mux, coding::Coding, recording::Recording};
use mux_protocol::{Event, GridSize, PaneId, SpawnTarget, TELEPORT_HOST};
use pty::{Child, ChildKiller, MasterPty, Pty};
#[cfg(unix)]
use std::os::fd::OwnedFd;
use std::{
    fmt::Display,
    io::{ErrorKind, Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex, Weak,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::{self, Receiver, Sender, SyncSender},
    },
    thread,
    time::{Duration, Instant},
};
use term::{FairMutex, Terminal};
use tokio::sync::watch;

const READ_BUFFER: usize = 64 * 1024;
/// Output read ahead of the parser. A typed key's echo waits behind it, so larger values add input
/// latency while a program floods the terminal. See `examples/latency.rs`.
const MAX_PENDING: usize = 16 * 1024;
/// Often enough to keep memory low, rarely enough not to slow down floods of output.
const PACK_INTERVAL: Duration = Duration::from_secs(1);
/// Leaves a shell time to start a command after echoing it.
const PROCESS_CHECK: Duration = Duration::from_millis(100);
/// Finds programs that take the terminal without printing anything.
const QUIET_PROCESS_CHECK: Duration = Duration::from_secs(1);
/// How often to look at the screen of an agent at most.
const AGENT_CHECK: Duration = Duration::from_millis(250);
/// Long enough for a program to save its work before it is told to end again.
const CLOSE_RETRY: Duration = Duration::from_millis(500);
const CLOSE_RETRIES: usize = 5;
/// What `ssh` exits with after an error of its own.
const SSH_FAILED: u32 = 255;
/// How long the last output may take to arrive. Windows never tells that it has ended.
const LAST_OUTPUT: Duration = Duration::from_millis(500);
/// Leaves the modes that a program may have been cut off in, so that only keys are input.
const LEAVE_MODES: &str = "\x1b[?1049l\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1004l\
    \x1b[?25h\x1b[0m\r\n";
const CONNECTION_FAILED: &str = "The connection failed. Press any key to close.";

/// What a pane that stays shows below the output of its program.
pub fn end_message(code: u32) -> String {
    format!("The command ended with exit code {code}. Press any key to close.")
}

/// Starts the threads of a pane.
pub type Start = Box<dyn FnOnce(&Arc<Mux>)>;

/// What a pane is from its start to its end.
pub struct Origin {
    pub id: PaneId,
    /// Proves that a client runs in this pane. Only the programs in it get to know this.
    pub token: String,
    /// Whether it runs the user's shell rather than another program.
    pub is_shell: bool,
    /// The host the pane was opened for.
    pub host: Option<String>,
    /// Whether it stays to show the output once its program has exited.
    pub stays: bool,
}

pub struct Pane {
    pub id: PaneId,
    /// See `Origin::token`.
    pub token: String,
    pub term: FairMutex<Terminal>,
    /// Never locked together with `term`.
    pub coding: Mutex<Coding>,
    /// Locked before `term`. Never take the state lock while holding it. See `Mux::record`.
    pub recording: Mutex<Option<Recording>>,
    pub title: Mutex<String>,
    /// The program that last had the terminal, as far as known.
    pub process: Mutex<String>,
    pub ssh: Mutex<Ssh>,
    /// As last reported by the shell.
    pub cwd: Mutex<Option<PathBuf>>,
    pub activity: Mutex<Activity>,
    /// The host the pane was opened for.
    pub host: Option<String>,
    /// See `Origin::stays`.
    stays: bool,
    /// The exit code, once the program has exited and the pane only shows what it left.
    pub ended: watch::Sender<Option<u32>>,
    /// Someone asked for the pane to close.
    closing: AtomicBool,
    /// Closes the pane once it has ended.
    dismiss: SyncSender<()>,
    input: Sender<Vec<u8>>,
    /// How many messages to `input` the program has yet to get.
    unwritten: Arc<AtomicUsize>,
    #[cfg(unix)]
    output: Arc<Output>,
    master: Mutex<Box<dyn MasterPty + Send>>,
    killer: Mutex<Box<dyn ChildKiller + Send + Sync>>,
    /// The user's shell, or `None` when the pane was opened for another program.
    shell: Option<u32>,
    pid: Option<u32>,
}

/// What the programs in a pane do.
#[derive(Default)]
pub struct Activity {
    /// What they report about themselves.
    pub records: agent::Records,
    /// The agent that has the terminal. Its screen only counts while there are no reports.
    pub agent: Option<Agent>,
}

pub struct Agent {
    pub rules: &'static agent::Rules,
    pub guess: agent::Guess,
}

impl Activity {
    pub fn status(&self) -> Option<agent::Status> {
        let guessed = || {
            let agent = self.agent.as_ref()?;
            Some(agent::Status {
                state: agent.guess.state(),
                app: Some(agent.rules.name.clone()),
                message: String::new(),
            })
        };
        self.records.most_urgent().or_else(guessed)
    }

    /// The agent, if its screen counts.
    pub fn guessed(&mut self) -> Option<&mut Agent> {
        let has_reports = self.records.most_urgent().is_some();
        self.agent.as_mut().filter(|_| !has_reports)
    }
}

/// Where `ssh` leads from a pane.
#[derive(Clone, Default, PartialEq)]
#[cfg_attr(unix, derive(serde::Serialize, serde::Deserialize))]
pub struct Ssh {
    /// The arguments of the `ssh` that has the terminal.
    args: Option<Vec<String>>,
    /// Those that run on hosts, each on the one that the last leads to.
    hops: Vec<Hop>,
}

#[derive(Clone, PartialEq)]
#[cfg_attr(unix, derive(serde::Serialize, serde::Deserialize))]
struct Hop {
    /// Shows again once this `ssh` has ended.
    prompt: String,
    args: Vec<String>,
}

impl Ssh {
    pub fn all(&self) -> Vec<Vec<String>> {
        let hops = self.hops.iter().map(|hop| &hop.args);
        self.args.iter().chain(hops).cloned().collect()
    }

    pub fn has_hops(&self) -> bool {
        !self.hops.is_empty()
    }

    pub fn set_args(&mut self, args: Option<Vec<String>>) {
        if self.args != args {
            *self = Self {
                args,
                hops: Vec::new(),
            };
        }
    }

    /// `line` is the one with the cursor.
    pub fn check_prompt(&mut self, line: &str) {
        let ended = self
            .hops
            .iter()
            .position(|hop| line.starts_with(&hop.prompt));
        self.hops.truncate(ended.unwrap_or(self.hops.len()));
    }

    /// Takes a line that someone entered. The host does not tell what it runs, so this only knows
    /// an `ssh` that is all of the line.
    pub fn enter(&mut self, prompt: String, line: &str) {
        self.check_prompt(&prompt);
        // Without a prompt, nothing would tell when it ends.
        if self.args.is_none() || prompt.trim().is_empty() {
            return;
        }
        let is_plain = !line.contains([';', '|', '&', '<', '>', '$', '`', '(', '#']);
        let args = is_plain.then(|| shlex::split(line)).flatten();
        if let Some(args) = args.filter(|args| args.first().is_some_and(|name| name == "ssh")) {
            self.hops.push(Hop { prompt, args });
        }
    }

    /// `ssh` says so when a session ends, which helps with prompts that change.
    pub fn check_output(&mut self, output: &[u8]) {
        let output = String::from_utf8_lossy(output);
        let is_end = |line: &str| {
            line.starts_with("Connection to ") && line.trim_end().ends_with(" closed.")
        };
        if output.lines().any(is_end) {
            self.hops.pop();
        }
    }
}

/// What the mux that replaces this one by `exec` needs to go on with a pane.
#[cfg(unix)]
#[derive(serde::Serialize, serde::Deserialize)]
pub struct SavedPane {
    pub id: PaneId,
    token: String,
    term: Vec<u8>,
    title: String,
    process: String,
    ssh: Ssh,
    cwd: Option<PathBuf>,
    records: agent::Records,
    host: Option<String>,
    encoding: Option<String>,
    default_encoding: String,
    recording: Option<SavedRecording>,
    ended: Option<u32>,
    stays: bool,
    is_shell: bool,
    pid: u32,
}

#[cfg(unix)]
impl SavedPane {
    /// Fails if the terminal cannot be restored.
    pub fn check(&self) -> anyhow::Result<()> {
        Terminal::restore(&self.term)?;
        Ok(())
    }
}

impl Pane {
    pub fn start(
        mux: &Arc<Mux>,
        origin: Origin,
        pty: Pty,
        size: GridSize,
        target: SpawnTarget,
        cwd: Option<&Path>,
    ) {
        let (pane, run) = Self::new(origin, Terminal::new(size), pty, None);
        mux.state.lock().unwrap().add_pane(pane.clone(), target);
        // Before any output, so that nothing is missing.
        mux.record_unasked(&pane, |settings| {
            let host = pane.host.as_ref();
            host.is_some_and(|host| settings.hosts.contains(host))
                || cwd.is_some_and(|cwd| crate::recording::enters(settings, None, cwd))
        });
        drop(pane);
        run(mux);
    }

    /// The pane does nothing until the returned function is called, once the mux state has it.
    pub fn new(origin: Origin, term: Terminal, pty: Pty, ended: Option<u32>) -> (Arc<Self>, Start) {
        let Origin {
            id,
            token,
            is_shell,
            host,
            stays,
        } = origin;
        let (input, queued) = mpsc::channel();
        let (dismiss, dismissed) = mpsc::sync_channel(1);
        let output = Arc::new(Output::default());
        let unwritten = Arc::new(AtomicUsize::new(0));
        let pane = Arc::new(Self {
            id,
            token,
            term: FairMutex::new(term),
            coding: Mutex::new(Coding::new(None, encoding_rs::UTF_8)),
            recording: Mutex::default(),
            title: Mutex::default(),
            process: Mutex::default(),
            ssh: Mutex::default(),
            cwd: Mutex::default(),
            activity: Mutex::default(),
            host,
            stays,
            ended: watch::Sender::new(ended),
            closing: AtomicBool::new(false),
            dismiss,
            input,
            unwritten: unwritten.clone(),
            #[cfg(unix)]
            output: output.clone(),
            master: Mutex::new(pty.master),
            killer: Mutex::new(pty.child.clone_killer()),
            shell: pty.child.process_id().filter(|_| is_shell),
            pid: pty.child.process_id(),
        });

        // Threads hold weak references: the mux state alone decides how long a pane lives.
        let weak = Arc::downgrade(&pane);
        let (reader, writer, child) = (pty.reader, pty.writer, pty.child);
        let wait_for_output = pty.wait_for_output;
        let run = move |mux: &Arc<Mux>| {
            thread::spawn(move || write_loop(writer, queued, &unwritten));
            thread::spawn({
                let output = output.clone();
                move || read_loop(&output, reader, &*wait_for_output)
            });
            let parser = thread::spawn({
                let (mux, weak) = (mux.clone(), weak.clone());
                move || parse_loop(&mux, &weak, &output)
            });
            let mux = mux.clone();
            thread::spawn(move || {
                if let Some(code) = ended {
                    // Its program is gone since before the mux was replaced.
                    let _ = dismissed.recv();
                    let pane = mux.state.lock().unwrap().remove_pane(id, code);
                    // The mux may have gone on only for this one.
                    mux.changed.notify_all();
                    // Dropped only now, after the state lock is released.
                    drop(pane);
                } else {
                    wait_for_exit(&mux, id, child, &weak, &parser, &dismissed);
                }
            });
        };
        (pane, Box::new(run))
    }

    /// Stops the output until `release`, with all input written and all output so far parsed.
    /// Returns false, with the output going on, if that is not so by `deadline`. Do not hold the
    /// state lock.
    #[cfg(unix)]
    pub fn hold(&self, mux: &Mux, deadline: Instant) -> bool {
        let limit = deadline.saturating_duration_since(Instant::now());
        if !self.output.hold(limit) {
            return false;
        }
        // What a synchronized update holds back would not be saved.
        let events = self.term.lock().end_sync();
        mux.pane_changed(self, events);
        while self.unwritten.load(Ordering::SeqCst) > 0 {
            if Instant::now() >= deadline {
                self.output.release();
                return false;
            }
            thread::sleep(Duration::from_millis(1));
        }
        true
    }

    /// Goes on after `hold`.
    #[cfg(unix)]
    pub fn release(&self) {
        self.output.release();
    }

    /// Call after `hold`. Returns the terminal as well, for `restore`.
    #[cfg(unix)]
    pub fn save(&self) -> anyhow::Result<(SavedPane, OwnedFd)> {
        use anyhow::Context;
        let terminal = pty::adopt::descriptor(&**self.master.lock().unwrap())?;
        // shortcut: half a character that is not UTF-8 gets lost here, as the decoder keeps it to
        // itself.
        let default_encoding = self.coding.lock().unwrap().default().name().to_owned();
        let saved = SavedPane {
            id: self.id,
            token: self.token.clone(),
            term: self.term.lock().save(),
            title: self.title.lock().unwrap().clone(),
            process: self.process.lock().unwrap().clone(),
            ssh: self.ssh.lock().unwrap().clone(),
            cwd: self.cwd.lock().unwrap().clone(),
            records: self.activity.lock().unwrap().records.clone(),
            host: self.host.clone(),
            encoding: self.encoding(),
            default_encoding,
            recording: self.recording.lock().unwrap().as_ref().map(Recording::save),
            ended: *self.ended.borrow(),
            stays: self.stays,
            is_shell: self.shell.is_some(),
            pid: self.pid.context("the program has no process id")?,
        };
        Ok((saved, terminal))
    }

    /// Works like `new`, with what `save` returned before an `exec` of this process.
    #[cfg(unix)]
    pub fn restore(saved: SavedPane, terminal: OwnedFd) -> anyhow::Result<(Arc<Self>, Start)> {
        let term = Terminal::restore(&saved.term)?;
        let pty = pty::adopt::adopt(terminal, saved.pid)?;
        let origin = Origin {
            id: saved.id,
            token: saved.token,
            is_shell: saved.is_shell,
            host: saved.host,
            stays: saved.stays,
        };
        let (pane, run) = Self::new(origin, term, pty, saved.ended);
        *pane.title.lock().unwrap() = saved.title;
        *pane.process.lock().unwrap() = saved.process;
        *pane.ssh.lock().unwrap() = saved.ssh;
        *pane.cwd.lock().unwrap() = saved.cwd;
        pane.activity.lock().unwrap().records = saved.records;
        let default = crate::coding::find(&saved.default_encoding).unwrap_or(encoding_rs::UTF_8);
        let own = saved.encoding.as_deref().and_then(crate::coding::find);
        *pane.coding.lock().unwrap() = Coding::new(own, default);
        let recording = saved.recording.map(Recording::restore).transpose();
        *pane.recording.lock().unwrap() = recording.unwrap_or_else(|error| {
            eprintln!("could not go on recording pane {}: {error}", pane.id);
            None
        });
        Ok((pane, run))
    }

    pub fn write(&self, data: Vec<u8>) {
        if self.ended.borrow().is_some() {
            // Fails only when the pane is about to close anyway.
            let _ = self.dismiss.try_send(());
            return;
        }
        let data = self.coding.lock().unwrap().encode(data);
        self.unwritten.fetch_add(1, Ordering::SeqCst);
        let _ = self.input.send(data);
    }

    /// The one chosen for this pane only.
    pub fn encoding(&self) -> Option<String> {
        let own = self.coding.lock().unwrap().own();
        own.map(|encoding| encoding.name().to_owned())
    }

    pub fn resize(&self, size: GridSize) -> Result<(), impl Display> {
        self.term.lock().resize(size);
        pty::resize(&**self.master.lock().unwrap(), size)
    }

    /// Whether closing the pane would end more than a waiting shell.
    pub fn is_busy(&self) -> bool {
        if self.ended.borrow().is_some() {
            return false;
        }
        let Some(shell) = self.shell else { return true };
        pty::foreground(&**self.master.lock().unwrap(), self.pid)
            .is_some_and(|group| group != shell)
    }

    /// Whether input goes to another machine, as far as known.
    pub fn is_remote(&self) -> bool {
        self.host.is_some()
            || !self.ssh.lock().unwrap().all().is_empty()
            || self.foreground_name().is_some_and(|name| name == "tsh")
    }

    /// Ends a command that Ctrl+C stopped, if the shell cannot tell.
    pub fn end_interrupted(&self) {
        if !self.is_busy() {
            self.term.lock().end_interrupted();
        }
    }

    /// Whether a local shell with the syntax of POSIX waits for a command, or runs one of its own.
    pub fn has_posix_shell(&self) -> bool {
        let is_posix = |name: String| ["sh", "bash", "dash", "ksh", "zsh"].contains(&&*name);
        self.host.is_none() && !self.is_busy() && self.foreground_name().is_some_and(is_posix)
    }

    /// Whether a password is being typed, as far as known.
    pub fn reads_secret(&self) -> bool {
        pty::reads_secret(&**self.master.lock().unwrap())
    }

    pub fn foreground(&self) -> Option<u32> {
        pty::foreground(&**self.master.lock().unwrap(), self.pid)
    }

    pub fn foreground_name(&self) -> Option<String> {
        pty::foreground_name(&**self.master.lock().unwrap(), self.pid)
    }

    pub fn foreground_args(&self) -> Option<Vec<String>> {
        pty::foreground_args(&**self.master.lock().unwrap(), self.pid)
    }

    /// Ends the program, asking again while it runs: a shell that has just taken the terminal back
    /// from a command can miss the first hangup.
    pub fn close(self: &Arc<Self>) {
        self.kill();
        let pane = Arc::downgrade(self);
        thread::spawn(move || {
            for _ in 0..CLOSE_RETRIES {
                thread::sleep(CLOSE_RETRY);
                let Some(pane) = pane.upgrade() else { return };
                pane.kill();
            }
        });
    }

    pub fn kill(&self) {
        self.closing.store(true, Ordering::SeqCst);
        let _ = self.dismiss.try_send(());
        self.end_program();
    }

    /// A pane that stays goes on to show the output.
    pub fn end_program(&self) {
        // Fails only when the program has already exited.
        let _ = self.killer.lock().unwrap().kill();
    }
}

fn write_loop(
    mut writer: Box<dyn Write + Send>,
    queued: Receiver<Vec<u8>>,
    unwritten: &AtomicUsize,
) {
    for data in queued {
        // Fails only when the program is gone, and then there is nobody to miss it.
        let _ = writer.write_all(&data).and_then(|()| writer.flush());
        unwritten.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Bytes on their way from the reader to the parser. macOS hands out PTY output 1 KiB at a time,
/// so parsing between reads would keep the program waiting.
#[derive(Default)]
struct Output {
    pending: Mutex<Pending>,
    changed: Condvar,
}

#[derive(Default)]
struct Pending {
    bytes: Vec<u8>,
    /// The reader may have bytes that are not in `bytes` yet.
    reading: bool,
    /// The parser still works on what it took last.
    parsing: bool,
    /// The reader has to leave further output in the terminal.
    held: bool,
    /// Set by whichever side stops first.
    closed: bool,
}

impl Output {
    /// Stops reading, and waits until everything read so far is parsed. Goes on reading and returns
    /// false if that takes longer than `limit`. Do not hold a lock that the parser needs.
    #[cfg(any(unix, test))]
    fn hold(&self, limit: Duration) -> bool {
        let mut pending = self.pending.lock().unwrap();
        pending.held = true;
        let is_busy =
            |pending: &mut Pending| pending.reading || pending.parsing || !pending.bytes.is_empty();
        let waited = self.changed.wait_timeout_while(pending, limit, is_busy);
        let (mut pending, wait) = waited.unwrap();
        if wait.timed_out() {
            pending.held = false;
            self.changed.notify_all();
        }
        !wait.timed_out()
    }

    /// Goes on reading after `hold`.
    #[cfg(any(unix, test))]
    fn release(&self) {
        self.pending.lock().unwrap().held = false;
        self.changed.notify_all();
    }

    fn start_read(&self) {
        let pending = self.pending.lock().unwrap();
        let is_held = |pending: &mut Pending| pending.held && !pending.closed;
        self.changed.wait_while(pending, is_held).unwrap().reading = true;
    }

    fn end_read(&self) {
        self.pending.lock().unwrap().reading = false;
        self.changed.notify_all();
    }

    /// Waits while the parser is behind. Returns false once it has stopped.
    fn push(&self, bytes: &[u8]) -> bool {
        let pending = self.pending.lock().unwrap();
        let mut pending = self
            .changed
            .wait_while(pending, |pending| {
                pending.bytes.len() >= MAX_PENDING && !pending.closed
            })
            .unwrap();
        if pending.closed {
            return false;
        }
        pending.bytes.extend_from_slice(bytes);
        self.changed.notify_all();
        true
    }

    /// Swaps everything pending into `bytes`, which stays empty when nothing came by `deadline`.
    /// Returns false once all output has been taken.
    fn take(&self, bytes: &mut Vec<u8>, deadline: Option<Instant>) -> bool {
        bytes.clear();
        let mut pending = self.pending.lock().unwrap();
        if std::mem::take(&mut pending.parsing) {
            self.changed.notify_all();
        }
        let is_idle = |pending: &mut Pending| pending.bytes.is_empty() && !pending.closed;
        let mut pending = match deadline {
            None => self.changed.wait_while(pending, is_idle).unwrap(),
            Some(deadline) => {
                let timeout = deadline.saturating_duration_since(Instant::now());
                let waited = self.changed.wait_timeout_while(pending, timeout, is_idle);
                waited.unwrap().0
            }
        };
        std::mem::swap(&mut pending.bytes, bytes);
        pending.parsing = !bytes.is_empty();
        self.changed.notify_all();
        !bytes.is_empty() || !pending.closed
    }

    fn close(&self) {
        self.pending.lock().unwrap().closed = true;
        self.changed.notify_all();
    }
}

fn read_loop(output: &Output, mut reader: Box<dyn Read + Send>, wait_for_output: &dyn Fn()) {
    let mut buffer = vec![0; READ_BUFFER];
    let mut goes_on = true;
    while goes_on {
        // Outside of the read, so that a quiet program does not keep `hold` waiting.
        wait_for_output();
        output.start_read();
        goes_on = match reader.read(&mut buffer) {
            Ok(0) => false,
            Ok(read) => output.push(&buffer[..read]),
            Err(error) => error.kind() == ErrorKind::Interrupted,
        };
        output.end_read();
    }
    output.close();
}

fn parse_loop(mux: &Arc<Mux>, pane: &Weak<Pane>, output: &Output) {
    let mut bytes = Vec::new();
    let mut sync_timer: Option<thread::JoinHandle<()>> = None;
    // shortcut: scrolling up or resizing unpacks the scrollback until the next output. Upgrade by
    // waking this loop if panes left scrolled up turn out to matter.
    let mut pack_at: Option<Instant> = None;
    let mut last_output = Instant::now();
    let mut check_at = last_output + QUIET_PROCESS_CHECK;
    let mut foreground = None;
    let mut agent_at: Option<Instant> = None;
    let mut agent_checked = last_output;
    loop {
        let deadline = [pack_at, agent_at]
            .into_iter()
            .flatten()
            .fold(check_at, Instant::min);
        if !output.take(&mut bytes, Some(deadline)) {
            break;
        }
        let Some(pane) = pane.upgrade() else { break };
        let now = Instant::now();
        if pack_at.is_some_and(|at| at <= now) {
            pane.term.lock().pack();
            pack_at = None;
        }
        if check_at <= now {
            mux.check_process(&pane, &mut foreground);
            // Input or a new agent may have changed when to look.
            let next = pane
                .activity
                .lock()
                .unwrap()
                .guessed()
                .and_then(|agent| agent.guess.check_at());
            let next = next.map(|at| at.max(agent_checked + AGENT_CHECK));
            agent_at = agent_at.into_iter().chain(next).min();
            // The latest output may be the echo of a command that has yet to start.
            let soon = last_output + PROCESS_CHECK;
            check_at = if soon > now {
                soon
            } else {
                now + QUIET_PROCESS_CHECK
            };
        }
        if agent_at.is_some_and(|at| at <= now) {
            agent_checked = now;
            let next = mux.check_agent(&pane, now);
            agent_at = next.map(|at| at.max(now + AGENT_CHECK));
        }
        if bytes.is_empty() {
            continue;
        }
        last_output = now;
        if let Some(agent) = pane.activity.lock().unwrap().guessed() {
            agent.guess.output(now);
            let next = now.max(agent_checked + AGENT_CHECK);
            agent_at = Some(agent_at.map_or(next, |at| at.min(next)));
        }
        pack_at.get_or_insert(now + PACK_INTERVAL);
        check_at = check_at.min(now + PROCESS_CHECK);
        let text = pane.coding.lock().unwrap().decode(&bytes);
        let (events, deadline) = mux.record(&pane, |recording| {
            let recording = recording.filter(|_| !pane.reads_secret());
            let parsed = {
                let mut term = pane.term.lock();
                (term.advance(&text), term.sync_deadline())
            };
            (parsed, recording.map_or(Ok(()), |to| to.output(&text)))
        });
        if pane.ssh.lock().unwrap().has_hops() {
            mux.update_ssh(&pane, |ssh| ssh.check_output(&text));
        }
        mux.pane_changed(&pane, events);
        if let Some(deadline) = deadline
            && sync_timer.as_ref().is_none_or(|timer| timer.is_finished())
        {
            let (mux, pane) = (mux.clone(), Arc::downgrade(&pane));
            sync_timer = Some(thread::spawn(move || end_sync_at(&mux, &pane, deadline)));
        }
    }
    output.close();
}

/// Shows a synchronized update whose end never came. The deadline moves when a new update starts.
fn end_sync_at(mux: &Mux, pane: &Weak<Pane>, mut deadline: Instant) {
    loop {
        thread::sleep(deadline.saturating_duration_since(Instant::now()));
        let Some(pane) = pane.upgrade() else { return };
        let events = {
            let mut term = pane.term.lock();
            match term.sync_deadline() {
                None => return,
                Some(next) if next > Instant::now() => {
                    deadline = next;
                    continue;
                }
                Some(_) => term.end_sync(),
            }
        };
        mux.pane_changed(&pane, events);
        return;
    }
}

fn wait_for_exit(
    mux: &Mux,
    id: PaneId,
    mut child: Box<dyn Child + Send + Sync>,
    pane: &Weak<Pane>,
    parser: &thread::JoinHandle<()>,
    dismissed: &Receiver<()>,
) {
    let code = child.wait().map_or(1, |status| status.exit_code());
    if show_end(mux, pane, parser, code) {
        // Fails only when the pane is gone already.
        let _ = dismissed.recv();
    }
    let pane = mux.state.lock().unwrap().remove_pane(id, code);
    // The mux may have gone on only for this one.
    mux.changed.notify_all();
    // Dropped only now, after the state lock is released.
    drop(pane);
}

/// Keeps the output of a command, or what a failed `ssh` said, on the screen. Returns false if the
/// pane is to close.
fn show_end(mux: &Mux, pane: &Weak<Pane>, parser: &thread::JoinHandle<()>, code: u32) -> bool {
    let Some(pane) = pane.upgrade() else {
        return false;
    };
    let host = pane.host.as_deref();
    let is_teleport = host.is_some_and(|host| host.starts_with(TELEPORT_HOST));
    // `tsh` has no code of its own for a connection that failed.
    let message = if pane.stays || (is_teleport && code != 0) {
        end_message(code)
    } else if code == SSH_FAILED && pane.host.is_some() {
        CONNECTION_FAILED.into()
    } else {
        return false;
    };
    let deadline = Instant::now() + LAST_OUTPUT;
    while !parser.is_finished() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    if pane.closing.load(Ordering::SeqCst) {
        return false;
    }
    let message = format!("{LEAVE_MODES}{message}");
    let events = {
        let mut term = pane.term.lock();
        let events = term.advance(message.as_bytes());
        // Under the same lock, so that `Mux::output` can tell the message from the output.
        pane.ended.send_replace(Some(code));
        events
    };
    mux.update_ssh(&pane, |ssh| ssh.set_args(None));
    mux.pane_changed(&pane, events);
    if let Some(host) = pane
        .host
        .clone()
        .filter(|_| code == SSH_FAILED && !is_teleport)
    {
        mux.broadcast(Event::Disconnected {
            pane: pane.id,
            host,
        });
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_arrives_complete_and_in_order_through_a_full_buffer() {
        let output = Arc::new(Output::default());
        let sent: Vec<u8> = (0..3 * MAX_PENDING).map(|i| (i % 251) as u8).collect();
        let writer = thread::spawn({
            let (output, sent) = (output.clone(), sent.clone());
            move || {
                assert!(sent.chunks(1000).all(|chunk| output.push(chunk)));
                output.close();
            }
        });
        let (mut received, mut bytes) = (Vec::new(), Vec::new());
        while output.take(&mut bytes, None) {
            assert!(bytes.len() < MAX_PENDING + 1000);
            received.extend_from_slice(&bytes);
        }
        writer.join().unwrap();
        assert!(received == sent);
    }

    #[test]
    fn holding_the_output_loses_none_of_it() {
        const PATIENCE: Duration = Duration::from_secs(10);
        let output = Arc::new(Output::default());
        let sent: Vec<u8> = (0..20 * MAX_PENDING).map(|i| (i % 251) as u8).collect();
        let reader = thread::spawn({
            let (output, source) = (output.clone(), std::io::Cursor::new(sent.clone()));
            move || read_loop(&output, Box::new(source.take(u64::MAX)), &|| {})
        });
        let parsed = Arc::new(Mutex::new(Vec::new()));
        let parser = thread::spawn({
            let (output, parsed) = (output.clone(), parsed.clone());
            move || {
                let mut bytes = Vec::new();
                while output.take(&mut bytes, None) {
                    thread::sleep(Duration::from_millis(1));
                    parsed.lock().unwrap().extend_from_slice(&bytes);
                }
            }
        });
        for _ in 0..5 {
            assert!(output.hold(PATIENCE));
            let held = parsed.lock().unwrap().len();
            thread::sleep(Duration::from_millis(5));
            assert_eq!(parsed.lock().unwrap().len(), held);
            output.release();
        }
        reader.join().unwrap();
        parser.join().unwrap();
        assert!(*parsed.lock().unwrap() == sent);
    }

    #[test]
    fn a_parser_that_does_not_finish_ends_the_hold() {
        let output = Output::default();
        assert!(output.push(b"text"));
        assert!(!output.hold(Duration::from_millis(10)));
        // Would block if it was still held.
        output.start_read();
    }

    #[test]
    fn reader_waiting_for_room_stops_when_the_parser_does() {
        let output = Arc::new(Output::default());
        assert!(output.push(&vec![0; MAX_PENDING]));
        let reader = thread::spawn({
            let output = output.clone();
            move || output.push(b"more")
        });
        output.close();
        assert!(!reader.join().unwrap());
    }
}
