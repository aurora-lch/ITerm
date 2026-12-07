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
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

use russh::ChannelMsg;
use tokio::{fs::OpenOptions, io, task::AbortHandle};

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
pub use resumable::{
    UploadStart, upload_resumable, verify_and_remove_partial,
    verify_and_remove_partial_from_checkpoint,
};

pub use russh_sftp::{
    client::{error::Error as SftpError, fs},
    protocol,
};

/// One independently closable SFTP channel. Dereferences to russh-sftp's client
/// for its filesystem API. Keep this owner alive while using remote file handles.
pub struct SftpSession {
    inner: russh_sftp::client::SftpSession,
    setup_timeout: Duration,
    request_timeout_secs: AtomicU64,
    transport: AbortOnDrop,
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
                Ok(Self {
                    inner,
                    transport,
                    setup_timeout: options.setup_timeout,
                    request_timeout_secs: options.request_timeout_secs.into(),
                })
            })
            .await
    }

    pub fn set_timeout(&self, secs: u64) {
        self.inner.set_timeout(secs);
        self.request_timeout_secs.store(secs, Ordering::Relaxed);
    }

    // Legacy helpers borrow a filesystem session. A dedicated raw channel on
    // the same authenticated connection supplies their per-WRITE replies.
    async fn while_open<T>(
        &self,
        operation: impl Future<Output = Result<T, TransferError>>,
    ) -> Result<T, TransferError> {
        transfer(&self.transport, async {
            tokio::select! {
                biased;
                result = operation => result,
                () = self.transport.lease.retired() => Err(io::Error::new(io::ErrorKind::NotConnected, "SFTP channel closed").into()),
            }
        }).await
    }

    async fn upload_channel(&self) -> Result<UploadSession, TransferError> {
        let connection =
            self.transport.lease.connection().ok_or_else(|| {
                io::Error::new(io::ErrorKind::NotConnected, "SFTP channel closed")
            })?;
        UploadSession::open(
            &connection,
            SftpOptions {
                setup_timeout: self.setup_timeout,
                request_timeout_secs: self.request_timeout_secs.load(Ordering::Relaxed),
            },
        )
        .await
        .map_err(|error| match error {
            SshError::Sftp(error) => TransferError::Sftp(error),
            error => io::Error::other(error).into(),
        })
    }

    pub fn connection_id(&self) -> ConnectionId {
        self.transport.lease.id()
    }

    /// Close this SFTP channel even when a peer has stopped consuming data.
    /// Other SFTP channels and the owning SSH terminal remain independent.
    pub async fn close(&self) -> Result<(), SftpError> {
        let _retire = self.transport.clone();
        self.inner.close().await
    }
}

#[derive(Clone)]
struct AbortOnDrop {
    task: AbortHandle,
    lease: ConnectionLease,
    armed: bool,
}

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        if self.armed {
            self.task.abort();
            self.lease.retire();
        }
    }
}

async fn transfer<T>(
    transport: &AbortOnDrop,
    operation: impl Future<Output = Result<T, TransferError>>,
) -> Result<T, TransferError> {
    let mut guard = transport.clone();
    let result = operation.await;
    // A cancelled/expired OPEN may have allocated an unreturned remote handle.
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
        None,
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
        None,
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
        None,
    )
    .await
}

/// Download on the same open handles across pauses. Resuming re-reads the remote
/// prefix to verify previously delivered bytes, then continues at that offset.
pub async fn download_to_file_with_pause(
    session: &SftpSession,
    remote_path: impl Into<russh_sftp::protocol::SftpString>,
    destination: tokio::fs::File,
    progress: impl FnMut(u64, Option<u64>),
    paused: tokio::sync::watch::Receiver<bool>,
) -> Result<u64, TransferError> {
    download_with_destination(
        session,
        remote_path,
        std::future::ready(Ok(destination)),
        Some(progress),
        Some(paused),
    )
    .await
}

/// Deadlines for opening and using one SFTP channel.
#[derive(Clone, Debug)]
pub struct SftpOptions {
    /// Bounds channel opening, the subsystem acknowledgement, and SFTP init.
    pub setup_timeout: Duration,
    /// Nonzero timeout for each SFTP protocol request, in whole seconds.
    pub request_timeout_secs: u64,
}

impl Default for SftpOptions {
    fn default() -> Self {
        Self {
            setup_timeout: Duration::from_secs(15),
            request_timeout_secs: 10,
        }
    }
}

impl SftpOptions {
    pub(crate) fn validate(&self) -> Result<(), SshError> {
        if self.setup_timeout.is_zero() || self.request_timeout_secs == 0 {
            return Err(SshError::InvalidConfig("SFTP timeouts must be nonzero"));
        }
        Ok(())
    }

    async fn open_client<C, F>(
        &self,
        connection: &SshConnection,
        initialize: impl FnOnce(io::DuplexStream, russh_sftp::client::Config, AbortOnDrop) -> F,
    ) -> Result<C, SshError>
    where
        F: Future<Output = Result<C, SftpError>>,
    {
        self.validate()?;
        tokio::time::timeout(self.setup_timeout, async {
            let (stream, transport) = subsystem_stream(connection).await?;
            let defaults = russh_sftp::client::Config::default();
            // Upstream starts each READ's deadline on send, including prefetched
            // requests queued behind it on a sequential server. Reduce speculative
            // work proportionally when a caller requests a shorter reply budget.
            let budget = self.request_timeout_secs.min(defaults.request_timeout_secs);
            let reads = (defaults.max_concurrent_reads as u64 * budget)
                .div_ceil(defaults.request_timeout_secs) as usize;
            let config = russh_sftp::client::Config {
                request_timeout_secs: self.request_timeout_secs,
                max_concurrent_reads: reads,
                ..defaults
            };
            Ok(initialize(stream, config, transport).await?)
        })
        .await
        .map_err(|_| SshError::Timeout)?
    }
}

async fn subsystem_stream(
    connection: &SshConnection,
) -> Result<(io::DuplexStream, AbortOnDrop), SshError> {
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
    let transport = AbortOnDrop {
        task: bridge.abort_handle(),
        lease,
        armed: true,
    };
    Ok((client_stream, transport))
}
