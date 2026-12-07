//! SFTP v3 channels on an authenticated [`crate::ssh::SshConnection`].
//!
//! The lifecycle-managed [`SftpSession`] provides async directory, metadata and file
//! operations. Each active SFTP channel retains its own transport lease. The
//! application owns the Tokio runtime. The legacy [`crate::ssh::SshSession`]
//! wrapper still disconnects all channels when it is dropped.

use std::{future::Future, ops::Deref, path::Path, time::Duration};

use russh::ChannelMsg;
use tokio::{
    fs::OpenOptions,
    io,
    task::{AbortHandle, JoinHandle},
};

use crate::ssh::{ConnectionId, ConnectionLease, SshConnection, SshError};

mod download;
use download::download_with_destination;

mod download_checkpoint;
pub use download_checkpoint::{
    DownloadCheckpoint, DownloadOutcome, DownloadStart, download_resumable,
};

mod upload_session;
pub use upload_session::UploadSession;

mod resumable;
pub use resumable::UploadStart;

pub use russh_sftp::{
    client::{error::Error as SftpError, fs},
    protocol,
};

/// One independently closable SFTP channel. Dereferences to russh-sftp's client
/// for its filesystem API. Keep this owner alive while using remote file handles.
pub struct SftpSession {
    inner: russh_sftp::client::SftpSession,
    transport: Transport,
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
        options
            .open_client(connection, |stream, config, transport| async move {
                let inner =
                    russh_sftp::client::SftpSession::new_with_config(stream, config).await?;
                Ok(Self { inner, transport })
            })
            .await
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

/// How long a dropped channel may spend delivering its EOF before the bridge
/// is aborted. A peer that stopped reading cannot hold the connection lease.
const CLOSE_GRACE: Duration = Duration::from_secs(5);

/// The sole owner of one SFTP channel's bridge task. It is deliberately not
/// `Clone`: ending the channel is an explicit [`Transport::retire`] call or the
/// owner's drop, never a side effect of dropping a copy.
pub(crate) struct Transport {
    bridge: Option<JoinHandle<()>>,
    lease: ConnectionLease,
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
        let copied = io::copy(&mut source, &mut destination).await;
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
    /// The deadline starts when the request is sent, as in russh-sftp.
    pub request_timeout_secs: u64,
    /// Nonzero number of READ requests a filesystem session prefetches per file.
    /// Prefetched requests wait behind earlier ones on a sequential server, so
    /// keep `max_concurrent_reads` times the server's per-READ service time
    /// below `request_timeout_secs`.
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
        tokio::time::timeout(self.setup_timeout, async {
            let (stream, transport) = subsystem_stream(connection).await?;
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
) -> Result<(io::DuplexStream, Transport), SshError> {
    let mut pending = connection.open_channel().await?;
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
    let mut ssh_stream = channel.into_stream();
    struct RetireLease(ConnectionLease);
    impl Drop for RetireLease {
        fn drop(&mut self) {
            self.0.retire();
        }
    }
    let bridge_lease = RetireLease(lease.clone());
    let bridge = tokio::spawn(async move {
        let _lease = bridge_lease;
        let _ = io::copy_bidirectional(&mut bridge_stream, &mut ssh_stream).await;
    });
    let transport = Transport {
        bridge: Some(bridge),
        lease,
    };
    Ok((client_stream, transport))
}
