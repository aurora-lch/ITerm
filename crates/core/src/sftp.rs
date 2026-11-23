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
    io::{self, AsyncReadExt, AsyncWriteExt},
    task::AbortHandle,
};

use crate::ssh::{ConnectionId, ConnectionLease, PendingChannel, SshError};

mod resumable;
pub use resumable::{upload_resumable, verify_and_remove_partial};

pub use russh_sftp::{
    client::{error::Error as SftpError, fs},
    protocol,
};

/// One independently closable SFTP channel. Dereferences to russh-sftp's client
/// for its filesystem API. Keep this owner alive while using remote file handles.
pub struct SftpSession {
    inner: russh_sftp::client::SftpSession,
    transport: AbortOnDrop,
}

impl Deref for SftpSession {
    type Target = russh_sftp::client::SftpSession;

    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

impl SftpSession {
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
    session: &SftpSession,
    operation: impl Future<Output = Result<T, TransferError>>,
) -> Result<T, TransferError> {
    let mut guard = session.transport.clone();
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
    remote_path: impl Into<String>,
    overwrite: Overwrite,
) -> Result<u64, TransferError> {
    transfer(session, async {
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
/// Local writes are flushed and the
/// remote handle's CLOSE acknowledged before success. Cancellation/errors can
/// leave partial output, with the same replacement policy as [`upload_file`].
pub async fn download_file(
    session: &SftpSession,
    remote_path: impl Into<String>,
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
    remote_path: impl Into<String>,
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
    remote_path: impl Into<String>,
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

/// Download on the same open handles across pauses, preserving progress and offsets.
pub async fn download_to_file_with_pause(
    session: &SftpSession,
    remote_path: impl Into<String>,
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

async fn download_with_destination(
    session: &SftpSession,
    remote_path: impl Into<String>,
    destination: impl Future<Output = io::Result<tokio::fs::File>>,
    mut progress: Option<impl FnMut(u64, Option<u64>)>,
    mut paused: Option<tokio::sync::watch::Receiver<bool>>,
) -> Result<u64, TransferError> {
    transfer(session, async {
        let mut source = session.open(remote_path).await?;
        let copied = async {
            let mut buffer = vec![0u8; BUFFER_SIZE];
            let mut done = 0;
            let total = if let Some(report) = &mut progress {
                let total = source.metadata().await.ok().and_then(|attrs| attrs.size);
                report(0, total);
                total
            } else {
                None
            };
            let mut read_next = async |buffer: &mut [u8]| {
                if let Some(signal) = paused.as_mut() {
                    signal.wait_for(|paused| !paused).await.map_err(|_| {
                        io::Error::new(io::ErrorKind::Interrupted, "download controller closed")
                    })?;
                }
                source.read(buffer).await
            };
            let mut read = read_next(&mut buffer).await?;
            let mut destination = destination.await?;
            while read > 0 {
                destination.write_all(&buffer[..read]).await?;
                done += read as u64;
                if let Some(report) = &mut progress {
                    report(done, total);
                }
                read = read_next(&mut buffer).await?;
            }
            destination.flush().await?;
            Ok::<u64, io::Error>(done)
        }
        .await;
        let closed = source.close().await;
        let bytes = copied?;
        closed?;
        Ok(bytes)
    })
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
}

pub(crate) async fn initialize(
    mut pending: PendingChannel,
    options: SftpOptions,
    lease: ConnectionLease,
) -> Result<SftpSession, SshError> {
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
    let inner = russh_sftp::client::SftpSession::new_with_config(
        client_stream,
        russh_sftp::client::Config {
            request_timeout_secs: options.request_timeout_secs,
            ..Default::default()
        },
    )
    .await?;
    Ok(SftpSession { inner, transport })
}
