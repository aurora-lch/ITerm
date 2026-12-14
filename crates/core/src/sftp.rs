//! SFTP v3 channels on an authenticated [`crate::ssh::SshConnection`].
//!
//! The lifecycle-managed [`SftpSession`] provides async directory, metadata and file
//! operations. Each active SFTP channel retains its own transport lease. The
//! application owns the Tokio runtime. The legacy [`crate::ssh::SshSession`]
//! wrapper still disconnects all channels when it is dropped.

use std::{
    future::Future,
    ops::Deref,
    path::Path,
    pin::Pin,
    sync::{
        Arc, Mutex as StdMutex,
        atomic::{AtomicU64, Ordering},
    },
    task::{Context, Poll},
    time::Duration,
};

use russh::ChannelMsg;
use tokio::{
    fs::OpenOptions,
    io::{self, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf},
    task::{AbortHandle, JoinHandle},
};

use crate::ssh::{ConnectionId, ConnectionLease, SshConnection, SshError, locked};

mod download;
use download::download_with_destination;

mod download_checkpoint;
pub use download_checkpoint::{
    DownloadCheckpoint, DownloadOutcome, DownloadStart, download_resumable,
};

mod upload_session;
pub use upload_session::UploadSession;

mod resumable;
pub use resumable::{UploadLayout, UploadStart};

pub use russh_sftp::{
    client::{error::Error as SftpError, fs},
    protocol,
};

/// One independently closable SFTP channel. Dereferences to russh-sftp's client
/// for its filesystem API. Keep this owner alive while using remote file handles.
pub struct SftpSession {
    inner: russh_sftp::client::SftpSession,
    transport: Transport,
    deadlines: Deadlines,
}

impl Deref for SftpSession {
    type Target = russh_sftp::client::SftpSession;

    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

impl SftpSession {
    pub(crate) async fn open_on(
        connection: &SshConnection,
        options: &SftpOptions,
    ) -> Result<Self, SshError> {
        let deadlines = Deadlines::new(options);
        options
            .open_client(connection, |stream, config, transport| async move {
                let inner =
                    russh_sftp::client::SftpSession::new_with_config(stream, config).await?;
                Ok(Self {
                    inner,
                    transport,
                    deadlines,
                })
            })
            .await
    }

    /// Stream with stall deadlines. While the guard lives, requests sent on
    /// this session use the upstream backstop rather than a send-time timer.
    fn pipeline(&self) -> Pipeline<'_> {
        let mut active = locked(&self.deadlines.active);
        if *active == 0 {
            self.inner.set_timeout(self.deadlines.backstop_secs);
        }
        *active += 1;
        Pipeline(self)
    }

    pub fn connection_id(&self) -> ConnectionId {
        self.transport.lease.id()
    }

    /// Close this SFTP channel even when a peer has stopped consuming data.
    /// Other SFTP channels and the owning SSH terminal remain independent.
    pub async fn close(&self) -> Result<(), SftpError> {
        // Retire even if this CLOSE is cancelled or the peer stops reading.
        let _retire = RetireGuard::new(&self.transport);
        self.inner.close().await
    }
}

/// Request deadlines for a filesystem session. russh-sftp starts each timer
/// when the request is sent, so a READ or WRITE queued behind a full window on
/// a slow link would expire although replies keep arriving. Streaming helpers
/// instead fail only when the channel delivers nothing for a whole request
/// deadline, keeping the upstream per-request timer as a backstop.
struct Deadlines {
    request: Duration,
    request_secs: u64,
    backstop_secs: u64,
    active: StdMutex<usize>,
}

impl Deadlines {
    fn new(options: &SftpOptions) -> Self {
        let depth = options
            .max_concurrent_reads
            .max(russh_sftp::client::Config::default().max_concurrent_writes);
        Self {
            request: Duration::from_secs(options.request_timeout_secs),
            request_secs: options.request_timeout_secs,
            backstop_secs: options
                .request_timeout_secs
                .saturating_mul(depth as u64 + 1),
            active: StdMutex::new(0),
        }
    }
}

/// Restores the per-request deadline when the last streaming helper ends.
struct Pipeline<'a>(&'a SftpSession);

impl Pipeline<'_> {
    /// Wait for a pipelined operation while the channel keeps receiving data.
    /// Replies to requests that the client already discarded (after a short
    /// read or EOF) still count: the server is answering in order.
    async fn wait<T>(
        &self,
        operation: impl Future<Output = io::Result<T>>,
    ) -> Result<T, TransferError> {
        let received = &self.0.transport.received;
        let mut operation = std::pin::pin!(operation);
        loop {
            let seen = received.load(Ordering::Relaxed);
            match tokio::time::timeout(self.0.deadlines.request, &mut operation).await {
                Ok(result) => return Ok(result?),
                Err(_) if received.load(Ordering::Relaxed) != seen => {}
                Err(_) => return Err(SftpError::Timeout.into()),
            }
        }
    }

    async fn read(&self, source: &mut fs::File, buffer: &mut [u8]) -> Result<usize, TransferError> {
        self.wait(source.read(buffer)).await
    }
}

impl Drop for Pipeline<'_> {
    fn drop(&mut self) {
        let session = self.0;
        let mut active = locked(&session.deadlines.active);
        *active -= 1;
        if *active == 0 {
            session.inner.set_timeout(session.deadlines.request_secs);
        }
    }
}

/// Counts bytes the bridge receives from the server on one SFTP channel.
struct Counted<S> {
    stream: S,
    received: Arc<AtomicU64>,
}

impl<S: AsyncRead + Unpin> AsyncRead for Counted<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buffer.filled().len();
        let result = Pin::new(&mut self.stream).poll_read(cx, buffer);
        let count = buffer.filled().len() - before;
        if count > 0 {
            self.received.fetch_add(count as u64, Ordering::Relaxed);
        }
        result
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Counted<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.stream).poll_write(cx, bytes)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}

/// How long a dropped channel may spend delivering its EOF before the bridge
/// is aborted. A peer that stopped reading cannot hold the connection lease.
const CLOSE_GRACE: Duration = Duration::from_secs(5);

/// The sole owner of one SFTP channel's bridge task. It is deliberately not
/// `Clone`: ending the channel is an explicit [`Transport::retire`] call or the
/// owner's drop, never a side effect of dropping a copy.
pub(crate) struct Transport {
    bridge: Option<JoinHandle<()>>,
    lease: ConnectionLease,
    received: Arc<AtomicU64>,
}

impl Transport {
    /// End the channel now. Interrupts a write blocked on a zero SSH window and
    /// releases the connection lease. Other channels are unaffected.
    pub(crate) fn retire(&self) {
        if let Some(bridge) = &self.bridge {
            bridge.abort();
        }
        self.lease.retire();
    }
}

impl Drop for Transport {
    fn drop(&mut self) {
        let Some(mut bridge) = self.bridge.take() else {
            return;
        };
        // The upstream client queued its shutdown when it was dropped. Let the
        // bridge forward that EOF so the server closes the channel normally.
        match tokio::runtime::Handle::try_current() {
            Ok(runtime) if !bridge.is_finished() => {
                runtime.spawn(async move {
                    if tokio::time::timeout(CLOSE_GRACE, &mut bridge)
                        .await
                        .is_err()
                    {
                        bridge.abort();
                    }
                });
            }
            _ => {
                bridge.abort();
                self.lease.retire();
            }
        }
    }
}

/// Ends a channel whose SFTP setup failed, timed out or was cancelled.
struct SetupGuard {
    bridge: Option<AbortHandle>,
    lease: ConnectionLease,
    armed: bool,
}

impl Drop for SetupGuard {
    fn drop(&mut self) {
        if self.armed {
            if let Some(bridge) = &self.bridge {
                bridge.abort();
            }
            self.lease.retire();
        }
    }
}

/// Retires a transport unless disarmed, including when its future is dropped.
struct RetireGuard<'a> {
    transport: &'a Transport,
    armed: bool,
}

impl<'a> RetireGuard<'a> {
    fn new(transport: &'a Transport) -> Self {
        Self {
            transport,
            armed: true,
        }
    }
}

impl Drop for RetireGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.transport.retire();
        }
    }
}

async fn transfer<T>(
    transport: &Transport,
    operation: impl Future<Output = Result<T, TransferError>>,
) -> Result<T, TransferError> {
    let mut guard = RetireGuard::new(transport);
    let result = operation.await;
    // A cancelled/expired request may have allocated an unreturned remote handle.
    // Retire this channel to free it; normal completion/errors keep it usable.
    guard.armed = matches!(&result, Err(TransferError::Sftp(SftpError::Timeout)));
    result
}

/// Explicit destination replacement policy for file transfers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Overwrite {
    /// Atomically refuse an existing destination at file-open time.
    #[default]
    Deny,
    /// Create or truncate the requested destination, including an existing file.
    Allow,
}

/// Errors as returned by local I/O or the upstream SFTP client. Remote OPEN
/// statuses retain their code. The SDK may reduce READ/WRITE/CLOSE statuses to
/// an I/O error message, which may be empty; those status codes are unavailable.
#[derive(Debug, thiserror::Error)]
pub enum TransferError {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Sftp(#[from] SftpError),
}

const BUFFER_SIZE: usize = 8 * 1024;
/// Local reads for [`upload_file`]. The upstream client splits each buffer into
/// WRITEs of its preferred 32 KiB, so a smaller buffer would shrink every WRITE
/// and the data its fixed request window keeps in flight.
const UPLOAD_BUFFER_SIZE: usize = 256 * 1024;

async fn open_upload_source(path: &Path) -> io::Result<(tokio::fs::File, std::fs::Metadata)> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    options.custom_flags(libc::O_NONBLOCK);
    let file = options.open(path).await?;
    let metadata = file.metadata().await?;
    if !metadata.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "upload source must be a regular file",
        ));
    }
    Ok((file, metadata))
}

/// Stream a regular local file to an explicit remote file path.
///
/// Returns only after all writes and the remote CLOSE are acknowledged. Memory
/// is bounded by Tokio's copy buffer and the SFTP client's request pipeline.
/// Errors/cancellation can leave a partial destination; existing files are
/// truncated only with [`Overwrite::Allow`]. No retry or cleanup deletes files.
/// Cancelling the helper or timing out remote OPEN retires this SFTP channel;
/// open a new one to continue. SSH and other SFTP channels remain usable.
pub async fn upload_file(
    session: &SftpSession,
    local_path: impl AsRef<Path>,
    remote_path: impl Into<russh_sftp::protocol::SftpString>,
    overwrite: Overwrite,
) -> Result<u64, TransferError> {
    transfer(&session.transport, async {
        let (mut source, _) = open_upload_source(local_path.as_ref()).await?;
        let flags = russh_sftp::protocol::OpenFlags::WRITE
            | russh_sftp::protocol::OpenFlags::CREATE
            | match overwrite {
                Overwrite::Deny => russh_sftp::protocol::OpenFlags::EXCLUDE,
                Overwrite::Allow => russh_sftp::protocol::OpenFlags::TRUNCATE,
            };
        let mut destination = session.open_with_flags(remote_path, flags).await?;
        let copied = async {
            let pipeline = session.pipeline();
            let mut buffer = vec![0u8; UPLOAD_BUFFER_SIZE];
            let mut bytes = 0u64;
            loop {
                let count = source.read(&mut buffer).await?;
                if count == 0 {
                    break;
                }
                let mut written = 0;
                while written < count {
                    // A full window waits only for its oldest acknowledgement.
                    let accepted = pipeline
                        .wait(destination.write(&buffer[written..count]))
                        .await?;
                    if accepted == 0 {
                        return Err(io::Error::from(io::ErrorKind::WriteZero).into());
                    }
                    written += accepted;
                }
                bytes += count as u64;
            }
            pipeline.wait(destination.flush()).await?;
            Ok::<u64, TransferError>(bytes)
        }
        .await;
        // Attempt handle cleanup even on copy failure; the primary error wins.
        let closed = destination.close().await;
        let bytes = copied?;
        closed?;
        Ok(bytes)
    })
    .await
}

/// Stream a remote file to an explicit native local path.
///
/// The source is opened and its first read completed before the destination, so
/// missing/unreadable sources cannot immediately truncate an existing file.
/// Success requires a local flush and an acknowledged remote CLOSE. At EOF the
/// transfer verifies the size and modification time when the server supplies them.
/// Concurrent writes that preserve both attributes can escape detection during
/// uninterrupted streaming. Cancellation or errors can leave partial output,
/// with the same replacement policy as [`upload_file`].
pub async fn download_file(
    session: &SftpSession,
    remote_path: impl Into<russh_sftp::protocol::SftpString>,
    local_path: impl AsRef<Path>,
    overwrite: Overwrite,
) -> Result<u64, TransferError> {
    let mut options = OpenOptions::new();
    options.write(true);
    match overwrite {
        Overwrite::Deny => options.create_new(true),
        Overwrite::Allow => options.create(true).truncate(true),
    };
    download_with_destination(
        session,
        remote_path,
        options.open(local_path),
        None::<fn(u64, Option<u64>)>,
    )
    .await
}

/// Stream a remote file into an already-open local file, starting at its current position.
/// Flush the local writes and wait for the remote CLOSE before reporting success.
pub async fn download_to_file(
    session: &SftpSession,
    remote_path: impl Into<russh_sftp::protocol::SftpString>,
    destination: tokio::fs::File,
) -> Result<u64, TransferError> {
    download_with_destination(
        session,
        remote_path,
        std::future::ready(Ok(destination)),
        None::<fn(u64, Option<u64>)>,
    )
    .await
}

/// As [`download_to_file`], reporting cumulative bytes and the optional size
/// of the opened remote file. A final byte count precedes flush and CLOSE;
/// only the return value indicates transfer success.
pub async fn download_to_file_with_progress(
    session: &SftpSession,
    remote_path: impl Into<russh_sftp::protocol::SftpString>,
    destination: tokio::fs::File,
    progress: impl FnMut(u64, Option<u64>),
) -> Result<u64, TransferError> {
    download_with_destination(
        session,
        remote_path,
        std::future::ready(Ok(destination)),
        Some(progress),
    )
    .await
}

/// Deadlines for opening and using one SFTP channel.
#[derive(Clone, Debug)]
pub struct SftpOptions {
    /// Bounds channel opening, the subsystem acknowledgement, and SFTP init.
    pub setup_timeout: Duration,
    /// Nonzero timeout for each SFTP protocol request, in whole seconds.
    /// Ordinary requests count from when they are sent, as in russh-sftp. The
    /// streaming transfer helpers instead fail when the channel receives nothing
    /// for this long, so a slow link is not limited by read-ahead depth. A single
    /// lost reply amid other traffic is then caught by the upstream backstop,
    /// `request_timeout_secs * (window + 1)`.
    pub request_timeout_secs: u64,
    /// Nonzero number of READ requests a filesystem session prefetches per file.
    /// Direct reads through the russh-sftp API still use send-time deadlines, so
    /// keep `max_concurrent_reads` times the per-READ service time below
    /// `request_timeout_secs` when reading files without the transfer helpers.
    pub max_concurrent_reads: usize,
}

impl Default for SftpOptions {
    fn default() -> Self {
        Self {
            setup_timeout: Duration::from_secs(15),
            request_timeout_secs: 10,
            max_concurrent_reads: 16,
        }
    }
}

impl SftpOptions {
    pub(crate) fn validate(&self) -> Result<(), SshError> {
        if self.setup_timeout.is_zero() || self.request_timeout_secs == 0 {
            return Err(SshError::InvalidConfig("SFTP timeouts must be nonzero"));
        }
        if self.max_concurrent_reads == 0 {
            return Err(SshError::InvalidConfig("SFTP read-ahead must be nonzero"));
        }
        Ok(())
    }

    async fn open_client<C, F>(
        &self,
        connection: &SshConnection,
        initialize: impl FnOnce(io::DuplexStream, russh_sftp::client::Config, Transport) -> F,
    ) -> Result<C, SshError>
    where
        F: Future<Output = Result<C, SftpError>>,
    {
        self.validate()?;
        // Transfers and directory reads queue for a free channel; the setup
        // deadline starts once this channel has a slot.
        let permit = connection.reserve_channel().await?;
        tokio::time::timeout(self.setup_timeout, async {
            let (stream, transport) = subsystem_stream(connection, permit).await?;
            let config = russh_sftp::client::Config {
                request_timeout_secs: self.request_timeout_secs,
                max_concurrent_reads: self.max_concurrent_reads,
                ..russh_sftp::client::Config::default()
            };
            // The graceful close in `Transport::drop` is for established
            // channels. A failed or expired setup must release its channel at
            // once: the peer may never accept the EOF (e.g. a zero window).
            let mut setup = SetupGuard {
                bridge: transport.bridge.as_ref().map(JoinHandle::abort_handle),
                lease: transport.lease.clone(),
                armed: true,
            };
            let client = initialize(stream, config, transport).await?;
            setup.armed = false;
            Ok(client)
        })
        .await
        .map_err(|_| SshError::Timeout)?
    }
}

async fn subsystem_stream(
    connection: &SshConnection,
    permit: tokio::sync::OwnedSemaphorePermit,
) -> Result<(io::DuplexStream, Transport), SshError> {
    let mut pending = connection.open_channel(permit).await?;
    let lease = ConnectionLease::new(connection.inner.clone());
    let channel = pending
        .channel
        .as_mut()
        .expect("channel exists until stream conversion");
    channel.request_subsystem(true, "sftp").await?;
    loop {
        match channel.wait().await {
            Some(ChannelMsg::Success) => break,
            Some(ChannelMsg::Failure) | Some(ChannelMsg::Data { .. }) => {
                return Err(SshError::RequestRejected("sftp"));
            }
            Some(ChannelMsg::Close | ChannelMsg::Eof) | None => return Err(SshError::Closed),
            _ => {}
        }
    }
    let channel = pending.channel.take().expect("acknowledged channel exists");
    // Keep an independently abortable transport through initialization. Unlike
    // the SDK's queued shutdown sentinel, abort interrupts a zero-window write.
    let (client_stream, mut bridge_stream) = io::duplex(64 * 1024);
    let received = Arc::new(AtomicU64::new(0));
    let mut ssh_stream = Counted {
        stream: channel.into_stream(),
        received: received.clone(),
    };
    struct RetireLease(ConnectionLease);
    impl Drop for RetireLease {
        fn drop(&mut self) {
            self.0.retire();
        }
    }
    let bridge_lease = RetireLease(lease.clone());
    // The channel keeps its budget slot until the bridge ends or is aborted.
    let permit = pending.permit.take();
    let bridge = tokio::spawn(async move {
        let _lease = bridge_lease;
        let _permit = permit;
        let _ = io::copy_bidirectional(&mut bridge_stream, &mut ssh_stream).await;
    });
    let transport = Transport {
        bridge: Some(bridge),
        lease,
        received,
    };
    Ok((client_stream, transport))
}
