//! Application-scoped SSH connection reuse, channel registration and transfers.
//!
//! The registry holds weak transport/channel references. Connection handles and
//! active channels/tasks are the leases; keeping a manager alone creates no idle
//! pool. Call [`SessionManager::shutdown`] before stopping the host Tokio runtime.

pub use crate::ids::{ConnectionId, TerminalId, TransferId};
use crate::{
    sftp::{self, Overwrite, SftpSession},
    ssh::{
        Authentication, ConnectionHandler, ConnectionInner, ConnectionState, HostKeyPolicy,
        SshConfig, SshConnection, SshError, SshErrorKind, TerminalControl, TerminalOptions,
        TerminalSession, TerminalState, TerminalWriter, locked,
    },
};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap},
    future::Future,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, Weak},
};
use tokio::{
    runtime::Handle,
    sync::{Mutex as AsyncMutex, oneshot, watch},
    task::{AbortHandle, Id, JoinError},
};

/// Reuse requires the same configuration and authentication identity, not only
/// the same hostname. Terminal options do not affect transport reuse.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ConnectionReuse {
    #[default]
    Reuse,
    Independent,
}

/// Options apply to new setup. Reusing a live connection does not call another
/// handler or authenticate again; the handler is never part of a cache key.
#[derive(Clone, Default)]
pub struct ConnectOptions {
    pub reuse: ConnectionReuse,
    pub handler: Option<Arc<dyn ConnectionHandler>>,
}

#[derive(Debug, thiserror::Error)]
pub enum SessionError {
    #[error("session manager is shutting down")]
    ShuttingDown,
    #[error("connection {0:?} is no longer registered")]
    ConnectionNotFound(ConnectionId),
    #[error("terminal {0:?} is no longer open")]
    TerminalNotFound(TerminalId),
    #[error("managed transfers require an active Tokio runtime")]
    RuntimeUnavailable,
    #[error(transparent)]
    Ssh(#[from] SshError),
}

impl SessionError {
    pub fn kind(&self) -> SshErrorKind {
        match self {
            Self::Ssh(error) => error.kind(),
            _ => SshErrorKind::Generic,
        }
    }
}

/// A snapshot never retains a transport lease.
#[derive(Clone, Debug)]
pub struct ConnectionSnapshot {
    pub id: ConnectionId,
    pub state: ConnectionState,
}

#[derive(Clone, Debug)]
pub struct TerminalSnapshot {
    pub id: TerminalId,
    pub connection_id: ConnectionId,
    pub state: TerminalState,
}

/// Original setup/transfer errors remain inspectable through a shared reference.
#[derive(Debug, thiserror::Error)]
pub enum TransferFailure {
    #[error(transparent)]
    Ssh(#[from] SshError),
    #[error(transparent)]
    Transfer(#[from] sftp::TransferError),
    #[error("transfer task failed: {0}")]
    Task(String),
}

#[derive(Clone, Debug)]
pub enum TransferState {
    /// Waiting for an upload slot on this connection.
    Queued,
    Running,
    Completed {
        bytes: u64,
    },
    Failed {
        error: Arc<TransferFailure>,
    },
    Cancelled,
}

impl TransferState {
    pub fn is_finished(&self) -> bool {
        !matches!(self, Self::Queued | Self::Running)
    }
}

/// Dropping a view/handle does not cancel the core-owned task. Cancellation is
/// explicit and can leave partial output; it never deletes or retries files.
#[derive(Clone, Debug)]
pub struct TransferHandle {
    id: TransferId,
    connection_id: ConnectionId,
    state: watch::Receiver<TransferState>,
    task: AbortHandle,
}

impl TransferHandle {
    pub fn id(&self) -> TransferId {
        self.id
    }
    pub fn connection_id(&self) -> ConnectionId {
        self.connection_id
    }
    pub fn state(&self) -> TransferState {
        self.state.borrow().clone()
    }
    pub fn subscribe(&self) -> watch::Receiver<TransferState> {
        self.state.clone()
    }
    /// Request cancellation. Completion can win a race with this request.
    pub fn cancel(&self) {
        self.task.abort();
    }
    /// Wait for the worker to finish and release its channel/resources.
    pub async fn wait(&self) -> TransferState {
        let mut state = self.subscribe();
        let _ = state.wait_for(TransferState::is_finished).await;
        state.borrow().clone()
    }
}

// No Debug implementation: cache digests must not be logged as credentials.
#[derive(Clone, PartialEq, Eq, Hash)]
enum AuthenticationIdentity {
    Password([u8; 32]),
    PrivateKey {
        path: PathBuf,
        passphrase: Option<[u8; 32]>,
    },
    Agent {
        socket: Option<PathBuf>,
        fingerprint: Option<String>,
    },
    KeyboardInteractive(String),
    Methods(Vec<AuthenticationIdentity>),
    Interactive(Box<AuthenticationIdentity>),
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct ReuseKey {
    config: SshConfig,
    auth: AuthenticationIdentity,
}

fn reuse_key(config: &mut SshConfig, auth: &mut Authentication) -> Result<ReuseKey, SshError> {
    config.validate()?;
    auth.normalize()?;
    match &mut config.host_key {
        HostKeyPolicy::KnownHosts(path) | HostKeyPolicy::ConfirmUnknown(path) => {
            *path = std::path::absolute(&*path)?
        }
        HostKeyPolicy::Sha256Fingerprint(_) => {}
    }
    fn identity(auth: &Authentication) -> AuthenticationIdentity {
        let digest = |secret: &str| -> [u8; 32] { Sha256::digest(secret.as_bytes()).into() };
        match auth {
            Authentication::Password(password) => {
                AuthenticationIdentity::Password(digest(password))
            }
            Authentication::PrivateKey { path, passphrase } => AuthenticationIdentity::PrivateKey {
                path: path.clone(),
                passphrase: passphrase.as_deref().map(digest),
            },
            Authentication::Agent {
                socket,
                fingerprint,
            } => AuthenticationIdentity::Agent {
                socket: socket.clone(),
                fingerprint: fingerprint.clone(),
            },
            Authentication::KeyboardInteractive { identity } => {
                AuthenticationIdentity::KeyboardInteractive(identity.clone())
            }
            Authentication::Methods(methods) => {
                AuthenticationIdentity::Methods(methods.iter().map(identity).collect())
            }
            Authentication::Interactive(first) => {
                AuthenticationIdentity::Interactive(Box::new(identity(first)))
            }
        }
    }
    let auth = identity(auth);
    Ok(ReuseKey {
        config: config.clone(),
        auth,
    })
}

#[derive(Default)]
struct ReuseSlot {
    connection: Weak<ConnectionInner>,
    gate: Weak<AsyncMutex<()>>,
}

const UPLOADS_PER_CONNECTION: usize = 2;
/// Reuse a connection only while it can open at least this many more channels.
const REUSE_FREE_CHANNELS: usize = 2;

#[derive(Default)]
struct UploadQueue {
    running: usize,
    // IDs are assigned under the registry lock, in submission order.
    waiting: BTreeMap<TransferId, oneshot::Sender<()>>,
}

impl UploadQueue {
    fn admit(&mut self, id: TransferId) -> Option<oneshot::Receiver<()>> {
        if self.running < UPLOADS_PER_CONNECTION {
            self.running += 1;
            return None;
        }
        let (start, wait) = oneshot::channel();
        self.waiting.insert(id, start);
        Some(wait)
    }

    fn finish(&mut self, id: TransferId, shutting_down: bool) {
        if self.waiting.remove(&id).is_some() {
            return;
        }
        if !shutting_down && let Some((_, start)) = self.waiting.pop_first() {
            // The slot now belongs to this worker. Even if it was just aborted,
            // its monitor will release the slot under the same registry lock.
            let _ = start.send(());
        } else {
            self.running -= 1;
        }
    }
}

#[derive(Default)]
struct Registry {
    closed: bool,
    connections: HashMap<ConnectionId, Weak<ConnectionInner>>,
    reuse: HashMap<ReuseKey, ReuseSlot>,
    terminals: HashMap<TerminalId, Weak<TerminalControl>>,
    transfers: HashMap<TransferId, TransferHandle>,
    uploads: HashMap<ConnectionId, UploadQueue>,
    setups: HashMap<Id, SetupHandle>,
}

impl Registry {
    fn ensure_running(&self) -> Result<(), SessionError> {
        if self.closed {
            Err(SessionError::ShuttingDown)
        } else {
            Ok(())
        }
    }

    fn prune(&mut self) {
        self.connections.retain(|_, weak| weak.strong_count() != 0);
        self.reuse
            .retain(|_, slot| slot.connection.strong_count() != 0 || slot.gate.strong_count() != 0);
        self.terminals.retain(|_, weak| {
            weak.upgrade()
                .is_some_and(|control| control.state() == TerminalState::Open)
        });
        self.transfers
            .retain(|_, transfer| !transfer.state().is_finished());
    }
}

struct ManagerInner {
    registry: Mutex<Registry>,
    closing: watch::Sender<bool>,
}

impl Drop for ManagerInner {
    fn drop(&mut self) {
        self.closing.send_replace(true);
        let registry = self
            .registry
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for transfer in registry.transfers.values() {
            transfer.cancel();
        }
        for setup in registry.setups.values() {
            setup.task.abort();
        }
        for inner in registry.connections.values().filter_map(Weak::upgrade) {
            SshConnection::from_inner(inner).close_now();
        }
    }
}

/// Connection-scoped entry point for custom uploads such as journaled desktop transfers.
#[derive(Clone)]
pub struct UploadScheduler {
    owner: Weak<ManagerInner>,
    connection_id: ConnectionId,
}

impl UploadScheduler {
    /// Schedule an upload with application-specific progress, recovery or publication.
    /// The worker starts after admission to the same queue as [`SessionManager::start_upload`].
    /// Return the published byte count on success, or `Ok(None)` for a cooperative stop.
    pub fn start<F>(
        &self,
        upload: impl FnOnce(SshConnection) -> F + Send + 'static,
    ) -> Result<TransferHandle, SessionError>
    where
        F: Future<Output = Result<Option<u64>, TransferFailure>> + Send + 'static,
    {
        let inner = self.owner.upgrade().ok_or(SessionError::ShuttingDown)?;
        SessionManager { inner }.start_transfer(self.connection_id, true, upload)
    }
}

/// Cloneable application owner. The final manager drop cancels managed work and
/// closes even externally retained managed connections. Prefer explicit shutdown
/// while the runtime is alive to wait for transfer cancellation to finish.
#[derive(Clone)]
pub struct SessionManager {
    inner: Arc<ManagerInner>,
}

impl Default for SessionManager {
    fn default() -> Self {
        Self::new()
    }
}

impl SessionManager {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(ManagerInner {
                registry: Mutex::new(Registry::default()),
                closing: watch::channel(false).0,
            }),
        }
    }

    pub async fn connect(
        &self,
        config: SshConfig,
        auth: Authentication,
    ) -> Result<SshConnection, SessionError> {
        self.connect_with_reuse(config, auth, ConnectionReuse::Reuse)
            .await
    }

    pub async fn connect_with_reuse(
        &self,
        config: SshConfig,
        auth: Authentication,
        reuse: ConnectionReuse,
    ) -> Result<SshConnection, SessionError> {
        self.connect_with_options(
            config,
            auth,
            ConnectOptions {
                reuse,
                handler: None,
            },
        )
        .await
    }

    pub async fn connect_with_options(
        &self,
        mut config: SshConfig,
        mut auth: Authentication,
        options: ConnectOptions,
    ) -> Result<SshConnection, SessionError> {
        let reuse = options.reuse;
        locked(&self.inner.registry).ensure_running()?;
        let key = reuse_key(&mut config, &mut auth)?;
        let gate = if reuse == ConnectionReuse::Reuse {
            let mut registry = locked(&self.inner.registry);
            registry.ensure_running()?;
            registry.prune();
            let slot = registry.reuse.entry(key.clone()).or_default();
            let gate = slot
                .gate
                .upgrade()
                .unwrap_or_else(|| Arc::new(AsyncMutex::new(())));
            slot.gate = Arc::downgrade(&gate);
            Some(gate)
        } else {
            None
        };
        let _guard = if let Some(gate) = gate {
            let mut closing = self.inner.closing.subscribe();
            Some(tokio::select! {
                biased;
                _ = closing.wait_for(|closing| *closing) => return Err(SessionError::ShuttingDown),
                guard = gate.lock_owned() => guard,
            })
        } else {
            None
        };
        if reuse == ConnectionReuse::Reuse {
            let cached = {
                let registry = locked(&self.inner.registry);
                registry.ensure_running()?;
                registry
                    .reuse
                    .get(&key)
                    .and_then(|slot| slot.connection.upgrade())
                    .map(SshConnection::from_inner)
                    .filter(SshConnection::is_open)
                    // Leave room for the caller's terminal and a file channel;
                    // a full connection is replaced in the reuse slot.
                    .filter(|connection| connection.available_channels() >= REUSE_FREE_CHANNELS)
            };
            if let Some(connection) = cached {
                // A half-open transport still reports Connected until keepalives
                // expire. Only a transport that answers now is reused; otherwise
                // a fresh connection replaces it in the reuse slot. The stale one
                // is left to its keepalive so sibling channels are not cut early.
                match self.until_shutdown(connection.probe()).await {
                    Ok(()) => return Ok(connection),
                    Err(SessionError::ShuttingDown) => return Err(SessionError::ShuttingDown),
                    Err(_) => {}
                }
            }
        }
        let connection = self
            .create_connection(config, auth, options.handler)
            .await?;
        let mut registry = locked(&self.inner.registry);
        if registry.closed {
            connection.close_now();
            return Err(SessionError::ShuttingDown);
        }
        registry.prune();
        registry
            .connections
            .insert(connection.id(), connection.downgrade());
        if reuse == ConnectionReuse::Reuse {
            registry.reuse.entry(key).or_default().connection = connection.downgrade();
        }
        Ok(connection)
    }

    async fn create_connection(
        &self,
        config: SshConfig,
        auth: Authentication,
        handler: Option<Arc<dyn ConnectionHandler>>,
    ) -> Result<SshConnection, SessionError> {
        let mut waiter = {
            let mut registry = locked(&self.inner.registry);
            registry.ensure_running()?;
            let worker = tokio::spawn(SshConnection::connect_options(config, auth, handler));
            let id = worker.id();
            let (finished, receiver) = watch::channel(false);
            let setup = SetupHandle {
                task: worker.abort_handle(),
                finished: receiver,
            };
            let (sender, result) = oneshot::channel();
            let monitor = SetupMonitor {
                id,
                owner: Arc::downgrade(&self.inner),
                task: worker.abort_handle(),
                finished,
                result: Some(sender),
            };
            tokio::spawn(async move {
                monitor.finish(worker.await);
            });
            registry.setups.insert(id, setup.clone());
            SetupWaiter { setup, result }
        };
        let mut closing = self.inner.closing.subscribe();
        tokio::select! {
            biased;
            _ = closing.wait_for(|closing| *closing) => Err(SessionError::ShuttingDown),
            result = &mut waiter.result => result.map_err(|_| SshError::Closed)?,
        }
    }

    async fn until_shutdown<T>(
        &self,
        operation: impl Future<Output = Result<T, SshError>>,
    ) -> Result<T, SessionError> {
        let mut closing = self.inner.closing.subscribe();
        tokio::select! {
            biased;
            _ = closing.wait_for(|closing| *closing) => Err(SessionError::ShuttingDown),
            result = operation => result.map_err(SessionError::from),
        }
    }

    pub fn connection(&self, id: ConnectionId) -> Result<SshConnection, SessionError> {
        let mut registry = locked(&self.inner.registry);
        registry.ensure_running()?;
        registry.prune();
        registry
            .connections
            .get(&id)
            .and_then(Weak::upgrade)
            .map(SshConnection::from_inner)
            .ok_or(SessionError::ConnectionNotFound(id))
    }

    pub fn connections(&self) -> Vec<ConnectionSnapshot> {
        let mut registry = locked(&self.inner.registry);
        registry.prune();
        let mut snapshots: Vec<_> = registry
            .connections
            .iter()
            .filter_map(|(&id, weak)| {
                let connection = SshConnection::from_inner(weak.upgrade()?);
                Some(ConnectionSnapshot {
                    id,
                    state: connection.state(),
                })
            })
            .collect();
        snapshots.sort_by_key(|snapshot| snapshot.id);
        snapshots
    }

    pub async fn open_terminal(
        &self,
        connection_id: ConnectionId,
        options: TerminalOptions,
    ) -> Result<TerminalSession, SessionError> {
        let connection = self.connection(connection_id)?;
        let terminal = self
            .until_shutdown(connection.open_terminal(options))
            .await?;
        let mut registry = locked(&self.inner.registry);
        registry.ensure_running()?;
        registry.terminals.insert(terminal.id(), terminal.control());
        Ok(terminal)
    }

    pub fn writer(&self, id: TerminalId) -> Result<TerminalWriter, SessionError> {
        let mut registry = locked(&self.inner.registry);
        registry.ensure_running()?;
        registry.prune();
        registry
            .terminals
            .get(&id)
            .and_then(Weak::upgrade)
            .map(TerminalWriter::from_control)
            .ok_or(SessionError::TerminalNotFound(id))
    }

    pub fn terminals(&self) -> Vec<TerminalSnapshot> {
        let mut registry = locked(&self.inner.registry);
        registry.prune();
        let mut snapshots: Vec<_> = registry
            .terminals
            .iter()
            .filter_map(|(&id, weak)| {
                let control = weak.upgrade()?;
                Some(TerminalSnapshot {
                    id,
                    connection_id: control.connection_id(),
                    state: control.state(),
                })
            })
            .collect();
        snapshots.sort_by_key(|snapshot| snapshot.id);
        snapshots
    }

    pub async fn close_terminal(&self, id: TerminalId) -> Result<(), SessionError> {
        let control = {
            let mut registry = locked(&self.inner.registry);
            registry.ensure_running()?;
            registry
                .terminals
                .remove(&id)
                .and_then(|weak| weak.upgrade())
                .ok_or(SessionError::TerminalNotFound(id))?
        };
        control.close().await?;
        Ok(())
    }

    pub async fn open_sftp(
        &self,
        connection_id: ConnectionId,
    ) -> Result<SftpSession, SessionError> {
        let connection = self.connection(connection_id)?;
        let sftp = self.until_shutdown(connection.open_sftp()).await?;
        locked(&self.inner.registry).ensure_running()?;
        Ok(sftp)
    }

    /// Submit a file to this connection's FIFO queue. Up to two managed
    /// uploads run concurrently, each on its own SFTP channel.
    pub fn start_upload(
        &self,
        connection_id: ConnectionId,
        local_path: impl AsRef<Path>,
        remote_path: impl Into<String>,
        overwrite: Overwrite,
    ) -> Result<TransferHandle, SessionError> {
        let request = TransferRequest::Upload {
            local: local_path.as_ref().into(),
            remote: remote_path.into(),
            overwrite,
        };
        self.start_transfer(connection_id, true, move |connection| {
            request.run(connection)
        })
    }

    /// Access the shared upload queue without retaining the manager or its transport.
    pub fn upload_scheduler(&self, connection_id: ConnectionId) -> UploadScheduler {
        UploadScheduler {
            owner: Arc::downgrade(&self.inner),
            connection_id,
        }
    }

    pub fn start_download(
        &self,
        connection_id: ConnectionId,
        remote_path: impl Into<String>,
        local_path: impl AsRef<Path>,
        overwrite: Overwrite,
    ) -> Result<TransferHandle, SessionError> {
        let request = TransferRequest::Download {
            local: local_path.as_ref().into(),
            remote: remote_path.into(),
            overwrite,
        };
        self.start_transfer(connection_id, false, move |connection| {
            request.run(connection)
        })
    }

    fn start_transfer<F>(
        &self,
        connection_id: ConnectionId,
        upload: bool,
        run: impl FnOnce(SshConnection) -> F + Send + 'static,
    ) -> Result<TransferHandle, SessionError>
    where
        F: Future<Output = Result<Option<u64>, TransferFailure>> + Send + 'static,
    {
        let runtime = Handle::try_current().map_err(|_| SessionError::RuntimeUnavailable)?;
        let mut registry = locked(&self.inner.registry);
        registry.ensure_running()?;
        let connection = registry
            .connections
            .get(&connection_id)
            .and_then(Weak::upgrade)
            .map(SshConnection::from_inner)
            .ok_or(SessionError::ConnectionNotFound(connection_id))?;
        if !connection.is_open() {
            return Err(SshError::Closed.into());
        }
        let id = TransferId::next();
        let wait = if upload {
            registry.uploads.entry(connection_id).or_default().admit(id)
        } else {
            None
        };
        let (state, receiver) = watch::channel(if wait.is_some() {
            TransferState::Queued
        } else {
            TransferState::Running
        });
        let worker_state = state.clone();
        let worker = runtime.spawn(async move {
            if let Some(wait) = wait {
                wait.await.map_err(|_| SshError::Closed)?;
                worker_state.send_replace(TransferState::Running);
            }
            run(connection).await
        });
        let handle = TransferHandle {
            id,
            connection_id,
            state: receiver,
            task: worker.abort_handle(),
        };
        // Joining in a separate monitor publishes completion only after the
        // worker has dropped its channel, including on abort or panic.
        let monitor = TransferMonitor {
            id,
            upload_connection: upload.then_some(connection_id),
            owner: Arc::downgrade(&self.inner),
            task: worker.abort_handle(),
            state,
        };
        runtime.spawn(async move {
            let result = worker.await;
            monitor.finish(result);
        });
        registry.transfers.insert(id, handle.clone());
        Ok(handle)
    }

    /// Queued and running transfers. Completed states remain on retained handles.
    pub fn transfers(&self) -> Vec<TransferHandle> {
        let mut registry = locked(&self.inner.registry);
        registry.prune();
        let mut transfers: Vec<_> = registry.transfers.values().cloned().collect();
        transfers.sort_by_key(TransferHandle::id);
        transfers
    }

    /// Explicitly end every channel on this transport. This is not reconnect.
    pub async fn disconnect(&self, connection_id: ConnectionId) -> Result<(), SessionError> {
        self.connection(connection_id)?.disconnect().await?;
        Ok(())
    }

    /// Reject new work, cancel transfers and close transports, then wait for the
    /// cancelled workers to release resources. Safe to call more than once.
    pub async fn shutdown(&self) {
        let (connections, transfers, setups) = {
            let mut registry = locked(&self.inner.registry);
            registry.closed = true;
            self.inner.closing.send_replace(true);
            let connections: Vec<_> = registry
                .connections
                .values()
                .filter_map(Weak::upgrade)
                .map(SshConnection::from_inner)
                .collect();
            let transfers: Vec<_> = registry.transfers.values().cloned().collect();
            let setups: Vec<_> = registry.setups.values().cloned().collect();
            (connections, transfers, setups)
        };
        for setup in &setups {
            setup.task.abort();
        }
        for transfer in &transfers {
            transfer.cancel();
        }
        for connection in connections {
            connection.close_now();
        }
        for transfer in transfers {
            transfer.wait().await;
        }
        for mut setup in setups {
            let _ = setup.finished.wait_for(|finished| *finished).await;
        }
    }
}

#[derive(Clone)]
struct SetupHandle {
    task: AbortHandle,
    finished: watch::Receiver<bool>,
}

struct SetupWaiter {
    setup: SetupHandle,
    result: oneshot::Receiver<Result<SshConnection, SessionError>>,
}

impl Drop for SetupWaiter {
    fn drop(&mut self) {
        self.setup.task.abort();
    }
}

struct SetupMonitor {
    id: Id,
    owner: Weak<ManagerInner>,
    task: AbortHandle,
    finished: watch::Sender<bool>,
    result: Option<oneshot::Sender<Result<SshConnection, SessionError>>>,
}

impl SetupMonitor {
    fn finish(mut self, result: Result<Result<SshConnection, SshError>, JoinError>) {
        let result = match result {
            Ok(Ok(connection)) => {
                // Register before handing the lease to a possibly parked caller,
                // so shutdown can close even an unread successful setup result.
                if let Some(owner) = self.owner.upgrade() {
                    let mut registry = locked(&owner.registry);
                    if registry.closed {
                        connection.close_now();
                        Err(SessionError::ShuttingDown)
                    } else {
                        registry.prune();
                        registry
                            .connections
                            .insert(connection.id(), connection.downgrade());
                        Ok(connection)
                    }
                } else {
                    connection.close_now();
                    Err(SessionError::ShuttingDown)
                }
            }
            Ok(Err(error)) => Err(error.into()),
            Err(error) if error.is_cancelled() => Err(SessionError::ShuttingDown),
            Err(error) => Err(SshError::Task(error).into()),
        };
        if let Some(sender) = self.result.take() {
            let _ = sender.send(result);
        }
    }
}

impl Drop for SetupMonitor {
    fn drop(&mut self) {
        self.task.abort();
        self.finished.send_replace(true);
        if let Some(owner) = self.owner.upgrade() {
            locked(&owner.registry).setups.remove(&self.id);
        }
    }
}

enum TransferRequest {
    Upload {
        local: PathBuf,
        remote: String,
        overwrite: Overwrite,
    },
    Download {
        local: PathBuf,
        remote: String,
        overwrite: Overwrite,
    },
}

impl TransferRequest {
    async fn run(self, connection: SshConnection) -> Result<Option<u64>, TransferFailure> {
        let sftp = connection.open_sftp().await?;
        drop(connection);
        let result = match self {
            Self::Upload {
                local,
                remote,
                overwrite,
            } => sftp::upload_file(&sftp, local, remote, overwrite).await,
            Self::Download {
                local,
                remote,
                overwrite,
            } => sftp::download_file(&sftp, remote, local, overwrite).await,
        };
        drop(sftp);
        Ok(Some(result?))
    }
}

struct TransferMonitor {
    id: TransferId,
    upload_connection: Option<ConnectionId>,
    owner: Weak<ManagerInner>,
    task: AbortHandle,
    state: watch::Sender<TransferState>,
}

impl TransferMonitor {
    fn finish(&self, result: Result<Result<Option<u64>, TransferFailure>, JoinError>) {
        let state = match result {
            Ok(Ok(Some(bytes))) => TransferState::Completed { bytes },
            Ok(Ok(None)) => TransferState::Cancelled,
            Ok(Err(error)) => TransferState::Failed {
                error: Arc::new(error),
            },
            Err(error) if error.is_cancelled() => TransferState::Cancelled,
            Err(error) => TransferState::Failed {
                error: Arc::new(TransferFailure::Task(error.to_string())),
            },
        };
        self.state.send_replace(state);
    }
}

impl Drop for TransferMonitor {
    fn drop(&mut self) {
        self.task.abort();
        self.state.send_if_modified(|state| {
            if !state.is_finished() {
                *state = TransferState::Cancelled;
                true
            } else {
                false
            }
        });
        if let Some(owner) = self.owner.upgrade() {
            let mut registry = locked(&owner.registry);
            registry.transfers.remove(&self.id);
            let closed = registry.closed;
            if let Some(connection) = self.upload_connection
                && let Some(queue) = registry.uploads.get_mut(&connection)
            {
                queue.finish(self.id, closed);
                if queue.running == 0 && queue.waiting.is_empty() {
                    registry.uploads.remove(&connection);
                }
            }
        }
    }
}
