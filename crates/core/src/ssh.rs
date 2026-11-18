//! An authenticated SSH connection with one interactive PTY shell.
//!
//! Call these APIs within a Tokio runtime with I/O and time enabled. Read events
//! from the session while using a cloned [`TerminalWriter`] for input/resize.
//! Bytes are never decoded here: ANSI parsing and rendering belong to consumers.

use std::{
    collections::VecDeque,
    fmt,
    future::Future,
    net::Shutdown,
    path::PathBuf,
    sync::{Arc, OnceLock},
    time::Duration,
};

use russh::{
    Channel, ChannelMsg, ChannelReadHalf, ChannelWriteHalf, Disconnect, Sig, client,
    keys::{self, HashAlg, PrivateKeyWithHashAlg, PublicKeyOrCertificate, ssh_key::Fingerprint},
};
use tokio::{
    net::TcpStream,
    sync::{Mutex, oneshot, watch},
    time::timeout,
};

const SETUP_OUTPUT_LIMIT: usize = 1024 * 1024;
const DISCONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// Trust must be established out of band. No policy accepts arbitrary keys.
#[derive(Clone, Debug)]
pub enum HostKeyPolicy {
    /// Require a matching entry in this OpenSSH known_hosts file, including port.
    /// Unknown/changed keys and files containing marker entries (`@revoked`,
    /// `@cert-authority`, etc.) fail; the file is never modified.
    KnownHosts(PathBuf),
    /// Require the exact OpenSSH `SHA256:…` fingerprint of the server public key.
    Sha256Fingerprint(String),
}

/// Credentials for one authentication attempt. Debug output redacts secrets.
pub enum Authentication {
    Password(String),
    /// Load an OpenSSH/PEM private key off the async executor's worker thread.
    PrivateKey {
        path: PathBuf,
        passphrase: Option<String>,
    },
}

impl fmt::Debug for Authentication {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Password(_) => f.debug_tuple("Password").field(&"[REDACTED]").finish(),
            Self::PrivateKey { path, .. } => f
                .debug_struct("PrivateKey")
                .field("path", path)
                .field("passphrase", &"[REDACTED]")
                .finish(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct SshConfig {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub host_key: HostKeyPolicy,
    /// Bounds DNS, TCP, key exchange, authentication, and PTY/shell setup together.
    pub connect_timeout: Duration,
}

impl SshConfig {
    /// Use port 22 and a 15-second total setup deadline.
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
        }
    }

    fn validate(&self) -> Result<(), SshError> {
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
}

impl Default for TerminalOptions {
    fn default() -> Self {
        Self {
            term: "xterm-256color".into(),
            size: TerminalSize::default(),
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
    },
    #[error("SSH authentication rejected")]
    AuthenticationRejected,
    #[error("server rejected {0} request")]
    RequestRejected(&'static str),
    #[error("SSH session or input is closed")]
    Closed,
    #[error("SSH setup output exceeds the 1 MiB buffer limit")]
    SetupOutputLimit,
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

struct ClientHandler {
    host: String,
    port: u16,
    policy: HostKeyPolicy,
    closed: watch::Sender<bool>,
    terminal_channel: Arc<OnceLock<russh::ChannelId>>,
}

impl client::Handler for ClientHandler {
    type Error = SshError;

    async fn check_server_key(
        &mut self,
        server_key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let key = server_key.public_key();
        let fingerprint = key.fingerprint(HashAlg::Sha256).to_string();
        // CA/principal/validity verification is not part of these trust policies.
        let trusted = if server_key.certificate().is_some() {
            false
        } else {
            match &self.policy {
                HostKeyPolicy::Sha256Fingerprint(expected) => *expected == fingerprint,
                HostKeyPolicy::KnownHosts(path) => {
                    let (host, port, path) = (self.host.clone(), self.port, path.clone());
                    match tokio::task::spawn_blocking(move || {
                        // russh's known_hosts parser ignores OpenSSH markers,
                        // including revoked keys. Fail closed on these files
                        // rather than silently downgrading their trust policy.
                        let contents = std::fs::read_to_string(&path)?;
                        if contents
                            .lines()
                            .any(|line| line.trim_start().starts_with('@'))
                        {
                            return Ok(false);
                        }
                        keys::check_known_hosts_path(&host, port, &key, path)
                    })
                    .await?
                    {
                        Ok(trusted) => trusted,
                        Err(keys::Error::KeyChanged { .. }) => false,
                        Err(error) => return Err(error.into()),
                    }
                }
            }
        };
        if !trusted {
            return Err(SshError::HostKeyRejected {
                host: self.host.clone(),
                port: self.port,
                fingerprint,
            });
        }
        Ok(true)
    }

    async fn disconnected(
        &mut self,
        reason: client::DisconnectReason<Self::Error>,
    ) -> Result<(), Self::Error> {
        self.closed.send_replace(true);
        match reason {
            client::DisconnectReason::ReceivedDisconnect(_) => Ok(()),
            client::DisconnectReason::Error(error) => Err(error),
        }
    }

    async fn channel_close(
        &mut self,
        channel: russh::ChannelId,
        _: &mut client::Session,
    ) -> Result<(), Self::Error> {
        if self.terminal_channel.get() == Some(&channel) {
            self.closed.send_replace(true);
        }
        Ok(())
    }
}

/// Closes even when setup is cancelled, a session is dropped outside the runtime,
/// or a writer clone still holds russh's sender. No async Drop task is needed.
struct TransportGuard {
    socket: std::net::TcpStream,
    closed: watch::Sender<bool>,
}

impl Drop for TransportGuard {
    fn drop(&mut self) {
        self.closed.send_replace(true);
        let _ = self.socket.shutdown(Shutdown::Both);
    }
}

/// Cloneable input handle. Writes and EOF are serialized; resize is independent.
#[derive(Clone)]
pub struct TerminalWriter {
    channel: Arc<ChannelWriteHalf<client::Msg>>,
    closed: watch::Sender<bool>,
    input_eof: Arc<Mutex<bool>>,
}

impl TerminalWriter {
    fn ensure_open(&self) -> Result<(), SshError> {
        if *self.closed.borrow() {
            Err(SshError::Closed)
        } else {
            Ok(())
        }
    }

    async fn until_closed(
        &self,
        operation: impl Future<Output = Result<(), SshError>>,
    ) -> Result<(), SshError> {
        let mut closed = self.closed.subscribe();
        tokio::select! {
            biased;
            result = operation => result,
            _ = closed.wait_for(|closed| *closed) => Err(SshError::Closed),
        }
    }

    /// Send bytes unchanged, respecting SSH flow control. A large write may wait
    /// for the remote window; callers may apply their own operation timeout.
    pub async fn write(&self, bytes: &[u8]) -> Result<(), SshError> {
        self.until_closed(async {
            let eof = self.input_eof.lock().await;
            self.ensure_open()?;
            if *eof {
                return Err(SshError::Closed);
            }
            self.channel.data(bytes).await?;
            Ok(())
        })
        .await
    }

    pub async fn resize(&self, size: TerminalSize) -> Result<(), SshError> {
        size.validate()?;
        self.until_closed(async {
            self.ensure_open()?;
            self.channel
                .window_change(size.columns, size.rows, size.pixel_width, size.pixel_height)
                .await?;
            Ok(())
        })
        .await
    }

    /// Half-close input, idempotently. Output and exit events remain readable.
    pub async fn send_eof(&self) -> Result<(), SshError> {
        self.until_closed(async {
            let mut eof = self.input_eof.lock().await;
            if *eof {
                return Ok(());
            }
            self.ensure_open()?;
            self.channel.eof().await?;
            *eof = true;
            Ok(())
        })
        .await
    }
}

/// One SSH connection and one PTY shell. Dropping this value closes the TCP
/// connection immediately and invalidates all writer clones.
pub struct SshSession {
    connection: Arc<client::Handle<ClientHandler>>,
    channel_open_tasks: std::sync::Mutex<Vec<tokio::task::JoinHandle<()>>>,
    _transport: TransportGuard,
    reader: ChannelReadHalf,
    writer: TerminalWriter,
    pending: VecDeque<TerminalEvent>,
    finished: bool,
}

impl fmt::Debug for SshSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SshSession")
            .field("finished", &self.finished)
            .finish_non_exhaustive()
    }
}

impl SshSession {
    /// Return only after host verification, authentication, PTY and shell success.
    pub async fn connect(
        config: SshConfig,
        auth: Authentication,
        options: TerminalOptions,
    ) -> Result<Self, SshError> {
        config.validate()?;
        options.size.validate()?;
        if options.term.trim().is_empty() || options.term.contains('\0') {
            return Err(SshError::InvalidConfig(
                "terminal type must not be empty or contain NUL",
            ));
        }
        timeout(
            config.connect_timeout,
            Self::connect_inner(config, auth, options),
        )
        .await
        .map_err(|_| SshError::Timeout)?
    }

    async fn connect_inner(
        config: SshConfig,
        auth: Authentication,
        options: TerminalOptions,
    ) -> Result<Self, SshError> {
        let closed = watch::channel(false).0;
        let stream = TcpStream::connect((config.host.as_str(), config.port)).await?;
        let socket = stream.into_std()?;
        let transport = TransportGuard {
            socket: socket.try_clone()?,
            closed: closed.clone(),
        };
        let stream = TcpStream::from_std(socket)?;
        let terminal_channel = Arc::new(OnceLock::new());
        let handler = ClientHandler {
            host: config.host,
            port: config.port,
            policy: config.host_key,
            closed: closed.clone(),
            terminal_channel: terminal_channel.clone(),
        };
        let mut connection =
            client::connect_stream(Arc::new(client::Config::default()), stream, handler).await?;
        let authenticated = match auth {
            Authentication::Password(password) => {
                connection
                    .authenticate_password(config.username, password)
                    .await?
            }
            Authentication::PrivateKey { path, passphrase } => {
                let key = tokio::task::spawn_blocking(move || {
                    keys::load_secret_key(path, passphrase.as_deref())
                })
                .await??;
                let hash = connection.best_supported_rsa_hash().await?.flatten();
                connection
                    .authenticate_publickey(
                        config.username,
                        PrivateKeyWithHashAlg::new(Arc::new(key), hash),
                    )
                    .await?
            }
        };
        if !authenticated.success() {
            return Err(SshError::AuthenticationRejected);
        }
        let mut channel = connection.channel_open_session().await?;
        let _ = terminal_channel.set(channel.id());
        let mut pending = VecDeque::new();
        let mut buffered = 0;
        let size = options.size;
        channel
            .request_pty(
                true,
                &options.term,
                size.columns,
                size.rows,
                size.pixel_width,
                size.pixel_height,
                &[],
            )
            .await?;
        wait_success(&mut channel, "PTY", &mut pending, &mut buffered).await?;
        channel.request_shell(true).await?;
        wait_success(&mut channel, "shell", &mut pending, &mut buffered).await?;
        let (reader, channel) = channel.split();
        Ok(Self {
            connection: Arc::new(connection),
            channel_open_tasks: std::sync::Mutex::new(Vec::new()),
            _transport: transport,
            reader,
            writer: TerminalWriter {
                channel: Arc::new(channel),
                closed,
                input_eof: Arc::new(Mutex::new(false)),
            },
            pending,
            finished: false,
        })
    }

    pub fn writer(&self) -> TerminalWriter {
        self.writer.clone()
    }

    /// Open an independent SFTP channel using this connection's established
    /// authentication and host trust. Keep this SSH owner alive while using it.
    /// Closing SFTP does not close the terminal or other SFTP channels.
    pub async fn open_sftp(&self) -> Result<crate::sftp::SftpSession, SshError> {
        self.open_sftp_with_options(crate::sftp::SftpOptions::default())
            .await
    }

    /// Like [`Self::open_sftp`], with bounded subsystem setup and request times.
    /// Cancellation closes confirmed channels; late open confirmations are
    /// drained and closed while the Tokio runtime is alive.
    pub async fn open_sftp_with_options(
        &self,
        options: crate::sftp::SftpOptions,
    ) -> Result<crate::sftp::SftpSession, SshError> {
        options.validate()?;
        if self.connection.is_closed() {
            return Err(SshError::Closed);
        }
        timeout(options.setup_timeout, async {
            // russh ignores a late confirmation if its caller was cancelled.
            // An owned waiter retains the receiver; the guarded reply closes
            // the channel even if cancellation happens after oneshot delivery.
            let connection = self.connection.clone();
            let (sender, receiver) = oneshot::channel();
            let task = tokio::spawn(async move {
                let result = connection
                    .channel_open_session()
                    .await
                    .map(crate::sftp::PendingChannel::new);
                drop(connection);
                let _ = sender.send(result);
            });
            {
                let mut tasks = self
                    .channel_open_tasks
                    .lock()
                    .expect("channel task lock poisoned");
                tasks.retain(|task| !task.is_finished());
                tasks.push(task);
            }
            let channel = receiver.await.map_err(|_| SshError::Closed)??;
            crate::sftp::initialize(channel, options).await
        })
        .await
        .map_err(|_| SshError::Timeout)?
    }

    /// Read ordered bytes and lifecycle events. Cancellation is safe; EOF and
    /// exit status do not stop reads. A transport error is returned once, then
    /// subsequent reads return `None`. A graceful channel close emits `Closed`.
    pub async fn next_event(&mut self) -> Result<Option<TerminalEvent>, SshError> {
        if let Some(event) = self.pending.pop_front() {
            return Ok(Some(event));
        }
        if self.finished {
            return Ok(None);
        }
        loop {
            match self.reader.wait().await {
                Some(message) => {
                    if let Some(event) = terminal_event(message) {
                        if event == TerminalEvent::Closed {
                            self.finished = true;
                            self.writer.closed.send_replace(true);
                        }
                        return Ok(Some(event));
                    }
                }
                None => {
                    // Do not mark finished until the connection future resolves:
                    // cancelling this read must not swallow its transport error.
                    let result = self.wait_connection().await;
                    self.finished = true;
                    self.writer.closed.send_replace(true);
                    result?;
                    return Ok(Some(TerminalEvent::Closed));
                }
            }
        }
    }

    /// Consume the session, send SSH disconnect, and wait at most five seconds.
    /// The TCP transport is closed on success, error, timeout, or cancellation.
    pub async fn disconnect(mut self) -> Result<(), SshError> {
        self.writer.closed.send_replace(true);
        if self.connection.is_closed() {
            return Ok(());
        }
        timeout(DISCONNECT_TIMEOUT, async {
            self.connection
                .disconnect(Disconnect::ByApplication, "Terminal closed", "en")
                .await?;
            // russh reports its local disconnect path as Error::Disconnect even
            // after successfully flushing our SSH disconnect packet.
            match self.wait_connection().await {
                Ok(()) | Err(SshError::Ssh(russh::Error::Disconnect)) => Ok(()),
                Err(error) => Err(error),
            }
        })
        .await
        .map_err(|_| SshError::Timeout)??;
        Ok(())
    }

    /// Drain owned open waiters before polling the connection's join handle.
    /// Await the handles in place so cancelling next_event preserves the wait.
    async fn wait_connection(&mut self) -> Result<(), SshError> {
        let tasks = self
            .channel_open_tasks
            .get_mut()
            .expect("channel task lock poisoned");
        while let Some(task) = tasks.last_mut() {
            task.await?;
            tasks.pop();
        }
        Arc::get_mut(&mut self.connection)
            .expect("completed open tasks released the connection")
            .await
    }
}

async fn wait_success(
    channel: &mut Channel<client::Msg>,
    request: &'static str,
    pending: &mut VecDeque<TerminalEvent>,
    buffered: &mut usize,
) -> Result<(), SshError> {
    loop {
        match channel.wait().await {
            Some(ChannelMsg::Success) => return Ok(()),
            Some(ChannelMsg::Failure) => return Err(SshError::RequestRejected(request)),
            Some(ChannelMsg::Close) | None => return Err(SshError::Closed),
            Some(message) => {
                if let Some(event) = terminal_event(message) {
                    // Bound count as well as payload, including zero-length events.
                    *buffered += match &event {
                        TerminalEvent::Data(data) | TerminalEvent::ExtendedData { data, .. } => {
                            data.len() + 64
                        }
                        TerminalEvent::ExitSignal {
                            signal, message, ..
                        } => signal.len() + message.len() + 64,
                        _ => 64,
                    };
                    if *buffered > SETUP_OUTPUT_LIMIT {
                        return Err(SshError::SetupOutputLimit);
                    }
                    pending.push_back(event);
                }
            }
        }
    }
}

fn terminal_event(message: ChannelMsg) -> Option<TerminalEvent> {
    match message {
        ChannelMsg::Data { data } => Some(TerminalEvent::Data(data.to_vec())),
        ChannelMsg::ExtendedData { data, ext } => Some(TerminalEvent::ExtendedData {
            code: ext,
            data: data.to_vec(),
        }),
        ChannelMsg::Eof => Some(TerminalEvent::Eof),
        ChannelMsg::Close => Some(TerminalEvent::Closed),
        ChannelMsg::ExitStatus { exit_status } => Some(TerminalEvent::ExitStatus(exit_status)),
        ChannelMsg::ExitSignal {
            signal_name,
            core_dumped,
            error_message,
            ..
        } => Some(TerminalEvent::ExitSignal {
            signal: signal_name_string(signal_name),
            core_dumped,
            message: error_message,
        }),
        _ => None,
    }
}

fn signal_name_string(signal: Sig) -> String {
    match signal {
        Sig::ABRT => "ABRT",
        Sig::ALRM => "ALRM",
        Sig::FPE => "FPE",
        Sig::HUP => "HUP",
        Sig::ILL => "ILL",
        Sig::INT => "INT",
        Sig::KILL => "KILL",
        Sig::PIPE => "PIPE",
        Sig::QUIT => "QUIT",
        Sig::SEGV => "SEGV",
        Sig::TERM => "TERM",
        Sig::USR1 => "USR1",
        Sig::Custom(name) => return name,
    }
    .into()
}
