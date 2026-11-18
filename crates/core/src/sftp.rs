//! SFTP v3 channels on an authenticated [`crate::ssh::SshSession`].
//!
//! The re-exported [`SftpSession`] provides async directory, metadata and file
//! operations. It borrows the SSH transport's lifetime logically: the owning
//! SSH session must remain alive. The application owns the Tokio runtime.

use std::{path::Path, time::Duration};

use russh::{Channel, ChannelMsg, client};
use tokio::{
    fs::{File, OpenOptions},
    io::{self, AsyncWriteExt},
    runtime::Handle,
};

use crate::ssh::SshError;

pub use russh_sftp::client::{SftpSession, error::Error as SftpError, fs};

/// Explicit destination replacement policy for file transfers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Overwrite {
    /// Atomically refuse an existing destination at file-open time.
    #[default]
    Deny,
    /// Create or truncate the requested destination, including an existing file.
    Allow,
}

/// A local I/O error or a remote SFTP error, preserved without string conversion.
#[derive(Debug, thiserror::Error)]
pub enum TransferError {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Sftp(#[from] SftpError),
}

/// Stream a regular local file to an explicit remote file path.
///
/// Returns only after all writes and the remote CLOSE are acknowledged. Memory
/// is bounded by Tokio's copy buffer and the SFTP client's request pipeline.
/// Errors/cancellation can leave a partial destination; existing files are
/// truncated only with [`Overwrite::Allow`]. No retry or cleanup deletes files.
pub async fn upload_file(
    session: &SftpSession,
    local_path: impl AsRef<Path>,
    remote_path: impl Into<String>,
    overwrite: Overwrite,
) -> Result<u64, TransferError> {
    let mut source = File::open(local_path).await?;
    if !source.metadata().await?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "upload source must be a regular file",
        )
        .into());
    }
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
}

/// Stream a remote file to an explicit native local path.
///
/// The source is opened before the destination, so a missing remote source
/// cannot truncate an existing local file. Local writes are flushed and the
/// remote handle's CLOSE acknowledged before success. Cancellation/errors can
/// leave partial output, with the same replacement policy as [`upload_file`].
pub async fn download_file(
    session: &SftpSession,
    remote_path: impl Into<String>,
    local_path: impl AsRef<Path>,
    overwrite: Overwrite,
) -> Result<u64, TransferError> {
    let mut source = session.open(remote_path).await?;
    let mut options = OpenOptions::new();
    options.write(true);
    match overwrite {
        Overwrite::Deny => {
            options.create_new(true);
        }
        Overwrite::Allow => {
            options.create(true).truncate(true);
        }
    }
    let mut destination = match options.open(local_path).await {
        Ok(file) => file,
        Err(error) => {
            let _ = source.close().await;
            return Err(error.into());
        }
    };
    let copied = io::copy(&mut source, &mut destination).await;
    let closed = source.close().await;
    let flushed = destination.flush().await;
    let bytes = copied?;
    closed?;
    flushed?;
    Ok(bytes)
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

/// Before conversion into a stream, russh channels do not close on drop. Keep a
/// runtime handle so even cancellation/drop outside its thread can queue close.
struct PendingChannel {
    channel: Option<Channel<client::Msg>>,
    runtime: Handle,
}

impl Drop for PendingChannel {
    fn drop(&mut self) {
        if let Some(channel) = self.channel.take() {
            self.runtime.spawn(async move {
                let _ = channel.close().await;
            });
        }
    }
}

pub(crate) async fn initialize(
    channel: Channel<client::Msg>,
    options: SftpOptions,
) -> Result<SftpSession, SshError> {
    let mut pending = PendingChannel {
        channel: Some(channel),
        runtime: Handle::current(),
    };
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
    Ok(SftpSession::new_with_config(
        channel.into_stream(),
        russh_sftp::client::Config {
            request_timeout_secs: options.request_timeout_secs,
            ..Default::default()
        },
    )
    .await?)
}
