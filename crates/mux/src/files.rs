//! Connections to the files of other computers, and the transfers over them.

use crate::{Mux, State, io_error};
use mux_protocol::{
    Direction, Event, FilesRequest, Listing, MuxError, RemoteFile, RemoteId, Response, Transfer,
    TransferId, TransferState,
};
use std::{
    collections::{BTreeMap, HashMap},
    path::Path,
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};
use tokio::{runtime::Handle, sync::Semaphore};
use tokio_util::sync::CancellationToken;
use transfer::{FtpLogin, Outcome, Remote};

/// For each connection.
const PARALLEL: usize = 3;
/// Keeps a listing well below the size limit of a message.
const MOST_FILES: usize = 20_000;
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
    slots: Arc<Semaphore>,
}

struct Job {
    transfer: Transfer,
    cancel: CancellationToken,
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
                let more = listing.files.len().saturating_sub(MOST_FILES) as u64;
                let files = listing.files.into_iter().take(MOST_FILES);
                Ok(Response::Listing(Listing {
                    path: listing.path,
                    files: files
                        .map(|file| RemoteFile {
                            name: file.name,
                            is_dir: file.is_dir,
                            is_link: file.is_link,
                            size: file.size,
                            modified: file.modified,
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
                let cancel = CancellationToken::new();
                let (connection, transfer) = {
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
                        state: TransferState::Waiting,
                    };
                    let job = Job {
                        transfer: transfer.clone(),
                        cancel: cancel.clone(),
                    };
                    state.files.transfers.insert(transfer.id, job);
                    state.broadcast(Event::TransferChanged(transfer.clone()));
                    (connection, transfer)
                };
                let id = transfer.id;
                let mux = self.clone();
                tokio::spawn(async move {
                    let end = mux.copy(&connection, &transfer, replace, &cancel).await;
                    let mut state = mux.state.lock().unwrap();
                    state.update_transfer(id, |transfer| transfer.state = end);
                });
                Ok(Response::Transfer(id))
            }
            FilesRequest::Cancel { transfer } => {
                if let Some(job) = self.state.lock().unwrap().files.transfers.get(&transfer) {
                    job.cancel.cancel();
                }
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
            slots: Arc::new(Semaphore::new(PARALLEL)),
        };
        state.files.connections.insert(id, connection);
        Ok(Response::Remote(id))
    }

    /// Returns how it ended.
    async fn copy(
        &self,
        connection: &Connection,
        transfer: &Transfer,
        replace: bool,
        cancel: &CancellationToken,
    ) -> TransferState {
        let _slot = tokio::select! {
            biased;
            () = cancel.cancelled() => return TransferState::Cancelled,
            slot = connection.slots.acquire() => slot,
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
                    .download(path, local, replace, cancel, progress)
                    .await
            }
            Direction::Upload => remote.upload(local, path, replace, cancel, progress).await,
        };
        match result {
            Ok(Outcome::Done) => TransferState::Done,
            Ok(Outcome::Exists) => TransferState::Exists,
            Ok(Outcome::Cancelled) => TransferState::Cancelled,
            Err(error) => TransferState::Failed {
                reason: format!("{error:#}"),
            },
        }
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
