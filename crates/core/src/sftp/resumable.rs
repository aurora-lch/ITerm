use std::{collections::VecDeque, io::SeekFrom, path::Path};

use tokio::io::{self, AsyncReadExt, AsyncSeekExt, BufReader};

use super::{
    SftpError, SftpSession, TransferError, UploadSession, open_upload_source,
    protocol::{FileAttributes, OpenFlags, SftpHandle, StatusCode},
    transfer,
};

// On-disk recovery records predate the sliding pipeline. Keep their block alignment
// and recognize holes left by both the old groups and the current in-flight writes.
const LEGACY_WINDOW: u64 = 256 * 1024;
const WRITE_BLOCK: usize = 8 * 1024;

/// How to open the task's partial file for a resumable upload.
#[derive(Clone, Copy, Debug)]
pub enum UploadStart {
    /// Create a new file exclusively.
    Create,
    /// Resume only if the entire last write window matches the source.
    Resume,
    /// Resume the owned partial using a previously reported, persisted byte count.
    FromCheckpoint(u64),
}

impl From<bool> for UploadStart {
    fn from(resume: bool) -> Self {
        if resume { Self::Resume } else { Self::Create }
    }
}

/// Upload through a caller-owned partial file, publishing with standard SFTP v3
/// RENAME after all writes and CLOSE succeed. The two names must be distinct
/// siblings in a directory controlled by the caller. RENAME refuses an
/// existing destination. A lost rename reply leaves publication uncertain.
///
/// Pass `resume = false` to create the partial exclusively. The first progress
/// callback records ownership before any data is written. On subsequent
/// attempts, pass [`UploadStart::FromCheckpoint`] with a saved progress count
/// for this transfer's exclusively owned partial and unchanged source. The
/// initial progress count of every attempt must be saved before any new writes.
/// The helper checks the saved boundary and subsequent bytes, repairing gaps left
/// by interrupted writes in the final window. With no checkpoint, `true`
/// requires a matching final window. Callback errors leave the partial available
/// for a later attempt.
///
/// Progress is cumulative and includes only contiguous acknowledged writes. A full byte
/// count can precede a CLOSE or RENAME error. Only `Ok` confirms publication.
/// Cancelling this operation retires the channel, as with [`super::upload_file`].
pub async fn upload_resumable(
    session: &SftpSession,
    local_path: impl AsRef<Path>,
    partial_path: impl AsRef<[u8]>,
    final_path: impl AsRef<[u8]>,
    resume: impl Into<UploadStart>,
    progress: impl FnMut(u64, Option<u64>) -> Result<(), TransferError>,
) -> Result<u64, TransferError> {
    session
        .while_open(async {
            session
                .upload_channel()
                .await?
                .upload_resumable(local_path, partial_path, final_path, resume, progress)
                .await
        })
        .await
}

impl UploadSession {
    /// Stream a resumable upload on this channel, reporting the contiguous acknowledged prefix.
    pub async fn upload_resumable(
        &mut self,
        local_path: impl AsRef<Path>,
        partial_path: impl AsRef<[u8]>,
        final_path: impl AsRef<[u8]>,
        resume: impl Into<UploadStart>,
        mut progress: impl FnMut(u64, Option<u64>) -> Result<(), TransferError>,
    ) -> Result<u64, TransferError> {
        let partial_path = partial_path.as_ref();
        let final_path = final_path.as_ref();
        transfer(&self.transport, async {
            if partial_path == final_path || parent(partial_path)? != parent(final_path)? {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "partial and destination must be distinct siblings",
                )
                .into());
            }
            let (mut source, original) = open_upload_source(local_path.as_ref()).await?;
            let total = original.len();
            ensure_absent(self, final_path).await?;
            let (file, offset, partial_size) =
                open_upload_partial(self, partial_path, &mut source, total, resume.into()).await?;

            let copied = async {
                progress(offset, Some(total))?;
                let write_size = self.write_size(&file).min(WRITE_BLOCK);
                if write_size == 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "server packet limit too small for WRITE",
                    )
                    .into());
                }
                let replay_bytes = partial_size - offset;
                let crosses_eof =
                    partial_size < total && !replay_bytes.is_multiple_of(WRITE_BLOCK as u64);
                if replay_bytes > 0 && (write_size < WRITE_BLOCK || crosses_eof) {
                    // A smaller packet could rewrite only part of an old hole. A
                    // rejected WRITE spanning the old EOF could also leave a mix of
                    // old data and a new hole when a later packet extends the file.
                    // Both make the next retry ambiguous. Trim only after the caller
                    // has accepted the verified offset.
                    self.client
                        .fsetstat(
                            &file,
                            FileAttributes {
                                size: Some(offset),
                                ..FileAttributes::empty()
                            },
                        )
                        .await?;
                }
                write_confirmed(
                    self,
                    &file,
                    &mut source,
                    offset,
                    total,
                    write_size,
                    &mut progress,
                )
                .await?;
                if self.fsync {
                    self.client.fsync(&file).await?;
                }
                Ok::<(), TransferError>(())
            }
            .await;
            // On all errors, attempt CLOSE; preserve the original transfer failure.
            let closed = self.client.close(file).await;
            copied?;
            closed?;
            let current = source.metadata().await?;
            if current.len() != total || original.modified()? != current.modified()? {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "upload source changed during transfer",
                )
                .into());
            }
            check_size(self.symlink_metadata(partial_path).await?, total)?;
            // Standard v3 RENAME is no-replace, including if the final name is
            // acquired after the earlier check. The POSIX extension overwrites.
            self.client.rename(partial_path, final_path).await?;
            Ok(total)
        })
        .await
    }
}

async fn write_confirmed(
    session: &UploadSession,
    file: &SftpHandle,
    source: &mut tokio::fs::File,
    offset: u64,
    total: u64,
    write_size: usize,
    progress: &mut impl FnMut(u64, Option<u64>) -> Result<(), TransferError>,
) -> Result<(), TransferError> {
    let depth = if write_size < WRITE_BLOCK {
        1
    } else {
        session.window
    };
    // The upstream timer starts on send. A window can spend several per-head
    // deadlines behind earlier writes on a sequential server.
    session
        .client
        .set_timeout(session.timeout.as_secs().saturating_mul(depth as u64));
    let result = async {
        let mut source = BufReader::with_capacity(LEGACY_WINDOW as usize, source);
        let mut sent = offset;
        let mut pending = VecDeque::with_capacity(depth);
        let mut buffer = vec![0; write_size];
        // Confirm the first block before filling the window on a new attempt.
        let mut window = 1;
        while sent < total || !pending.is_empty() {
            while sent < total && pending.len() < window {
                let count = (total - sent).min(write_size as u64) as usize;
                source.read_exact(&mut buffer[..count]).await?;
                let ack = session.client.write_nowait(file, sent, &buffer[..count])?;
                sent += count as u64;
                pending.push_back((sent, ack));
            }
            let (end, ack) = pending.pop_front().expect("at least one outstanding WRITE");
            tokio::time::timeout(session.timeout, ack)
                .await
                .map_err(|_| SftpError::Timeout)??;
            progress(end, Some(total))?;
            window = depth;
        }
        Ok(())
    }
    .await;
    session.client.set_timeout(session.timeout.as_secs());
    result
}

/// Discard a caller-owned upload partial after checking it against the recorded
/// source. The caller must verify the endpoint and source identity, hold the
/// upload lock and supply the recorded partial path. Any missing-path or other
/// server status is returned to the caller.
pub async fn verify_and_remove_partial(
    session: &SftpSession,
    local_path: &Path,
    partial_path: impl AsRef<[u8]>,
    total: u64,
) -> Result<(), TransferError> {
    verify_and_remove_partial_from_checkpoint(session, local_path, partial_path, total, None).await
}

/// Discard an exclusively owned partial using the same checks as
/// [`UploadStart::FromCheckpoint`]. Supply its saved byte count, or `None`
/// to require a matching final window.
pub async fn verify_and_remove_partial_from_checkpoint(
    session: &SftpSession,
    local_path: &Path,
    partial_path: impl AsRef<[u8]>,
    total: u64,
    checkpoint: Option<u64>,
) -> Result<(), TransferError> {
    session
        .while_open(async {
            session
                .upload_channel()
                .await?
                .verify_and_remove_partial(local_path, partial_path.as_ref(), total, checkpoint)
                .await
        })
        .await
}

impl UploadSession {
    pub async fn verify_and_remove_partial(
        &mut self,
        local_path: &Path,
        partial_path: &[u8],
        total: u64,
        checkpoint: Option<u64>,
    ) -> Result<(), TransferError> {
        transfer(&self.transport, async {
            parent(partial_path)?;
            let (mut source, metadata) = open_upload_source(local_path).await?;
            if metadata.len() != total {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "upload source length changed",
                )
                .into());
            }
            let (file, _, size) = validated_partial(
                self,
                partial_path,
                &mut source,
                total,
                checkpoint,
                OpenFlags::READ,
            )
            .await?;
            self.client.close(file).await?;
            check_size(self.symlink_metadata(partial_path).await?, size)?;
            self.client.remove(partial_path).await?;
            Ok(())
        })
        .await
    }
}

async fn open_upload_partial(
    session: &UploadSession,
    path: &[u8],
    source: &mut tokio::fs::File,
    total: u64,
    start: UploadStart,
) -> Result<(SftpHandle, u64, u64), TransferError> {
    let checkpoint = match start {
        UploadStart::Create => {
            let file = session
                .client
                .open(
                    path,
                    OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::EXCLUDE,
                    FileAttributes::empty(),
                )
                .await?
                .handle;
            return Ok((file, 0, 0));
        }
        UploadStart::Resume => None,
        UploadStart::FromCheckpoint(offset) => Some(offset),
    };
    validated_partial(
        session,
        path,
        source,
        total,
        checkpoint,
        OpenFlags::READ | OpenFlags::WRITE,
    )
    .await
}

async fn validated_partial(
    session: &UploadSession,
    path: &[u8],
    source: &mut tokio::fs::File,
    total: u64,
    checkpoint: Option<u64>,
    flags: OpenFlags,
) -> Result<(SftpHandle, u64, u64), TransferError> {
    let size = partial_size(session.symlink_metadata(path).await?)?;
    if size > total {
        return Err(
            io::Error::new(io::ErrorKind::InvalidData, "partial exceeds source length").into(),
        );
    }
    if checkpoint.is_some_and(|acknowledged| acknowledged > size) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "partial is shorter than the acknowledged upload prefix",
        )
        .into());
    }
    let file = session
        .client
        .open(path, flags, FileAttributes::empty())
        .await?
        .handle;
    let verified = async {
        check_size(session.client.fstat(&file).await?.attrs, size)?;
        let offset = verify_boundary(session, source, &file, size, checkpoint).await?;
        check_size(session.symlink_metadata(path).await?, size)?;
        if flags.contains(OpenFlags::WRITE) {
            source.seek(SeekFrom::Start(offset)).await?;
        }
        Ok::<u64, TransferError>(offset)
    }
    .await;
    match verified {
        Ok(offset) => Ok((file, offset, size)),
        Err(error) => {
            let _ = session.client.close(file).await;
            Err(error)
        }
    }
}

fn parent(path: &[u8]) -> io::Result<Option<&[u8]>> {
    let mut parts = path.rsplitn(2, |&byte| byte == b'/');
    let name = parts.next().unwrap_or_default();
    if matches!(name, b"" | b"." | b"..") || path.contains(&0) || path.contains(&b'\\') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid remote upload path",
        ));
    }
    Ok(parts.next())
}

async fn ensure_absent(session: &UploadSession, path: &[u8]) -> Result<(), TransferError> {
    match session.symlink_metadata(path).await {
        Err(SftpError::Status(status)) if status.status_code == StatusCode::NoSuchFile => Ok(()),
        Err(error) => Err(error.into()),
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "upload destination already exists",
        )
        .into()),
    }
}

fn partial_size(attributes: FileAttributes) -> io::Result<u64> {
    if !attributes.file_type().is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "upload partial must be a regular file",
        ));
    }
    attributes.size.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "upload partial has unknown size",
        )
    })
}

fn check_size(attributes: FileAttributes, expected: u64) -> io::Result<()> {
    if partial_size(attributes)? != expected {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "upload partial changed during transfer",
        ));
    }
    Ok(())
}

async fn verify_boundary(
    session: &UploadSession,
    source: &mut tokio::fs::File,
    partial: &SftpHandle,
    size: u64,
    checkpoint: Option<u64>,
) -> io::Result<u64> {
    // A persisted count may lag behind the live acknowledgement stream.
    // Compare everything after it as well as the preceding boundary.
    let acknowledged = checkpoint.unwrap_or(size);
    let mut position = acknowledged.saturating_sub(LEGACY_WINDOW);
    // Old clients drained each 256 KiB group. New clients can leave a hole
    // across that boundary, but only within the final in-flight window.
    let tail = size - acknowledged;
    let legacy_start = tail.saturating_sub(1) / LEGACY_WINDOW * LEGACY_WINDOW;
    let in_flight = session.window as u64 * WRITE_BLOCK as u64;
    let sliding_start =
        tail.saturating_sub(in_flight).div_ceil(WRITE_BLOCK as u64) * WRITE_BLOCK as u64;
    let repair_from = acknowledged + legacy_start.min(sliding_start);
    source.seek(SeekFrom::Start(position)).await?;
    let capacity = (size - position).min(LEGACY_WINDOW) as usize;
    let mut local = vec![0u8; capacity];
    let mut remote = vec![0u8; capacity];
    while position < size {
        // Read the possibly incomplete group as one buffer aligned to the
        // original WRITE requests, even if the saved checkpoint was unaligned.
        let end = if position < repair_from {
            repair_from
        } else {
            size
        };
        let count = (end - position).min(LEGACY_WINDOW) as usize;
        let local = &mut local[..count];
        let remote = &mut remote[..count];
        source.read_exact(local).await?;
        session.read_exact_at(partial, position, remote).await?;
        if local != remote {
            if position == repair_from
                && let Some(offset) = interrupted_write_offset(local, remote)
            {
                return Ok(position + offset as u64);
            }
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "upload partial does not match source at resume boundary",
            ));
        }
        position += count as u64;
    }
    Ok(size)
}

// Old checkpoints contain no negotiated packet sizes. Accept only complete
// missing application writes followed by an applied write that extended EOF.
fn interrupted_write_offset(local: &[u8], remote: &[u8]) -> Option<usize> {
    let mut resume = remote.len();
    for (index, block) in remote.chunks(WRITE_BLOCK).enumerate() {
        let start = index * WRITE_BLOCK;
        let end = start + block.len();
        if block != &local[start..end] {
            if end == remote.len() || block.iter().any(|&byte| byte != 0) {
                return None;
            }
            resume = resume.min(start);
        }
    }
    Some(resume)
}
