use std::{io::SeekFrom, path::Path};

use tokio::io::{self, AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

use super::{
    BUFFER_SIZE, SftpError, SftpSession, TransferError, fs, open_upload_source,
    protocol::{FileAttributes, OpenFlags, StatusCode},
    transfer,
};

// Limit outstanding writes between acknowledgements. A disconnected server
// may have applied only some requests from the last group, in any order.
// Verify that entire interval before treating its length as a restart offset.
const WRITE_WINDOW: u64 = 256 * 1024;

/// Upload through a caller-owned partial file, publishing with standard SFTP v3
/// RENAME after all writes and CLOSE succeed. The two names must be distinct
/// siblings in a directory controlled by the caller. RENAME refuses an
/// existing destination. A lost rename reply leaves publication uncertain.
///
/// Pass `resume = false` to create the partial exclusively. The first progress
/// callback records ownership before any data is written. On subsequent
/// attempts, pass `true` only for this transfer's previously created partial
/// and unchanged source. Its actual size and final write window are checked
/// before reporting the initial offset and writing the suffix. Callback errors
/// stop the upload, leaving the partial available for a later attempt.
///
/// Progress is cumulative and includes only acknowledged batches. A full byte
/// count can precede a CLOSE or RENAME error. Only `Ok` confirms publication.
/// Cancelling this operation retires the channel, as with [`super::upload_file`].
pub async fn upload_resumable(
    session: &SftpSession,
    local_path: impl AsRef<Path>,
    partial_path: &str,
    final_path: &str,
    resume: bool,
    mut progress: impl FnMut(u64, Option<u64>) -> Result<(), TransferError>,
) -> Result<u64, TransferError> {
    transfer(session, async {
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
        let (mut file, offset) = if resume {
            validated_partial(
                session,
                partial_path,
                &mut source,
                total,
                OpenFlags::READ | OpenFlags::WRITE,
            )
            .await?
        } else {
            let file = session
                .open_with_flags(
                    partial_path,
                    OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::EXCLUDE,
                )
                .await?;
            (file, 0)
        };

        let copied = async {
            progress(offset, Some(total))?;
            let mut done = offset;
            let mut buffer = vec![0u8; BUFFER_SIZE];
            while done < total {
                let end = done.saturating_add(WRITE_WINDOW).min(total);
                while done < end {
                    let count = (end - done).min(BUFFER_SIZE as u64) as usize;
                    source.read_exact(&mut buffer[..count]).await?;
                    file.write_all(&buffer[..count]).await?;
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
    partial_path: &str,
    total: u64,
) -> Result<(), TransferError> {
    transfer(session, async {
        parent(partial_path)?;
        let (mut source, metadata) = open_upload_source(local_path).await?;
        if metadata.len() != total {
            return Err(
                io::Error::new(io::ErrorKind::InvalidData, "upload source length changed").into(),
            );
        }
        let (file, offset) =
            validated_partial(session, partial_path, &mut source, total, OpenFlags::READ).await?;
        file.close().await?;
        check_size(session.symlink_metadata(partial_path).await?, offset)?;
        session.remove_file(partial_path).await?;
        Ok(())
    })
    .await
}

async fn validated_partial(
    session: &SftpSession,
    path: &str,
    source: &mut tokio::fs::File,
    total: u64,
    flags: OpenFlags,
) -> Result<(fs::File, u64), TransferError> {
    let offset = partial_size(session.symlink_metadata(path).await?)?;
    if offset > total {
        return Err(
            io::Error::new(io::ErrorKind::InvalidData, "partial exceeds source length").into(),
        );
    }
    let mut file = session.open_with_flags(path, flags).await?;
    let verified = async {
        check_size(file.metadata().await?, offset)?;
        verify_boundary(source, &mut file, offset).await?;
        check_size(session.symlink_metadata(path).await?, offset)?;
        Ok::<(), TransferError>(())
    }
    .await;
    if let Err(error) = verified {
        let _ = file.close().await;
        return Err(error);
    }
    Ok((file, offset))
}

fn parent(path: &str) -> io::Result<Option<&str>> {
    let parts = path.rsplit_once('/');
    let name = parts.map_or(path, |(_, name)| name);
    if matches!(name, "" | "." | "..") || path.contains(['\0', '\\']) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid remote upload path",
        ));
    }
    Ok(parts.map(|(parent, _)| parent))
}

async fn ensure_absent(session: &SftpSession, path: &str) -> Result<(), TransferError> {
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
    partial: &mut fs::File,
    offset: u64,
) -> io::Result<()> {
    let start = offset.saturating_sub(WRITE_WINDOW);
    source.seek(SeekFrom::Start(start)).await?;
    partial.seek(SeekFrom::Start(start)).await?;
    let mut local = vec![0u8; BUFFER_SIZE];
    let mut remote = vec![0u8; BUFFER_SIZE];
    let mut remaining = offset - start;
    while remaining > 0 {
        let count = remaining.min(BUFFER_SIZE as u64) as usize;
        source.read_exact(&mut local[..count]).await?;
        partial.read_exact(&mut remote[..count]).await?;
        if local[..count] != remote[..count] {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "upload partial does not match source at resume boundary",
            ));
        }
        remaining -= count as u64;
    }
    Ok(())
}
