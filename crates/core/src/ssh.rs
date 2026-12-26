//! Authenticated SSH transports and independently owned terminal channels.
//!
//! The application supplies the Tokio runtime. Terminal emulation and rendering
//! stay outside core; all terminal events preserve ordered raw bytes.

mod auth;
mod error_kind;
mod interaction;
pub use auth::Authentication;
mod terminal;
mod transport;
mod trust;
pub use crate::ids::{ConnectionId, TerminalId};
pub use error_kind::SshErrorKind;
pub use interaction::{
    AuthenticationChallenge, AuthenticationPrompt, ConnectionHandler, InteractionFuture,
};
pub(crate) use terminal::TerminalControl;
pub use terminal::{TerminalSession, TerminalWriter};
pub use trust::{HostKeyDecision, HostKeyPolicy, HostKeyPrompt, HostKeyRejection};

use russh::{
    Channel, ChannelId, Disconnect, client,
    keys::{self, HashAlg, PublicKeyOrCertificate, ssh_key::Fingerprint},
};
use std::{
    collections::{HashMap, VecDeque},
    fmt,
    net::Shutdown,
    sync::{
        Arc, Mutex as StdMutex, OnceLock, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{
    net::TcpStream,
    runtime::Handle,
    sync::{OwnedSemaphorePermit, Semaphore, TryAcquireError, oneshot, watch},
    time::timeout,
};

const SETUP_OUTPUT_LIMIT: usize = 1024 * 1024;
const DISCONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// Channels (terminals and SFTP) one connection keeps open at once. This is
/// OpenSSH's default `MaxSessions`; a server rejects session channels beyond it.
pub const CHANNELS_PER_CONNECTION: usize = 10;
/// Upper bound for confirming that an idle transport still answers.
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// SSH-level silent-peer detection. Incoming traffic also proves liveness.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct KeepaliveConfig {
    pub interval: Duration,
    pub max_missed: usize,
}

impl Default for KeepaliveConfig {
    /// Probe after 15 seconds of silence; fail after three unanswered probes.
    fn default() -> Self {
        Self {
            interval: Duration::from_secs(15),
            max_missed: 3,
        }
    }
}

impl KeepaliveConfig {
    fn write_timeout(&self) -> Result<Duration, SshError> {
        let invalid = || {
            SshError::InvalidConfig(
                "keepalive requires nonzero, representable interval and max_missed",
            )
        };
        if self.interval.is_zero() || self.max_missed == 0 {
            return Err(invalid());
        }
        let attempts = u32::try_from(self.max_missed)
            .ok()
            .and_then(|count| count.checked_add(1))
            .ok_or_else(invalid)?;
        let timeout = self.interval.checked_mul(attempts).ok_or_else(invalid)?;
        std::time::Instant::now()
            .checked_add(timeout)
            .ok_or_else(invalid)?;
        Ok(timeout)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SshConfig {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub host_key: HostKeyPolicy,
    /// Bounds connection setup (DNS through authentication), and separately each
    /// terminal's PTY/shell setup. Legacy SshSession uses one combined deadline.
    pub connect_timeout: Duration,
    /// [`KeepaliveConfig::default`] unless set to `None`. SSH keepalives detect a
    /// silent peer or half-open TCP connection (sleep, network change, NAT expiry);
    /// failure ends this connection and never triggers reconnection.
    pub keepalive: Option<KeepaliveConfig>,
}

impl SshConfig {
    /// Use port 22, a 15-second total setup deadline and default keepalives.
    pub fn new(
        host: impl Into<String>,
        username: impl Into<String>,
        host_key: HostKeyPolicy,
    ) -> Self {
        Self {
            host: host.into(),
            port: 22,
            username: username.into(),
            host_key,
            connect_timeout: Duration::from_secs(15),
            keepalive: Some(KeepaliveConfig::default()),
        }
    }

    pub(crate) fn validate(&self) -> Result<(), SshError> {
        if self.host.trim().is_empty() || self.host.contains('\0') {
            return Err(SshError::InvalidConfig(
                "host must not be empty or contain NUL",
            ));
        }
        if self.username.trim().is_empty() || self.username.contains('\0') {
            return Err(SshError::InvalidConfig(
                "username must not be empty or contain NUL",
            ));
        }
        if self.port == 0 {
            return Err(SshError::InvalidConfig("port must be nonzero"));
        }
        if self.connect_timeout.is_zero() {
            return Err(SshError::InvalidConfig("connect timeout must be nonzero"));
        }
        if let Some(keepalive) = &self.keepalive {
            keepalive.write_timeout()?;
        }
        if let HostKeyPolicy::Sha256Fingerprint(expected) = &self.host_key {
            let fingerprint = expected
                .parse::<Fingerprint>()
                .map_err(|_| SshError::InvalidConfig("invalid SHA-256 host fingerprint"))?;
            if fingerprint.algorithm() != HashAlg::Sha256 {
                return Err(SshError::InvalidConfig("host fingerprint must use SHA-256"));
            }
        }
        Ok(())
    }
}

/// Character dimensions must be nonzero. Pixel dimensions may be zero (unknown).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TerminalSize {
    pub columns: u32,
    pub rows: u32,
    pub pixel_width: u32,
    pub pixel_height: u32,
}

impl Default for TerminalSize {
    fn default() -> Self {
        Self {
            columns: 80,
            rows: 24,
            pixel_width: 0,
            pixel_height: 0,
        }
    }
}

impl TerminalSize {
    fn validate(self) -> Result<(), SshError> {
        if self.columns == 0 || self.rows == 0 {
            return Err(SshError::InvalidConfig(
                "terminal columns and rows must be nonzero",
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct TerminalOptions {
    pub term: String,
    pub size: TerminalSize,
    /// Runs in the PTY in place of the user's login shell. The server passes it to
    /// that shell to parse, so quote it for any shell the user might have.
    pub command: Option<String>,
}

impl Default for TerminalOptions {
    fn default() -> Self {
        Self {
            term: "xterm-256color".into(),
            size: TerminalSize::default(),
            command: None,
        }
    }
}

/// Ordered channel events. EOF/exit status do not imply that output has ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TerminalEvent {
    Data(Vec<u8>),
    /// SSH extended data (code 1 conventionally denotes stderr).
    ExtendedData {
        code: u32,
        data: Vec<u8>,
    },
    Eof,
    ExitStatus(u32),
    ExitSignal {
        signal: String,
        core_dumped: bool,
        message: String,
    },
    /// Remote channel close. This is emitted once, followed by `None`.
    Closed,
}

#[derive(Debug, thiserror::Error)]
pub enum SshError {
    #[error("invalid SSH configuration: {0}")]
    InvalidConfig(&'static str),
    #[error("SSH setup or disconnect timed out")]
    Timeout,
    #[error("server key rejected for {host}:{port} (presented {fingerprint})")]
    HostKeyRejected {
        host: String,
        port: u16,
        fingerprint: String,
        reason: HostKeyRejection,
    },
    #[error("SSH setup requires an interaction handler")]
    InteractionRequired,
    #[error("SSH authentication was cancelled by the interaction handler")]
    AuthenticationCancelled,
    #[error("SSH authentication expected {expected} answers, received {received}")]
    InvalidAuthenticationResponse { expected: usize, received: usize },
    #[error("SSH authentication challenge exceeds the interaction limits")]
    AuthenticationLimit,
    #[error("SSH agent has no matching plain-key identity")]
    AgentIdentityUnavailable,
    #[error("unsupported platform: {0}")]
    UnsupportedPlatform(&'static str),
    #[error(transparent)]
    Agent(#[from] russh::AgentAuthError),
    #[error("SSH authentication rejected")]
    AuthenticationRejected,
    #[error("server rejected {0} request")]
    RequestRejected(&'static str),
    #[error("SSH session or input is closed")]
    Closed,
    #[error(
        "this SSH connection already has {CHANNELS_PER_CONNECTION} open channels; close a terminal or transfer, or open a new connection"
    )]
    ChannelLimit,
    #[error("SSH connection lost: {message}")]
    ConnectionLost { message: String },
    #[error("SSH setup output exceeds the 1 MiB buffer limit")]
    SetupOutputLimit,
    #[error("SSH terminal output exceeds the 1 MiB buffer limit")]
    TerminalOutputLimit,
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Ssh(#[from] russh::Error),
    #[error(transparent)]
    Key(#[from] keys::Error),
    #[error(transparent)]
    Task(#[from] tokio::task::JoinError),
    #[error(transparent)]
    Sftp(#[from] crate::sftp::SftpError),
}

impl SshError {
    pub fn kind(&self) -> SshErrorKind {
        match self {
            Self::Timeout => SshErrorKind::Timeout,
            Self::HostKeyRejected { .. } => SshErrorKind::HostKeyRejected,
            Self::AuthenticationRejected => SshErrorKind::AuthenticationRejected,
            _ => SshErrorKind::Generic,
        }
    }
}

struct ClientHandler {
    policy: HostKeyPolicy,
    signals: Arc<ConnectionSignals>,
    interaction: Option<Arc<dyn ConnectionHandler>>,
}

impl client::Handler for ClientHandler {
    type Error = SshError;

    async fn check_server_key(
        &mut self,
        server_key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        // russh asks about trust during initial key exchange. The callback is
        // setup-only: retaining it for the transport lifetime could retain UI
        // owners or application credential buffers after login has completed.
        let interaction = self.interaction.take();
        let mut state = self.signals.state.subscribe();
        tokio::select! {
            biased;
            _ = state.wait_for(|state| !matches!(state, ConnectionState::Connecting | ConnectionState::Connected)) => Err(SshError::Closed),
            result = trust::verify(&self.signals.host, self.signals.port, &self.policy, server_key, interaction.as_ref()) => {
                if matches!(result, Ok(true)) {
                    self.signals.verified_fingerprint.get_or_init(||
                        server_key.public_key().fingerprint(HashAlg::Sha256).to_string()
                    );
                }
                result
            },
        }
    }

    async fn disconnected(
        &mut self,
        reason: client::DisconnectReason<Self::Error>,
    ) -> Result<(), Self::Error> {
        if self.signals.closing.load(Ordering::Acquire) {
            self.signals.end(ConnectionState::Disconnected);
            return Ok(());
        }
        match reason {
            client::DisconnectReason::ReceivedDisconnect(reason) => {
                self.signals.end(ConnectionState::Failed {
                    message: format!("server disconnected: {reason:?}"),
                });
                Ok(())
            }
            client::DisconnectReason::Error(error) => {
                self.signals.end(ConnectionState::Failed {
                    message: error.to_string(),
                });
                Err(error)
            }
        }
    }

    async fn channel_close(
        &mut self,
        channel: ChannelId,
        _: &mut client::Session,
    ) -> Result<(), Self::Error> {
        let terminal = locked(&self.signals.terminals)
            .remove(&channel)
            .and_then(|weak| weak.upgrade());
        if let Some(terminal) = terminal {
            terminal.retire(TerminalState::Closed);
        }
        Ok(())
    }
}

impl Drop for ClientHandler {
    fn drop(&mut self) {
        if self.signals.closing.load(Ordering::Acquire) {
            self.signals.end(ConnectionState::Disconnected);
        } else {
            self.signals.end(ConnectionState::Failed {
                message: "SSH transport stopped".into(),
            });
        }
    }
}

/// Connection state is observable without polling a terminal's output.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConnectionState {
    Connecting,
    Connected,
    Disconnected,
    Failed { message: String },
}

/// Per-terminal state. A sibling channel closing does not change this value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TerminalState {
    Open,
    Closed,
    Failed { message: String },
}

pub(crate) fn locked<T>(mutex: &StdMutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

struct ConnectionSignals {
    host: String,
    port: u16,
    username: String,
    verified_fingerprint: OnceLock<String>,
    state: watch::Sender<ConnectionState>,
    closing: AtomicBool,
    terminals: StdMutex<HashMap<ChannelId, Weak<terminal::ChannelSignals>>>,
}

impl ConnectionSignals {
    fn close_terminals(&self, state: TerminalState) {
        let terminals: Vec<_> = locked(&self.terminals)
            .drain()
            .filter_map(|(_, weak)| weak.upgrade())
            .collect();
        for terminal in terminals {
            terminal.retire(state.clone());
        }
    }

    fn end(&self, state: ConnectionState) {
        self.state.send_if_modified(|current| {
            if matches!(
                current,
                ConnectionState::Connecting | ConnectionState::Connected
            ) {
                *current = state.clone();
                true
            } else {
                false
            }
        });
        let state = self.state.borrow().clone();
        let terminal_state = match state {
            ConnectionState::Failed { message } => TerminalState::Failed { message },
            _ => TerminalState::Closed,
        };
        self.close_terminals(terminal_state);
    }
}

struct TransportGuard {
    socket: std::net::TcpStream,
    signals: Arc<ConnectionSignals>,
}

impl TransportGuard {
    fn close(&self) {
        self.signals.closing.store(true, Ordering::Release);
        let _ = self.socket.shutdown(Shutdown::Both);
        self.signals.end(ConnectionState::Disconnected);
    }
}

impl Drop for TransportGuard {
    fn drop(&mut self) {
        self.close();
    }
}

pub(crate) struct ConnectionInner {
    id: ConnectionId,
    connection: Arc<client::Handle<ClientHandler>>,
    signals: Arc<ConnectionSignals>,
    transport: TransportGuard,
    setup_timeout: Duration,
    channel_open_tasks: StdMutex<Vec<tokio::task::JoinHandle<()>>>,
    /// One permit per open channel; held until that channel is retired.
    channels: Arc<Semaphore>,
}

impl ConnectionInner {
    fn is_open(&self) -> bool {
        !self.signals.closing.load(Ordering::Acquire)
            && *self.signals.state.borrow() == ConnectionState::Connected
            && !self.connection.is_closed()
    }
}

impl Drop for ConnectionInner {
    fn drop(&mut self) {
        self.transport.close();
        for task in locked(&self.channel_open_tasks).drain(..) {
            task.abort();
        }
    }
}

/// One backend user's lease on an authenticated transport. Clones and active
/// channels retain it. The final user dropping closes TCP; no idle pool exists.
#[derive(Clone)]
pub struct SshConnection {
    pub(crate) inner: Arc<ConnectionInner>,
}

impl fmt::Debug for SshConnection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SshConnection")
            .field("id", &self.id())
            .field("state", &self.state())
            .finish()
    }
}

impl SshConnection {
    /// Connect and authenticate without requesting a terminal or SFTP channel.
    pub async fn connect(config: SshConfig, auth: Authentication) -> Result<Self, SshError> {
        Self::connect_options(config, auth, None).await
    }

    /// Connect with an application-owned asynchronous trust/authentication handler.
    pub async fn connect_with_handler(
        config: SshConfig,
        auth: Authentication,
        handler: Arc<dyn ConnectionHandler>,
    ) -> Result<Self, SshError> {
        Self::connect_options(config, auth, Some(handler)).await
    }

    pub(crate) async fn connect_options(
        config: SshConfig,
        mut auth: Authentication,
        handler: Option<Arc<dyn ConnectionHandler>>,
    ) -> Result<Self, SshError> {
        config.validate()?;
        auth.normalize()?;
        timeout(
            config.connect_timeout,
            Self::connect_inner(config, auth, handler),
        )
        .await
        .map_err(|_| SshError::Timeout)?
    }

    async fn connect_inner(
        config: SshConfig,
        auth: Authentication,
        interaction: Option<Arc<dyn ConnectionHandler>>,
    ) -> Result<Self, SshError> {
        let signals = Arc::new(ConnectionSignals {
            host: config.host,
            port: config.port,
            username: config.username,
            verified_fingerprint: OnceLock::new(),
            state: watch::channel(ConnectionState::Connecting).0,
            closing: AtomicBool::new(false),
            terminals: StdMutex::new(HashMap::new()),
        });
        let stream = TcpStream::connect((signals.host.as_str(), signals.port)).await?;
        // Interactive keystrokes are small packets; Nagle's algorithm would hold
        // each one until the previous is acknowledged. russh sets this only in
        // `client::connect`, which cannot hand back the socket used below.
        stream.set_nodelay(true)?;
        let socket = stream.into_std()?;
        let transport = TransportGuard {
            socket: socket.try_clone()?,
            signals: signals.clone(),
        };
        let active = Arc::new(AtomicBool::new(false));
        let write_timeout = config
            .keepalive
            .as_ref()
            .map(KeepaliveConfig::write_timeout)
            .transpose()?;
        let stream = transport::EstablishedStream::new(
            TcpStream::from_std(socket)?,
            active.clone(),
            write_timeout,
        );
        let handler = ClientHandler {
            policy: config.host_key,
            signals: signals.clone(),
            interaction: interaction.clone(),
        };
        let mut client_config = client::Config::default();
        if let Some(keepalive) = config.keepalive {
            client_config.keepalive_interval = Some(keepalive.interval);
            client_config.keepalive_max = keepalive.max_missed;
        }
        let mut connection =
            client::connect_stream(Arc::new(client_config), stream, handler).await?;
        auth::authenticate(
            &mut connection,
            &signals.username,
            auth,
            interaction.as_ref(),
        )
        .await?;
        active.store(true, Ordering::Release);
        signals.state.send_if_modified(|state| {
            if *state == ConnectionState::Connecting {
                *state = ConnectionState::Connected;
                true
            } else {
                false
            }
        });
        if *signals.state.borrow() != ConnectionState::Connected {
            return Err(SshError::Closed);
        }
        Ok(Self {
            inner: Arc::new(ConnectionInner {
                id: ConnectionId::next(),
                connection: Arc::new(connection),
                signals,
                transport,
                setup_timeout: config.connect_timeout,
                channel_open_tasks: StdMutex::new(Vec::new()),
                channels: Arc::new(Semaphore::new(CHANNELS_PER_CONNECTION)),
            }),
        })
    }

    /// Match the exact host, port and account used to establish this transport.
    /// Use `server_fingerprint` for the verified host key.
    pub fn matches_endpoint(&self, host: &str, port: u16, username: &str) -> bool {
        let signals = &self.inner.signals;
        signals.host == host && signals.port == port && signals.username == username
    }

    /// SHA-256 fingerprint accepted during this connection's initial key exchange.
    pub fn server_fingerprint(&self) -> &str {
        self.inner
            .signals
            .verified_fingerprint
            .get()
            .expect("authenticated transport has a verified host key")
    }

    pub fn id(&self) -> ConnectionId {
        self.inner.id
    }
    pub fn state(&self) -> ConnectionState {
        self.inner.signals.state.borrow().clone()
    }
    pub fn subscribe(&self) -> watch::Receiver<ConnectionState> {
        self.inner.signals.state.subscribe()
    }
    pub fn is_open(&self) -> bool {
        self.inner.is_open()
    }

    pub async fn open_terminal(
        &self,
        options: TerminalOptions,
    ) -> Result<TerminalSession, SshError> {
        TerminalSession::open(self, options).await
    }

    pub async fn open_sftp(&self) -> Result<crate::sftp::SftpSession, SshError> {
        self.open_sftp_with_options(crate::sftp::SftpOptions::default())
            .await
    }

    pub async fn open_sftp_with_options(
        &self,
        options: crate::sftp::SftpOptions,
    ) -> Result<crate::sftp::SftpSession, SshError> {
        crate::sftp::SftpSession::open_on(self, &options).await
    }

    /// Open a dedicated SFTP channel for one resumable upload task.
    pub async fn open_upload(&self) -> Result<crate::sftp::UploadSession, SshError> {
        self.open_upload_with_options(crate::sftp::SftpOptions::default())
            .await
    }

    pub async fn open_upload_with_options(
        &self,
        options: crate::sftp::SftpOptions,
    ) -> Result<crate::sftp::UploadSession, SshError> {
        crate::sftp::UploadSession::open(self, options).await
    }

    /// Channels that can still be opened before reaching [`CHANNELS_PER_CONNECTION`].
    pub fn available_channels(&self) -> usize {
        self.inner.channels.available_permits()
    }

    /// Reserve a channel slot now, failing if the connection is full.
    pub(crate) fn try_reserve_channel(&self) -> Result<OwnedSemaphorePermit, SshError> {
        if !self.is_open() {
            return Err(SshError::Closed);
        }
        self.inner
            .channels
            .clone()
            .try_acquire_owned()
            .map_err(|error| match error {
                TryAcquireError::NoPermits => SshError::ChannelLimit,
                TryAcquireError::Closed => SshError::Closed,
            })
    }

    /// Wait in FIFO order for a channel slot, or until the connection ends.
    pub(crate) async fn reserve_channel(&self) -> Result<OwnedSemaphorePermit, SshError> {
        let mut state = self.subscribe();
        tokio::select! {
            biased;
            _ = state.wait_for(|state| *state != ConnectionState::Connected) => Err(SshError::Closed),
            permit = self.inner.channels.clone().acquire_owned() => {
                permit.map_err(|_| SshError::Closed)
            }
        }
    }

    pub(crate) async fn open_channel(
        &self,
        permit: OwnedSemaphorePermit,
    ) -> Result<PendingChannel, SshError> {
        if !self.is_open() {
            return Err(SshError::Closed);
        }
        let connection = self.inner.connection.clone();
        let (sender, receiver) = oneshot::channel();
        let task = tokio::spawn(async move {
            let result = connection
                .channel_open_session()
                .await
                .map(PendingChannel::new);
            let _ = sender.send(result);
        });
        {
            let mut tasks = locked(&self.inner.channel_open_tasks);
            tasks.retain(|task| !task.is_finished());
            tasks.push(task);
        }
        let mut pending = receiver.await.map_err(|_| SshError::Closed)??;
        pending.permit = Some(permit);
        Ok(pending)
    }

    /// Disconnect every channel. Cancellation/timeout still closes the transport.
    pub async fn disconnect(&self) -> Result<(), SshError> {
        struct CloseOnDrop<'a>(&'a SshConnection);
        impl Drop for CloseOnDrop<'_> {
            fn drop(&mut self) {
                self.0.close_now();
            }
        }
        let _close = CloseOnDrop(self);
        if matches!(
            self.state(),
            ConnectionState::Disconnected | ConnectionState::Failed { .. }
        ) {
            return Ok(());
        }
        let already_closing = self.inner.signals.closing.swap(true, Ordering::AcqRel);
        self.inner.signals.close_terminals(TerminalState::Closed);
        timeout(DISCONNECT_TIMEOUT, async {
            if !already_closing && !self.inner.connection.is_closed() {
                self.inner
                    .connection
                    .disconnect(Disconnect::ByApplication, "Connection closed", "en")
                    .await?;
            }
            let mut state = self.subscribe();
            state
                .wait_for(|state| {
                    !matches!(
                        state,
                        ConnectionState::Connecting | ConnectionState::Connected
                    )
                })
                .await
                .map_err(|_| SshError::Closed)?;
            Ok::<_, SshError>(())
        })
        .await
        .map_err(|_| SshError::Timeout)?
    }

    /// Confirm the peer still answers before handing out an idle transport.
    /// Keepalives detect a dead peer only after several intervals.
    pub(crate) async fn probe(&self) -> Result<(), SshError> {
        let limit = self.inner.setup_timeout.min(PROBE_TIMEOUT);
        timeout(limit, self.inner.connection.send_ping())
            .await
            .map_err(|_| SshError::Timeout)??;
        // A closed transport also completes the ping without a reply.
        if self.is_open() {
            Ok(())
        } else {
            Err(SshError::Closed)
        }
    }

    pub(crate) fn close_now(&self) {
        self.inner.transport.close();
    }
    pub(crate) fn downgrade(&self) -> Weak<ConnectionInner> {
        Arc::downgrade(&self.inner)
    }
    pub(crate) fn from_inner(inner: Arc<ConnectionInner>) -> Self {
        Self { inner }
    }
}

/// Independently retireable SFTP channel lease; retirement also works while the
/// public SFTP owner remains alive after close, timeout or cancellation.
#[derive(Clone)]
pub(crate) struct ConnectionLease {
    inner: watch::Sender<Option<Arc<ConnectionInner>>>,
    id: ConnectionId,
}

impl ConnectionLease {
    pub(crate) fn new(inner: Arc<ConnectionInner>) -> Self {
        Self {
            id: inner.id,
            inner: watch::Sender::new(Some(inner)),
        }
    }
    pub(crate) fn retire(&self) {
        self.inner.send_replace(None);
    }
    pub(crate) fn id(&self) -> ConnectionId {
        self.id
    }
}

pub(crate) struct PendingChannel {
    pub(crate) channel: Option<Channel<client::Msg>>,
    /// The channel's slot in the connection budget. Its owner releases it when
    /// the channel ends; dropping an unconverted channel releases it here.
    pub(crate) permit: Option<OwnedSemaphorePermit>,
    runtime: Handle,
}

impl PendingChannel {
    fn new(channel: Channel<client::Msg>) -> Self {
        Self {
            channel: Some(channel),
            permit: None,
            runtime: Handle::current(),
        }
    }
}

impl Drop for PendingChannel {
    fn drop(&mut self) {
        if let Some(channel) = self.channel.take() {
            self.runtime.spawn(async move {
                let _ = timeout(DISCONNECT_TIMEOUT, channel.close()).await;
            });
        }
    }
}

/// Legacy combined connection/terminal owner. Its drop/disconnect intentionally
/// ends all channels, preserving the original API contract. New code should use
/// `SshConnection` and `TerminalSession` for independent lifetimes.
#[derive(Debug)]
pub struct SshSession {
    connection: SshConnection,
    terminal: TerminalSession,
}

impl SshSession {
    pub async fn connect(
        config: SshConfig,
        auth: Authentication,
        options: TerminalOptions,
    ) -> Result<Self, SshError> {
        config.validate()?;
        terminal::validate_options(&options)?;
        timeout(config.connect_timeout, async {
            let connection = SshConnection::connect(config, auth).await?;
            let terminal = connection.open_terminal(options).await?;
            Ok(Self {
                connection,
                terminal,
            })
        })
        .await
        .map_err(|_| SshError::Timeout)?
    }
    pub fn writer(&self) -> TerminalWriter {
        self.terminal.writer()
    }
    pub async fn next_event(&mut self) -> Result<Option<TerminalEvent>, SshError> {
        self.terminal.next_event().await
    }
    pub async fn open_sftp(&self) -> Result<crate::sftp::SftpSession, SshError> {
        self.connection.open_sftp().await
    }
    pub async fn open_sftp_with_options(
        &self,
        options: crate::sftp::SftpOptions,
    ) -> Result<crate::sftp::SftpSession, SshError> {
        self.connection.open_sftp_with_options(options).await
    }
    pub async fn open_upload(&self) -> Result<crate::sftp::UploadSession, SshError> {
        self.connection.open_upload().await
    }
    pub async fn open_upload_with_options(
        &self,
        options: crate::sftp::SftpOptions,
    ) -> Result<crate::sftp::UploadSession, SshError> {
        self.connection.open_upload_with_options(options).await
    }
    pub async fn disconnect(self) -> Result<(), SshError> {
        self.connection.disconnect().await
    }
}

impl Drop for SshSession {
    fn drop(&mut self) {
        self.connection.close_now();
    }
}
