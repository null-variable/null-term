//! Replaces the program of the mux while its sessions go on.
//!
//! The process stays the same, so that it stays the parent of the programs in the panes. It leaves
//! their terminals and a file with its state in a socket for the new program. Just leaving them open
//! would also give them to processes that start before the new `main`, such as the one that serves
//! the mount of an AppImage, and programs would never see their terminal close.

use crate::{
    Mux, Settings, State,
    old::{self, OldSettings, OldTab},
    pane::{Pane, SavedPane},
    run_mux,
};
use anyhow::{Context, Result, ensure};
use ipc::Listener;
use mux_protocol::{PaneId, Tab, WindowState};
use rustix::{
    cmsg_space,
    io::{FdFlags, fcntl_setfd, retry_on_intr},
    net::{
        RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, SendAncillaryBuffer,
        SendAncillaryMessage, SendFlags, recvmsg, sendmsg,
    },
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{IoSlice, IoSliceMut, Read, Seek, Write},
    mem::MaybeUninit,
    os::{
        fd::{AsFd, AsRawFd, FromRawFd, OwnedFd, RawFd},
        unix::{fs::OpenOptionsExt, net::UnixStream, process::CommandExt},
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

/// The arguments that make a program call `can_resume` with its input, and `resume` with the
/// descriptor that follows. Its `main` has to know them.
const CAN_RESUME: [&str; 2] = ["mux", "--can-resume"];
const RESUME: [&str; 2] = ["mux", "--resume"];

/// Raise with any change to what is saved, that of a terminal included.
const FORMAT: u16 = 24;
/// That of null-term 0.2.0, which differs only in the settings.
const OLD_SETTINGS_FORMAT: u16 = 22;
/// That of null-term 0.1.0, which also differs in the tabs.
const OLD_FORMAT: u16 = 21;
/// How many descriptors go into one message. Linux allows 253.
const BATCH: usize = 64;
/// How long programs may take to read their input, and the parsers to catch up.
const HOLD_LIMIT: Duration = Duration::from_secs(2);
const CHECK_LIMIT: Duration = Duration::from_secs(10);

#[derive(Serialize, Deserialize)]
struct Saved<T = Tab, S = Settings> {
    socket: PathBuf,
    next_id: u64,
    tabs: Vec<T>,
    windows: Vec<WindowState>,
    fallback: Option<Vec<String>>,
    settings: S,
    colors: Option<mux_protocol::ThemeColors>,
    panes: Vec<SavedPane>,
}

impl<T> Saved<T, OldSettings> {
    fn renew(self, tabs: impl FnOnce(Vec<T>) -> Vec<Tab>) -> Saved {
        Saved {
            socket: self.socket,
            next_id: self.next_id,
            tabs: tabs(self.tabs),
            windows: self.windows,
            fallback: self.fallback,
            settings: self.settings.renew(),
            colors: self.colors,
            panes: self.panes,
        }
    }
}

impl Mux {
    /// Goes on as `program`, and so returns only if that fails. Nothing has changed then.
    pub(crate) fn hand_off(&self, program: &Path) -> anyhow::Error {
        let panes: Vec<_> = {
            let state = self.state.lock().unwrap();
            state.panes.values().cloned().collect()
        };
        let deadline = Instant::now() + HOLD_LIMIT;
        let held: BTreeMap<_, _> = panes
            .iter()
            .take_while(|pane| pane.hold(self, deadline))
            .map(|pane| (pane.id, pane))
            .collect();
        let error = if held.len() == panes.len() {
            self.replace(program, &held)
        } else {
            anyhow::anyhow!("a program does not read its input")
        };
        for pane in held.values() {
            pane.release();
        }
        error
    }

    fn replace(&self, program: &Path, held: &BTreeMap<PaneId, &Arc<Pane>>) -> anyhow::Error {
        // Kept until the end, so that nothing changes what is saved.
        let state = self.state.lock().unwrap();
        let prepare = || {
            let (mut file, others) = self.save(&state, held)?;
            check(program, &file)?;
            file.rewind()?;
            let mut descriptors = vec![file.into()];
            descriptors.extend(others);
            let (sender, receiver) = UnixStream::pair()?;
            send(&sender, &descriptors).context("could not pass on the terminals")?;
            fcntl_setfd(&receiver, FdFlags::empty())?;
            anyhow::Ok(receiver)
        };
        match prepare() {
            Ok(receiver) => Command::new(program)
                .args(RESUME)
                .arg(receiver.as_raw_fd().to_string())
                .exec()
                .into(),
            Err(error) => error,
        }
    }

    /// Returns the state, and the descriptors of the lock and of the panes in their order.
    fn save(
        &self,
        state: &State,
        held: &BTreeMap<PaneId, &Arc<Pane>>,
    ) -> Result<(File, Vec<OwnedFd>)> {
        ensure!(
            state.panes.keys().all(|pane| held.contains_key(pane)),
            "a pane has just opened"
        );
        // Their connections would end with this program.
        ensure!(
            state.files.transfers().is_empty(),
            "files are still being transferred"
        );
        ensure!(
            state.chats.is_empty(),
            "a conversation with an agent is open"
        );
        let mut descriptors = vec![self.listener.lock()?];
        let mut panes = Vec::new();
        for pane in state.panes.values() {
            let (saved, terminal) = pane.save()?;
            panes.push(saved);
            descriptors.push(terminal);
        }
        let saved = Saved {
            socket: self.socket.clone(),
            next_id: state.next_id,
            tabs: state.tabs.clone(),
            windows: state.windows.clone(),
            fallback: state.fallback.clone(),
            settings: state.settings.clone(),
            colors: state.colors.clone(),
            panes,
        };
        let path = self.socket.with_extension("state");
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&path)
            .context("could not write the state")?;
        // It has what the terminals show, so nobody else gets to open it.
        fs::remove_file(&path)?;
        file.write_all(&postcard::to_stdvec(&(FORMAT, saved))?)
            .context("could not write the state")?;
        Ok((file, descriptors))
    }
}

/// Leaves the descriptors in the socket. Fails if they do not fit, as nobody reads yet. They must
/// not be sockets, see `Listener::rebind`.
fn send(socket: &UnixStream, descriptors: &[OwnedFd]) -> Result<()> {
    socket.set_nonblocking(true)?;
    for batch in descriptors.chunks(BATCH) {
        let batch: Vec<_> = batch.iter().map(AsFd::as_fd).collect();
        let mut space = [MaybeUninit::uninit(); cmsg_space!(ScmRights(BATCH))];
        let mut control = SendAncillaryBuffer::new(&mut space);
        ensure!(
            control.push(SendAncillaryMessage::ScmRights(&batch)),
            "too many descriptors for one message"
        );
        // Descriptors need some data to go with.
        let data = [IoSlice::new(&[0])];
        retry_on_intr(|| sendmsg(socket, &data, &mut control, SendFlags::empty()))?;
    }
    Ok(())
}

/// Takes out what `send` left, up to the end that the closed sender makes.
fn receive(socket: &UnixStream) -> Result<Vec<OwnedFd>> {
    let mut descriptors = Vec::new();
    loop {
        let mut space = [MaybeUninit::uninit(); cmsg_space!(ScmRights(BATCH))];
        let mut control = RecvAncillaryBuffer::new(&mut space);
        let mut data = [0];
        let mut data = [IoSliceMut::new(&mut data)];
        let received =
            retry_on_intr(|| recvmsg(socket, &mut data, &mut control, RecvFlags::empty()))?;
        if received.bytes == 0 {
            return Ok(descriptors);
        }
        for message in control.drain() {
            if let RecvAncillaryMessage::ScmRights(batch) = message {
                descriptors.extend(batch);
            }
        }
    }
}

/// Has `program` try to read the state, as there is no way back after the `exec`.
fn check(program: &Path, mut file: &File) -> Result<()> {
    file.rewind()?;
    let mut child = Command::new(program)
        .args(CAN_RESUME)
        .stdin(file.try_clone()?)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("the new version does not start")?;
    let deadline = Instant::now() + CHECK_LIMIT;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            anyhow::bail!("the new version takes too long to read the state");
        }
        thread::sleep(Duration::from_millis(5));
    };
    ensure!(
        status.success(),
        "the new version cannot read the state: {status}"
    );
    Ok(())
}

fn read(mut input: impl Read) -> Result<Saved> {
    let mut bytes = Vec::new();
    input.read_to_end(&mut bytes)?;
    let (format, rest) = postcard::take_from_bytes::<u16>(&bytes)?;
    if format == OLD_FORMAT {
        let saved: Saved<OldTab, OldSettings> = postcard::from_bytes(rest)?;
        return Ok(saved.renew(old::renew));
    }
    if format == OLD_SETTINGS_FORMAT {
        let saved: Saved<Tab, OldSettings> = postcard::from_bytes(rest)?;
        return Ok(saved.renew(|tabs| tabs));
    }
    ensure!(format == FORMAT, "the state has format {format}");
    Ok(postcard::from_bytes(rest)?)
}

/// Fails unless `resume` would be able to go on with this state.
pub fn can_resume(input: impl Read) -> Result<()> {
    read(input)?.panes.iter().try_for_each(SavedPane::check)
}

/// Goes on with the sessions of the mux that this process was before `exec`, like `serve`.
///
/// # Safety
///
/// `socket` must be the descriptor that `RESUME` came with, and this be called only once.
pub unsafe fn resume(socket: RawFd, grace: Duration) -> Result<()> {
    // SAFETY: the old mux left it open for this call.
    let descriptors = receive(&unsafe { UnixStream::from_raw_fd(socket) })?;
    for descriptor in &descriptors {
        // Programs started from now on must not inherit them.
        fcntl_setfd(descriptor, FdFlags::CLOEXEC)?;
    }
    let mut descriptors = descriptors.into_iter();
    let mut next = || descriptors.next().context("a descriptor is missing");
    let saved = read(File::from(next()?))?;
    let listener = Listener::rebind(&saved.socket, next()?)?;
    let mut state = State {
        next_id: saved.next_id,
        tabs: saved.tabs,
        windows: saved.windows,
        fallback: saved.fallback,
        settings: saved.settings,
        colors: saved.colors,
        is_configured: true,
        ..State::default()
    };
    let mut starts = Vec::new();
    for pane in saved.panes {
        let id = pane.id;
        match next().and_then(|terminal| Pane::restore(pane, terminal)) {
            Ok((pane, start)) => {
                if let Some(colors) = &state.colors {
                    pane.term.lock().set_theme(colors.clone());
                }
                state.panes.insert(id, pane);
                starts.push(start);
            }
            Err(error) => {
                eprintln!("could not go on with pane {id}: {error:#}");
                state.tabs = state.tabs_without(id);
            }
        }
    }
    run_mux(listener, saved.socket, state, grace, |mux| {
        for start in starts {
            start(mux);
        }
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use mux_protocol::{McpPolicies, Policy};

    #[test]
    fn the_state_of_older_releases_is_read() {
        fn saved<T>(tabs: Vec<T>) -> Saved<T, OldSettings> {
            Saved {
                socket: "/tmp/mux.sock".into(),
                next_id: 6,
                tabs,
                windows: Vec::new(),
                fallback: None,
                settings: old::settings(),
                colors: None,
                panes: Vec::new(),
            }
        }
        let tabs = old::renew(vec![old::tab()]);
        let first = postcard::to_stdvec(&(OLD_FORMAT, saved(vec![old::tab()]))).unwrap();
        let second = postcard::to_stdvec(&(OLD_SETTINGS_FORMAT, saved(tabs.clone()))).unwrap();
        for bytes in [first, second] {
            let saved = read(&bytes[..]).unwrap();
            assert_eq!(saved.next_id, 6);
            assert_eq!(saved.tabs, tabs);
            let mut policies = McpPolicies::all(Policy::Allow);
            policies.harmful = Policy::Ask;
            assert_eq!(saved.settings.mcp.policies, policies);
            assert_eq!(saved.settings.mcp.approval_timeout_s, 77);
            assert_eq!(saved.settings.parallel_transfers, 5);
        }
        let bytes = postcard::to_stdvec(&(OLD_FORMAT - 1, ())).unwrap();
        assert!(read(&bytes[..]).is_err());
    }

    #[test]
    fn descriptors_arrive_in_order_over_several_messages() {
        let (sender, receiver) = UnixStream::pair().unwrap();
        let (mut ends, sent): (Vec<_>, Vec<_>) = (0..BATCH + 3)
            .map(|_| {
                let (other, end) = std::io::pipe().unwrap();
                (end, OwnedFd::from(other))
            })
            .unzip();
        send(&sender, &sent).unwrap();
        drop((sender, sent));

        let received = receive(&receiver).unwrap();
        assert_eq!(received.len(), ends.len());
        for (i, (end, other)) in ends.iter_mut().zip(received).enumerate() {
            let i = u8::try_from(i).unwrap();
            end.write_all(&[i]).unwrap();
            let mut byte = [0];
            File::from(other).read_exact(&mut byte).unwrap();
            assert_eq!(byte, [i]);
        }
    }
}
