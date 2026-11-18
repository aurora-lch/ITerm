//! SFTP v3 channels on an authenticated [`crate::ssh::SshSession`].
//!
//! The re-exported [`SftpSession`] provides async directory, metadata and file
//! operations. It borrows the SSH transport's lifetime logically: the owning
//! SSH session must remain alive. The application owns the Tokio runtime.

use std::time::Duration;

use russh::{Channel, ChannelMsg, client};
use tokio::runtime::Handle;

use crate::ssh::SshError;

pub use russh_sftp::client::{SftpSession, error::Error as SftpError, fs};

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
