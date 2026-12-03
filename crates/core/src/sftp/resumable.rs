use std::{io::SeekFrom, path::Path};

use tokio::io::{self, AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

use super::{
    SftpError, SftpSession, TransferError, fs, open_upload_source,
    protocol::{FileAttributes, OpenFlags, StatusCode},
    transfer,
};

// Limit outstanding writes between acknowledgements. A disconnected server
// may have applied only some requests from the last group, in any order.
// Verify that entire interval before treating its length as a restart offset.
// These sizes also describe the write boundaries of existing upload records.
const WRITE_WINDOW: u64 = 256 * 1024;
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
/// Progress is cumulative and includes only acknowledged batches. A full byte
/// count can precede a CLOSE or RENAME error. Only `Ok` confirms publication.
/// Cancelling this operation retires the channel, as with [`super::upload_file`].
pub async fn upload_resumable(
    session: &SftpSession,
    local_path: impl AsRef<Path>,
    partial_path: impl AsRef<[u8]>,
    final_path: impl AsRef<[u8]>,
    resume: impl Into<UploadStart>,
    mut progress: impl FnMut(u64, Option<u64>) -> Result<(), TransferError>,
) -> Result<u64, TransferError> {
    transfer(session, async {
        let partial_path = partial_path.as_ref();
        let final_path = final_path.as_ref();
        if partial_path == final_path || parent(partial_path)? != parent(final_path)? {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "partial and destination must be distinct siblings",
            )
            .into());
        }
        let (mut source, original) = open_upload_source(local_path.as_ref()).await?;
        let total = original.len();
        ensure_absent(session, final_path).await?;
        let (mut file, offset, partial_size) =
            open_upload_partial(session, partial_path, &mut source, total, resume.into()).await?;

        let copied = async {
            progress(offset, Some(total))?;
            let write_size = file.max_write_len().clamp(1, WRITE_BLOCK);
            let replay_bytes = partial_size - offset;
            let crosses_eof =
                partial_size < total && !replay_bytes.is_multiple_of(WRITE_BLOCK as u64);
            if replay_bytes > 0 && (write_size < WRITE_BLOCK || crosses_eof) {
                // A smaller packet could rewrite only part of an old hole. A
                // rejected WRITE spanning the old EOF could also leave a mix of
                // old data and a new hole when a later packet extends the file.
                // Both make the next retry ambiguous. Trim only after the caller
                // has accepted the verified offset.
                file.set_metadata(FileAttributes {
                    size: Some(offset),
                    ..FileAttributes::empty()
                })
                .await?;
            }
            let mut done = offset;
            let mut buffer = vec![0u8; write_size];
            while done < total {
                let end = done.saturating_add(WRITE_WINDOW).min(total);
                while done < end {
                    let count = (end - done).min(write_size as u64) as usize;
                    source.read_exact(&mut buffer[..count]).await?;
                    file.write_all(&buffer[..count]).await?;
                    if write_size < WRITE_BLOCK {
                        // The journal does not record negotiated packet sizes.
                        // Keep split writes contiguous across a disconnect.
                        file.wait_for_write_acks().await?;
                    }
                    done += count as u64;
                }
                file.flush().await?;
                progress(done, Some(total))?;
            }
            Ok::<(), TransferError>(())
        }
        .await;
        // On all errors, attempt CLOSE; preserve the original transfer failure.
        let closed = file.close().await;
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
        check_size(session.symlink_metadata(partial_path).await?, total)?;
        // Standard v3 RENAME is no-replace, including if the final name is
        // acquired after the earlier check. The POSIX extension overwrites.
        session.rename(partial_path, final_path).await?;
        Ok(total)
    })
    .await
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
    transfer(session, async {
        let partial_path = partial_path.as_ref();
        parent(partial_path)?;
        let (mut source, metadata) = open_upload_source(local_path).await?;
        if metadata.len() != total {
            return Err(
                io::Error::new(io::ErrorKind::InvalidData, "upload source length changed").into(),
            );
        }
        let (file, _, size) = validated_partial(
            session,
            partial_path,
            &mut source,
            total,
            checkpoint,
            OpenFlags::READ,
        )
        .await?;
        file.close().await?;
        check_size(session.symlink_metadata(partial_path).await?, size)?;
        session.remove_file(partial_path).await?;
        Ok(())
    })
    .await
}

async fn open_upload_partial(
    session: &SftpSession,
    path: &[u8],
    source: &mut tokio::fs::File,
    total: u64,
    start: UploadStart,
) -> Result<(fs::File, u64, u64), TransferError> {
    let checkpoint = match start {
        UploadStart::Create => {
            let file = session
                .open_with_flags(
                    path,
                    OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::EXCLUDE,
                )
                .await?;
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
    session: &SftpSession,
    path: &[u8],
    source: &mut tokio::fs::File,
    total: u64,
    checkpoint: Option<u64>,
    flags: OpenFlags,
) -> Result<(fs::File, u64, u64), TransferError> {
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
    let mut file = session.open_with_flags(path, flags).await?;
    let verified = async {
        check_size(file.metadata().await?, size)?;
        let offset = verify_boundary(source, &file, size, checkpoint).await?;
        check_size(session.symlink_metadata(path).await?, size)?;
        if flags.contains(OpenFlags::WRITE) {
            source.seek(SeekFrom::Start(offset)).await?;
            file.seek(SeekFrom::Start(offset)).await?;
        }
        Ok::<u64, TransferError>(offset)
    }
    .await;
    match verified {
        Ok(offset) => Ok((file, offset, size)),
        Err(error) => {
            let _ = file.close().await;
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

async fn ensure_absent(session: &SftpSession, path: &[u8]) -> Result<(), TransferError> {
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
    source: &mut tokio::fs::File,
    partial: &fs::File,
    size: u64,
    checkpoint: Option<u64>,
) -> io::Result<u64> {
    // Only the last group of writes could contain holes. The saved count can
    // lag by several acknowledged groups, so compare everything after it too.
    let acknowledged = checkpoint.unwrap_or(size);
    let mut position = acknowledged.saturating_sub(WRITE_WINDOW);
    // Every complete window preceding the group that extended EOF was flushed.
    // A retry starts a new sequence of windows at its initial progress report.
    let tail = size - acknowledged;
    let repair_from = acknowledged + tail.saturating_sub(1) / WRITE_WINDOW * WRITE_WINDOW;
    source.seek(SeekFrom::Start(position)).await?;
    let capacity = (size - position).min(WRITE_WINDOW) as usize;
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
        let count = (end - position).min(WRITE_WINDOW) as usize;
        let local = &mut local[..count];
        let remote = &mut remote[..count];
        source.read_exact(local).await?;
        partial.read_exact_at(position, remote).await?;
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
