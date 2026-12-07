//! A dedicated upstream raw client exposes the acknowledgement for each WRITE.
use std::{future::Future, time::Duration};

use russh_sftp::{
    client::{RawSftpSession, rawsession::Limits},
    extensions,
    protocol::{FileAttributes, SftpHandle, SftpString, StatusCode},
};
use tokio::io;

use super::{SftpError, SftpOptions, Transport};
use crate::ssh::{SshConnection, SshError};

/// WRITE payload used when the server does not advertise `limits@openssh.com`.
/// Matches OpenSSH's own default and the SFTP v3 minimum every server accepts.
const FALLBACK_WRITE_LEN: u64 = 32 * 1024;

/// One SFTP channel dedicated to a single upload task. The transfer methods
/// consume the session, so the channel's lifetime is the task's: completing,
/// failing or cancelling the transfer closes it, and no other work shares it.
///
/// Every request has one deadline, `request_timeout_secs`. For pipelined WRITEs
/// it counts from the moment a request reaches the head of the acknowledgement
/// queue, so time spent behind earlier writes on a sequential server is not
/// charged to it.
pub struct UploadSession {
    pub(super) client: RawSftpSession,
    pub(super) transport: Transport,
    pub(super) timeout: Duration,
    pub(super) window: usize,
    pub(super) fsync: bool,
    limits: Limits,
    max_packet: usize,
}

impl UploadSession {
    pub async fn open(connection: &SshConnection, options: SftpOptions) -> Result<Self, SshError> {
        let timeout = Duration::from_secs(options.request_timeout_secs);
        options
            .open_client(connection, |stream, config, transport| async move {
                let max_packet = config.max_packet_len as usize;
                let window = config.max_concurrent_writes;
                // Deadlines are enforced here (see `timed` and the WRITE queue).
                // The upstream per-request timer starts on send, which a full
                // window of queued WRITEs could exceed; leave it as a backstop.
                let backstop = options
                    .request_timeout_secs
                    .saturating_mul(window as u64 + 1);
                let config = russh_sftp::client::Config {
                    request_timeout_secs: backstop,
                    ..config
                };
                let mut client = RawSftpSession::new_with_config(stream, config);
                // `open_client` bounds the whole handshake with the setup timeout.
                let version = client.init().await?;
                let supports = |name| version.extensions.get(name).is_some_and(|v| v == "1");
                let limits = if supports(extensions::LIMITS) {
                    let limits = Limits::from(client.limits().await?);
                    client.set_limits(limits);
                    limits
                } else {
                    Limits::default()
                };
                Ok(Self {
                    client,
                    transport,
                    limits,
                    fsync: supports(extensions::FSYNC),
                    max_packet,
                    window,
                    timeout,
                })
            })
            .await
    }

    /// Apply the per-request deadline to a non-pipelined request.
    pub(super) async fn timed<T>(
        &self,
        request: impl Future<Output = Result<T, SftpError>>,
    ) -> Result<T, SftpError> {
        tokio::time::timeout(self.timeout, request)
            .await
            .unwrap_or(Err(SftpError::Timeout))
    }

    pub async fn canonicalize(&self, path: &[u8]) -> Result<SftpString, SftpError> {
        self.timed(self.client.realpath(path))
            .await?
            .files
            .into_iter()
            .next()
            .map(|entry| entry.filename)
            .ok_or_else(|| SftpError::UnexpectedBehavior("no file".into()))
    }

    pub async fn symlink_metadata(&self, path: &[u8]) -> Result<FileAttributes, SftpError> {
        Ok(self.timed(self.client.lstat(path)).await?.attrs)
    }

    fn payload_limit(&self, operation_limit: u64, overhead: usize) -> usize {
        let packet = self
            .limits
            .packet_len
            .unwrap_or(u64::MAX)
            .min(self.max_packet as u64);
        packet.saturating_sub(overhead as u64).min(operation_limit) as usize
    }

    /// The largest WRITE payload this server accepts for `handle`.
    pub(super) fn write_size(&self, handle: &SftpHandle) -> usize {
        let limit = self.limits.write_len.unwrap_or(FALLBACK_WRITE_LEN);
        self.payload_limit(limit, 25 + handle.as_bytes().len())
    }

    pub(super) async fn read_exact_at(
        &self,
        handle: &SftpHandle,
        mut offset: u64,
        mut buf: &mut [u8],
    ) -> io::Result<()> {
        let limit = self.payload_limit(self.limits.read_len.unwrap_or(u64::MAX), 13);
        while !buf.is_empty() {
            let count = buf.len().min(limit);
            let reply = match self
                .timed(self.client.read(handle, offset, count as u32))
                .await
            {
                Err(SftpError::Status(status)) if status.status_code == StatusCode::Eof => {
                    Vec::new()
                }
                result => result?.data,
            };
            if reply.is_empty() {
                return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
            }
            if reply.len() > count {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "oversized SFTP read",
                ));
            }
            let (filled, rest) = buf.split_at_mut(reply.len());
            filled.copy_from_slice(&reply);
            buf = rest;
            offset += reply.len() as u64;
        }
        Ok(())
    }
}
