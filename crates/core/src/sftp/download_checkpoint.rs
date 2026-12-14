//! Checkpointed downloads into an exclusively owned local partial.
use std::{future::Future, io::SeekFrom};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::{
    fs::File,
    io::{self, AsyncReadExt, AsyncSeekExt, AsyncWriteExt},
    sync::watch,
};

use super::{
    Pipeline, SftpSession, TransferError,
    download::{check_metadata, initial_attributes, source_changed},
    fs,
    protocol::FileAttributes,
    transfer,
};

const SAMPLE_BYTES: u64 = 64 * 1024;
const CHECKPOINT_INTERVAL: u64 = 4 * 1024 * 1024;
const BUFFER_BYTES: usize = 256 * 1024;

/// The contiguous prefix synced to the partial, with the original handle attributes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DownloadCheckpoint {
    pub size: Option<u64>,
    pub mtime: Option<u32>,
    pub completed: u64,
    pub sha256: [u8; 32],
}

#[derive(Clone, Copy, Debug)]
pub enum DownloadStart {
    /// Start in a newly created, empty, read/write partial.
    Create,
    /// Continue a previously synced checkpoint. Strict mode verifies the whole
    /// remote prefix; it is mandatory when either attribute cannot be compared.
    Resume {
        checkpoint: DownloadCheckpoint,
        strict: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DownloadOutcome {
    Paused(u64),
    Complete(u64),
}

impl DownloadStart {
    fn completed(self) -> u64 {
        match self {
            Self::Create => 0,
            Self::Resume { checkpoint, .. } => checkpoint.completed,
        }
    }
}

/// Continue a download on a dedicated SFTP channel, which this call consumes:
/// the transfer owns the channel and closes it when it returns, pauses or is
/// cancelled, as [`super::UploadSession`] does for uploads. The caller authenticates the
/// endpoint, locks the job, and keeps its read/write partial exclusively owned
/// through publication. Calls to `checkpoint` follow local flush and sync. Store
/// each record atomically, alongside the identity of this partial and remote path.
/// Ordinary progress includes bytes since the latest durable record.
///
/// On resume, the local prefix must match the saved digest. With matching known
/// size and mtime, fast mode samples its first and last 64 KiB on the remote.
/// Same-size, same-mtime rewrites outside these samples require strict mode.
/// Any uncommitted local tail is trimmed only after all continuity checks pass.
/// Pausing retires this channel. Pausing during OPEN or verification preserves
/// the previous checkpoint. Only `Complete` confirms verified EOF and remote CLOSE.
pub async fn download_resumable(
    session: SftpSession,
    remote_path: impl Into<russh_sftp::protocol::SftpString>,
    partial: &mut File,
    start: DownloadStart,
    mut paused: watch::Receiver<bool>,
    mut progress: impl FnMut(u64, Option<u64>),
    mut checkpoint: impl FnMut(DownloadCheckpoint) -> Result<(), TransferError>,
) -> Result<DownloadOutcome, TransferError> {
    let result = transfer(&session.transport, async {
        let mut buffer = vec![0; BUFFER_BYTES];
        let opened = until_pause(&mut paused, async {
            let mut source = session.open(remote_path).await?;
            let attributes = initial_attributes(&source).await?;
            let pipeline = session.pipeline();
            let (record, hash) = verify_start(
                start,
                partial,
                &mut source,
                &attributes,
                &mut buffer,
                &pipeline,
            )
            .await?;
            Ok::<_, TransferError>((source, attributes, record, hash))
        })
        .await;
        let Some(opened) = opened else {
            return Ok(DownloadOutcome::Paused(start.completed()));
        };
        let (mut source, attributes, mut record, mut hash) = opened?;
        let total = attributes.size.or(record.size);
        let mut done = record.completed;
        // Verification may have moved either cursor. Never append to uncommitted bytes.
        partial.set_len(done).await?;
        partial.seek(SeekFrom::Start(done)).await?;
        source.seek(SeekFrom::Start(done)).await?;
        save(partial, done, &hash, &mut record, &mut checkpoint).await?;
        progress(done, total);

        let pipeline = session.pipeline();
        loop {
            let read = until_pause(&mut paused, pipeline.read(&mut source, &mut buffer)).await;
            let count = match read {
                None => break,
                Some(Err(error)) => {
                    // Keep the contiguous bytes written before the failed READ.
                    if done > record.completed {
                        save(partial, done, &hash, &mut record, &mut checkpoint).await?;
                    }
                    return Err(error);
                }
                Some(Ok(0)) => {
                    if total.is_some_and(|size| done != size) {
                        return Err(io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            "download ended before the reported source size",
                        )
                        .into());
                    }
                    let Some(checked) = until_pause(
                        &mut paused,
                        pipeline.wait(check_metadata(&source, &attributes)),
                    )
                    .await
                    else {
                        break;
                    };
                    checked?;
                    if done > record.completed {
                        save(partial, done, &hash, &mut record, &mut checkpoint).await?;
                    }
                    // Discarded read-ahead requests can still precede CLOSE.
                    let Some(closed) =
                        until_pause(&mut paused, pipeline.wait(source.close())).await
                    else {
                        break;
                    };
                    closed?;
                    return Ok(DownloadOutcome::Complete(done));
                }
                Some(Ok(count)) => count,
            };
            let end = done.checked_add(count as u64).ok_or_else(source_changed)?;
            if total.is_some_and(|size| end > size) {
                return Err(source_changed().into());
            }
            partial.write_all(&buffer[..count]).await?;
            // Tokio may still have a blocking write in flight. Observe its result
            // before counting these bytes; durable sync remains a checkpoint operation.
            partial.flush().await?;
            done = end;
            hash.update(&buffer[..count]);
            // The first visible bytes establish a recoverable partial. Later UI
            // reports can precede the next disk sync and journal transaction.
            if record.completed == 0 {
                save(partial, done, &hash, &mut record, &mut checkpoint).await?;
            }
            progress(done, total);
            if done - record.completed >= CHECKPOINT_INTERVAL {
                save(partial, done, &hash, &mut record, &mut checkpoint).await?;
            }
        }
        if done > record.completed {
            save(partial, done, &hash, &mut record, &mut checkpoint).await?;
        }
        Ok(DownloadOutcome::Paused(done))
    })
    .await;
    if matches!(result, Ok(DownloadOutcome::Paused(_))) {
        // A stalled READ or CLOSE must not hold a paused worker or an SSH lease.
        session.transport.retire();
    }
    result
}

async fn until_pause<T>(
    paused: &mut watch::Receiver<bool>,
    operation: impl Future<Output = T>,
) -> Option<T> {
    tokio::select! {
        biased;
        Ok(_) = paused.wait_for(|value| *value) => None,
        result = operation => Some(result),
    }
}

async fn save(
    partial: &mut File,
    done: u64,
    hash: &Sha256,
    record: &mut DownloadCheckpoint,
    checkpoint: &mut impl FnMut(DownloadCheckpoint) -> Result<(), TransferError>,
) -> Result<(), TransferError> {
    partial.flush().await?;
    partial.sync_data().await?;
    record.completed = done;
    record.sha256 = hash.clone().finalize().into();
    checkpoint(*record)
}

async fn verify_start(
    start: DownloadStart,
    partial: &mut File,
    source: &mut fs::File,
    attributes: &FileAttributes,
    buffer: &mut [u8],
    pipeline: &Pipeline<'_>,
) -> Result<(DownloadCheckpoint, Sha256), TransferError> {
    let meta = partial.metadata().await?;
    if !meta.is_file() {
        return Err(invalid_partial().into());
    }
    let mut hash = Sha256::new();
    let DownloadStart::Resume { checkpoint, strict } = start else {
        if meta.len() != 0 {
            return Err(invalid_partial().into());
        }
        return Ok((
            DownloadCheckpoint {
                size: attributes.size,
                mtime: attributes.mtime,
                completed: 0,
                sha256: hash.clone().finalize().into(),
            },
            hash,
        ));
    };
    let offset = checkpoint.completed;
    let size = checkpoint.size.zip(attributes.size);
    let time = checkpoint.mtime.zip(attributes.mtime);
    if size.is_some_and(|(old, new)| old != new)
        || time.is_some_and(|(old, new)| old != new)
        || attributes
            .size
            .or(checkpoint.size)
            .is_some_and(|len| offset > len)
    {
        return Err(source_changed().into());
    }
    if offset > meta.len() {
        return Err(invalid_partial().into());
    }
    partial.seek(SeekFrom::Start(0)).await?;
    let mut remaining = offset;
    while remaining > 0 {
        let count = remaining.min(buffer.len() as u64) as usize;
        partial.read_exact(&mut buffer[..count]).await?;
        hash.update(&buffer[..count]);
        remaining -= count as u64;
    }
    if <[u8; 32]>::from(hash.clone().finalize()) != checkpoint.sha256 {
        return Err(invalid_partial().into());
    }
    if strict || size.is_none() || time.is_none() {
        verify_prefix(source, buffer, offset, &hash, pipeline).await?;
    } else if offset > 0 {
        let first = if offset <= 2 * SAMPLE_BYTES {
            offset
        } else {
            SAMPLE_BYTES
        };
        let last = offset.saturating_sub(SAMPLE_BYTES).max(first);
        let (local, remote) = buffer.split_at_mut(buffer.len() / 2);
        for (start, length) in [(0, first), (last, offset - last)] {
            if length == 0 {
                continue;
            }
            let len = length as usize;
            partial.seek(SeekFrom::Start(start)).await?;
            partial.read_exact(&mut local[..len]).await?;
            read_sample(source, start, &mut remote[..len], pipeline).await?;
            if local[..len] != remote[..len] {
                return Err(source_changed().into());
            }
        }
    }
    Ok((checkpoint, hash))
}

// A seek resets the upstream read-ahead window. Probe once at each offset so
// short replies cannot enqueue a whole window beyond a verification sample.
async fn read_sample(
    source: &mut fs::File,
    mut offset: u64,
    mut bytes: &mut [u8],
    pipeline: &Pipeline<'_>,
) -> Result<(), TransferError> {
    while !bytes.is_empty() {
        source.seek(SeekFrom::Start(offset)).await?;
        let count = pipeline.read(source, bytes).await?;
        if count == 0 {
            return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into());
        }
        offset += count as u64;
        bytes = &mut bytes[count..];
    }
    Ok(())
}

async fn verify_prefix(
    source: &mut fs::File,
    buffer: &mut [u8],
    mut remaining: u64,
    expected: &Sha256,
    pipeline: &Pipeline<'_>,
) -> Result<(), TransferError> {
    let mut actual = Sha256::new();
    while remaining > 0 {
        let wanted = remaining.min(buffer.len() as u64) as usize;
        let count = pipeline.read(source, &mut buffer[..wanted]).await?;
        if count == 0 {
            return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into());
        }
        actual.update(&buffer[..count]);
        remaining -= count as u64;
    }
    if actual.finalize() != expected.clone().finalize() {
        return Err(source_changed().into());
    }
    Ok(())
}

fn invalid_partial() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "local download partial does not match its checkpoint",
    )
}
