//! Connections to the files of other computers, and the transfers over them.

use crate::{Mux, State, io_error};
use mux_protocol::{
    Direction, Event, FilesRequest, Listing, MuxError, RemoteFile, RemoteId, Response, Transfer,
    TransferId, TransferState,
};
use std::{
    collections::{BTreeMap, HashMap},
    path::Path,
    sync::{Arc, Mutex, OnceLock},
    thread,
    time::{Duration, Instant},
};
use tokio::{
    runtime::Handle,
    sync::{Semaphore, SemaphorePermit},
};
use tokio_util::sync::CancellationToken;
use transfer::{Control, FtpLogin, Kept, Outcome, Remote};

/// Leaves room for the rest of the message.
const LISTING_BYTES: usize = mux_protocol::MAX_FRAME_BYTES - 64 * 1024;
/// More than a file takes in a message apart from its name.
const FILE_BYTES: usize = 40;
const PROGRESS_PAUSE: Duration = Duration::from_millis(200);

#[derive(Default)]
pub struct Files {
    /// Runs everything here, from the first request on.
    runtime: Option<Handle>,
    connections: HashMap<RemoteId, Connection>,
    /// Those that are not over.
    transfers: BTreeMap<TransferId, Job>,
}

#[derive(Clone)]
struct Connection {
    client: u64,
    remote: Arc<Remote>,
    slots: Arc<Slots>,
}

/// How many transfers may run at the same time, which can change while some do.
struct Slots {
    free: Semaphore,
    sizes: Mutex<Sizes>,
}

struct Sizes {
    wanted: usize,
    /// Above `wanted` until enough of the transfers that already ran are over.
    current: usize,
}

impl Slots {
    fn new(count: u32) -> Self {
        let count = count as usize;
        Self {
            free: Semaphore::new(count),
            sizes: Mutex::new(Sizes {
                wanted: count,
                current: count,
            }),
        }
    }

    fn resize(&self, count: u32) {
        let mut sizes = self.sizes.lock().unwrap();
        sizes.wanted = count as usize;
        if sizes.wanted > sizes.current {
            self.free.add_permits(sizes.wanted - sizes.current);
            sizes.current = sizes.wanted;
        } else {
            sizes.current -= self.free.forget_permits(sizes.current - sizes.wanted);
        }
    }

    async fn take(&self) -> SemaphorePermit<'_> {
        self.free.acquire().await.expect("it is never closed")
    }

    fn give_back(&self, slot: SemaphorePermit<'_>) {
        let mut sizes = self.sizes.lock().unwrap();
        if sizes.current > sizes.wanted {
            sizes.current -= 1;
            slot.forget();
        }
    }
}

struct Job {
    transfer: Transfer,
    connection: Connection,
    replace: bool,
    cancel: CancellationToken,
    pause: CancellationToken,
    /// What there is to go on with while it is paused.
    kept: Option<Kept>,
}

impl Files {
    pub fn transfers(&self) -> Vec<Transfer> {
        let jobs = self.transfers.values();
        jobs.map(|job| job.transfer.clone()).collect()
    }

    /// Transfers that already began keep their connection until they are over.
    pub fn client_left(&mut self, client: u64) {
        self.connections
            .retain(|_, connection| connection.client != client);
    }

    pub fn set_parallel(&self, count: u32) {
        // Those of closed connections go on with their transfers.
        let jobs = self.transfers.values().map(|job| &job.connection);
        for connection in self.connections.values().chain(jobs) {
            connection.slots.resize(count);
        }
    }

    pub fn runtime(&mut self) -> Result<Handle, MuxError> {
        if let Some(runtime) = &self.runtime {
            return Ok(runtime.clone());
        }
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(io_error)?;
        let handle = runtime.handle().clone();
        thread::spawn(move || runtime.block_on(std::future::pending::<()>()));
        self.runtime = Some(handle.clone());
        Ok(handle)
    }
}

impl State {
    fn connection(&self, id: RemoteId) -> Result<Connection, MuxError> {
        let connection = self.files.connections.get(&id).cloned();
        connection.ok_or_else(|| invalid("remote", "not connected"))
    }

    fn update_transfer(&mut self, id: TransferId, change: impl FnOnce(&mut Transfer)) {
        let Some(job) = self.files.transfers.get_mut(&id) else {
            return;
        };
        change(&mut job.transfer);
        let transfer = job.transfer.clone();
        if transfer.state.is_over() {
            self.files.transfers.remove(&id);
        }
        self.broadcast(Event::TransferChanged(transfer));
    }
}

impl Mux {
    /// Answers through `reply`, without keeping the caller waiting.
    pub fn handle_files(
        self: &Arc<Self>,
        client: u64,
        request: FilesRequest,
        reply: impl FnOnce(Result<Response, MuxError>) + Send + 'static,
    ) {
        let runtime = self.state.lock().unwrap().files.runtime();
        match runtime {
            Ok(runtime) => {
                let mux = self.clone();
                runtime.spawn(async move { reply(mux.answer_files(client, request).await) });
            }
            Err(error) => reply(Err(error)),
        }
    }

    async fn answer_files(
        self: Arc<Self>,
        client: u64,
        request: FilesRequest,
    ) -> Result<Response, MuxError> {
        let remote = |id| {
            let connection = self.state.lock().unwrap().connection(id)?;
            Ok::<_, MuxError>(connection.remote)
        };
        match request {
            FilesRequest::Connect { cmd, env } => {
                let remote = Remote::connect(&cmd, &env).await.map_err(failure)?;
                self.keep_remote(client, remote)
            }
            FilesRequest::ConnectScp { cmd, env } => {
                let remote = Remote::connect_scp(&cmd, &env).await.map_err(failure)?;
                self.keep_remote(client, remote)
            }
            FilesRequest::ConnectFtp {
                host,
                port,
                user,
                password,
                tls,
            } => {
                let login = FtpLogin {
                    host,
                    port,
                    user,
                    password: password.0,
                    tls,
                };
                let remote = Remote::connect_ftp(login).await.map_err(failure)?;
                self.keep_remote(client, remote)
            }
            FilesRequest::List { remote: id, path } => {
                let listing = remote(id)?.list(&path).await.map_err(failure)?;
                let shown = fitting(listing.files.iter().map(|file| file.name.len()));
                let more = (listing.files.len() - shown) as u64;
                let files = listing.files.into_iter().take(shown);
                Ok(Response::Listing(Listing {
                    path: listing.path,
                    files: files
                        .map(|file| RemoteFile {
                            name: file.name,
                            is_dir: file.is_dir,
                            is_link: file.is_link,
                            size: file.size,
                            modified: file.modified,
                            mode: file.mode,
                        })
                        .collect(),
                    more,
                }))
            }
            FilesRequest::CreateDir { remote: id, path } => {
                remote(id)?.create_dir(&path).await.map_err(failure)?;
                Ok(Response::Ok)
            }
            FilesRequest::Rename {
                remote: id,
                from,
                to,
            } => {
                remote(id)?.rename(&from, &to).await.map_err(failure)?;
                Ok(Response::Ok)
            }
            FilesRequest::SetMode {
                remote: id,
                path,
                mode,
            } => {
                if mode > 0o7777 {
                    return Err(invalid("mode", "must be at most 7777"));
                }
                remote(id)?.set_mode(&path, mode).await.map_err(failure)?;
                Ok(Response::Ok)
            }
            FilesRequest::Remove { remote: id, path } => {
                remote(id)?.remove(&path).await.map_err(failure)?;
                Ok(Response::Ok)
            }
            FilesRequest::Copy {
                remote: id,
                direction,
                local,
                path,
                replace,
            } => {
                if !local.is_absolute() {
                    return Err(invalid("local", "must be a full path"));
                }
                if !path.starts_with('/') {
                    return Err(invalid("path", "must be a full path"));
                }
                let id = {
                    let mut state = self.state.lock().unwrap();
                    let connection = state.connection(id)?;
                    let transfer = Transfer {
                        id: state.next_id(),
                        remote: id,
                        direction,
                        local,
                        path,
                        done_bytes: 0,
                        total_bytes: 0,
                        modified: None,
                        state: TransferState::Waiting,
                    };
                    let job = Job {
                        transfer: transfer.clone(),
                        connection,
                        replace,
                        cancel: CancellationToken::new(),
                        pause: CancellationToken::new(),
                        kept: None,
                    };
                    state.files.transfers.insert(transfer.id, job);
                    let id = transfer.id;
                    state.broadcast(Event::TransferChanged(transfer));
                    id
                };
                tokio::spawn(self.clone().run_transfer(id));
                Ok(Response::Transfer(id))
            }
            FilesRequest::Cancel { transfer: id } => {
                let is_paused = {
                    let state = self.state.lock().unwrap();
                    let job = state.files.transfers.get(&id);
                    job.is_some_and(|job| {
                        job.cancel.cancel();
                        job.transfer.state == TransferState::Paused
                    })
                };
                if is_paused {
                    // Ends at once, and cleans up.
                    self.resume_transfer(id);
                }
                Ok(Response::Ok)
            }
            FilesRequest::Pause { transfer } => {
                if let Some(job) = self.state.lock().unwrap().files.transfers.get(&transfer) {
                    job.pause.cancel();
                }
                Ok(Response::Ok)
            }
            FilesRequest::Resume { transfer } => {
                self.resume_transfer(transfer);
                Ok(Response::Ok)
            }
        }
    }

    fn keep_remote(&self, client: u64, remote: Remote) -> Result<Response, MuxError> {
        let mut state = self.state.lock().unwrap();
        if !state.clients.contains_key(&client) {
            return Err(io_error("the client is gone"));
        }
        let id = state.next_id();
        let connection = Connection {
            client,
            remote: Arc::new(remote),
            slots: Arc::new(Slots::new(state.settings.parallel_transfers)),
        };
        state.files.connections.insert(id, connection);
        Ok(Response::Remote(id))
    }

    fn resume_transfer(self: &Arc<Self>, id: TransferId) {
        let mut state = self.state.lock().unwrap();
        let Some(job) = state.files.transfers.get_mut(&id) else {
            return;
        };
        if job.transfer.state != TransferState::Paused {
            return;
        }
        job.pause = CancellationToken::new();
        state.update_transfer(id, |transfer| transfer.state = TransferState::Waiting);
        tokio::spawn(self.clone().run_transfer(id));
    }

    /// Until it is over or paused.
    async fn run_transfer(self: Arc<Self>, id: TransferId) {
        let (connection, transfer, replace, control) = {
            let mut state = self.state.lock().unwrap();
            let Some(job) = state.files.transfers.get_mut(&id) else {
                return;
            };
            let control = Control {
                cancel: job.cancel.clone(),
                pause: job.pause.clone(),
                resume: job.kept.take(),
                written: OnceLock::new(),
            };
            let connection = job.connection.clone();
            (connection, job.transfer.clone(), job.replace, control)
        };
        let result = self.copy(&connection, &transfer, replace, &control).await;
        let (end, kept) = match result {
            Ok(Some(Outcome::Done)) => (TransferState::Done, None),
            Ok(Some(Outcome::Exists { is_newer })) => {
                (TransferState::Exists { is_newer }, control.resume)
            }
            Ok(Some(Outcome::Cancelled)) => (TransferState::Cancelled, control.resume),
            Ok(Some(Outcome::Paused(kept))) => (TransferState::Paused, Some(kept)),
            // It did not get its turn.
            Ok(None) => (TransferState::Paused, control.resume),
            Err(reason) => (TransferState::Failed { reason }, None),
        };
        let mut end = end;
        if end == TransferState::Paused {
            let mut state = self.state.lock().unwrap();
            // Checked under the lock, as a cancelled one would otherwise stay paused.
            if !control.cancel.is_cancelled() {
                if let Some(job) = state.files.transfers.get_mut(&id) {
                    job.kept = kept.clone();
                }
                state.update_transfer(id, |transfer| {
                    transfer.done_bytes = kept.map_or(0, |kept| kept.done());
                    transfer.state = TransferState::Paused;
                });
                return;
            }
            end = TransferState::Cancelled;
        }
        if let Some(kept) = kept {
            // It may be gone already.
            let _ = connection.remote.discard(&kept).await;
        }
        let mut state = self.state.lock().unwrap();
        state.update_transfer(id, |transfer| {
            transfer.modified = control.written.get().copied();
            transfer.state = end;
        });
    }

    /// `None` if it was paused before its turn.
    async fn copy(
        &self,
        connection: &Connection,
        transfer: &Transfer,
        replace: bool,
        control: &Control,
    ) -> Result<Option<Outcome>, String> {
        let slot = tokio::select! {
            biased;
            () = control.cancel.cancelled() => return Ok(Some(Outcome::Cancelled)),
            () = control.pause.cancelled() => return Ok(None),
            slot = connection.slots.take() => slot,
        };
        let update = |change: &dyn Fn(&mut Transfer)| {
            let mut state = self.state.lock().unwrap();
            state.update_transfer(transfer.id, change);
        };
        update(&|transfer| transfer.state = TransferState::Running);
        let told = Mutex::new(None::<Instant>);
        let progress = |done, total| {
            let mut told = told.lock().unwrap();
            let is_early = told.is_some_and(|told| told.elapsed() < PROGRESS_PAUSE);
            if is_early && done < total {
                return;
            }
            *told = Some(Instant::now());
            update(&|transfer| {
                transfer.done_bytes = done;
                transfer.total_bytes = total;
            });
        };
        let (remote, path) = (&connection.remote, transfer.path.as_str());
        let local: &Path = &transfer.local;
        let result = match transfer.direction {
            Direction::Download => {
                remote
                    .download(path, local, replace, control, progress)
                    .await
            }
            Direction::Upload => remote.upload(local, path, replace, control, progress).await,
        };
        connection.slots.give_back(slot);
        result.map(Some).map_err(|error| format!("{error:#}"))
    }
}

fn failure(error: impl std::fmt::Display) -> MuxError {
    io_error(format!("{error:#}"))
}

fn invalid(field: &str, reason: &str) -> MuxError {
    MuxError::InvalidArgument {
        field: field.into(),
        reason: reason.into(),
    }
}

/// How many files with names of these lengths fit into one message.
fn fitting(names: impl Iterator<Item = usize>) -> usize {
    names
        .scan(0, |bytes, name| {
            *bytes += name + FILE_BYTES;
            Some(*bytes)
        })
        .take_while(|bytes| *bytes <= LISTING_BYTES)
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_number_of_slots_can_change_while_some_are_taken() {
        let slots = Slots::new(3);
        let take = || slots.free.try_acquire();
        let (first, second) = (take().unwrap(), take().unwrap());
        slots.resize(1);
        assert!(take().is_err());
        slots.give_back(first);
        assert!(take().is_err(), "one still runs");
        slots.give_back(second);
        let only = take().unwrap();
        assert!(take().is_err());
        slots.resize(2);
        let other = take().unwrap();
        assert!(take().is_err());
        slots.give_back(only);
        slots.give_back(other);
        assert_eq!(slots.free.available_permits(), 2);
    }

    #[test]
    fn a_listing_fits_into_one_message() {
        let send = |count: usize, name: &str| {
            let shown = fitting(std::iter::repeat_n(name.len(), count));
            let file = RemoteFile {
                name: name.into(),
                is_dir: false,
                is_link: true,
                size: u64::MAX,
                modified: Some(u32::MAX),
                mode: Some(u32::MAX),
            };
            let listing = Response::Listing(Listing {
                path: "/".repeat(4096),
                files: vec![file; shown],
                more: (count - shown) as u64,
            });
            let message = mux_protocol::Envelope::Response {
                id: u64::MAX,
                body: Ok(listing),
            };
            mux_protocol::write_message(&mut std::io::sink(), &message).unwrap();
            shown
        };
        assert_eq!(send(100_000, &"n".repeat(100)), 100_000);
        let shown = send(100_000, &"n".repeat(255));
        assert!((50_000..100_000).contains(&shown), "{shown}");
        assert!(send(1_000_000, "n") < 1_000_000);
    }
}
