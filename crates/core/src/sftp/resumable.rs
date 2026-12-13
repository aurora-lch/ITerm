use std::{collections::VecDeque, io::SeekFrom, path::Path};

use serde::{Deserialize, Serialize};
use tokio::io::{self, AsyncReadExt, AsyncSeekExt, BufReader};

use super::{
    SftpError, TransferError, UploadSession, open_upload_source,
    protocol::{FileAttributes, OpenFlags, SftpHandle, StatusCode},
    transfer,
};

/// Bytes verified before a saved checkpoint, and the group size that clients
/// before the sliding pipeline drained between writes.
const LEGACY_WINDOW: u64 = 256 * 1024;

/// The WRITE requests that a resumable upload sends into its partial file.
///
/// Recovery relies on the layout of the attempts that wrote the partial: holes
/// left by unacknowledged writes are whole requests within the final in-flight
/// window. Store the layout with the task's partial when the task first creates
/// it, and pass the same value to every attempt and to
/// [`UploadSession::verify_and_remove_partial`]. A partial recorded without a
/// layout was written by an earlier client and uses [`UploadLayout::V1`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum UploadLayout {
    /// 8 KiB writes, up to 16 in flight (128 KiB). Clients before the sliding
    /// pipeline also waited for each 256 KiB group to drain.
    V1,
    /// 32 KiB writes, up to 32 in flight (1 MiB). 32 KiB is the WRITE payload
    /// used when a server advertises no limit.
    #[default]
    V2,
}

impl UploadLayout {
    /// The layout for partials that a task creates now.
    pub const CURRENT: Self = Self::V2;
    /// The deepest pipeline of any layout, which bounds upstream backstop timers.
    pub(super) const MAX_WINDOW: usize = 32;

    /// Payload of each pipelined WRITE.
    const fn block(self) -> usize {
        match self {
            Self::V1 => 8 * 1024,
            Self::V2 => 32 * 1024,
        }
    }

    /// WRITE requests kept in flight once the first one is acknowledged.
    const fn window(self) -> usize {
        match self {
            Self::V1 => 16,
            Self::V2 => Self::MAX_WINDOW,
        }
    }

    fn in_flight(self) -> u64 {
        (self.block() * self.window()) as u64
    }

    /// Whether earlier clients may have drained this layout in 256 KiB groups.
    const fn grouped(self) -> bool {
        matches!(self, Self::V1)
    }
}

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

impl UploadSession {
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
    /// `layout` selects the WRITE requests. Use [`UploadLayout::CURRENT`] when
    /// creating a partial and record it with the task; every later attempt on
    /// that partial must pass the recorded layout.
    ///
    /// Progress is cumulative and includes only contiguous acknowledged writes. A full byte
    /// count can precede a CLOSE or RENAME error. Only `Ok` confirms publication.
    ///
    /// The session is consumed: the channel closes when the transfer finishes,
    /// fails or is cancelled. Cancellation and request timeouts end it at once.
    pub async fn upload_resumable(
        self,
        local_path: impl AsRef<Path>,
        partial_path: impl AsRef<[u8]>,
        final_path: impl AsRef<[u8]>,
        layout: UploadLayout,
        resume: impl Into<UploadStart>,
        mut progress: impl FnMut(u64, Option<u64>) -> Result<(), TransferError>,
    ) -> Result<u64, TransferError> {
        let partial_path = partial_path.as_ref();
        let final_path = final_path.as_ref();
        let session = &self;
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
            let (file, offset, partial_size) = open_upload_partial(
                session,
                partial_path,
                final_path,
                &mut source,
                total,
                resume.into(),
                layout,
            )
            .await?;

            let copied = async {
                progress(offset, Some(total))?;
                let block = layout.block();
                let plan = WritePlan::new(session.write_size(&file), layout);
                if plan.size == 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "server packet limit too small for WRITE",
                    )
                    .into());
                }
                let replay_bytes = partial_size - offset;
                let crosses_eof =
                    partial_size < total && !replay_bytes.is_multiple_of(block as u64);
                if replay_bytes > 0 && (plan.size < block || crosses_eof) {
                    // A smaller packet could rewrite only part of an old hole. A
                    // rejected WRITE spanning the old EOF could also leave a mix of
                    // old data and a new hole when a later packet extends the file.
                    // Both make the next retry ambiguous. Trim only after the caller
                    // has accepted the verified offset.
                    session
                        .timed(session.client.fsetstat(
                            &file,
                            FileAttributes {
                                size: Some(offset),
                                ..FileAttributes::empty()
                            },
                        ))
                        .await?;
                }
                write_confirmed(
                    session,
                    &file,
                    &mut source,
                    offset,
                    total,
                    plan,
                    &mut progress,
                )
                .await
            }
            .await;
            // On all errors, attempt CLOSE; preserve the original transfer failure.
            // After the last acknowledgement, FSYNC, CLOSE and the size check
            // are sent together. Servers process requests on one file in order,
            // so the results match sending them one at a time, and RENAME still
            // waits for all three.
            let (synced, closed, stored) = if copied.is_ok() {
                let synced = async {
                    if session.fsync {
                        session.timed(session.client.fsync(&file)).await?;
                    }
                    Ok::<(), SftpError>(())
                };
                let (synced, closed, stored) = tokio::join!(
                    synced,
                    session.timed(session.client.close(&file)),
                    session.symlink_metadata(partial_path),
                );
                (synced, closed, Some(stored))
            } else {
                let closed = session.timed(session.client.close(&file)).await;
                (Ok(()), closed, None)
            };
            copied?;
            synced?;
            closed?;
            let current = source.metadata().await?;
            if current.len() != total || original.modified()? != current.modified()? {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "upload source changed during transfer",
                )
                .into());
            }
            check_size(stored.expect("checked after every complete copy")?, total)?;
            // Standard v3 RENAME is no-replace, including if the final name is
            // acquired after the earlier check. The POSIX extension overwrites.
            session
                .timed(session.client.rename(partial_path, final_path))
                .await?;
            Ok(total)
        })
        .await
    }
}

/// WRITE payload and pipeline depth of one attempt.
#[derive(Clone, Copy)]
struct WritePlan {
    size: usize,
    depth: usize,
}

impl WritePlan {
    fn new(server_limit: usize, layout: UploadLayout) -> Self {
        let size = server_limit.min(layout.block());
        // Smaller server packets could leave holes that are not whole layout
        // blocks, so they are sent one at a time and leave a contiguous prefix.
        let depth = if size < layout.block() {
            1
        } else {
            layout.window()
        };
        Self { size, depth }
    }
}

async fn write_confirmed(
    session: &UploadSession,
    file: &SftpHandle,
    source: &mut tokio::fs::File,
    offset: u64,
    total: u64,
    WritePlan {
        size: write_size,
        depth,
    }: WritePlan,
    progress: &mut impl FnMut(u64, Option<u64>) -> Result<(), TransferError>,
) -> Result<(), TransferError> {
    // Each WRITE's deadline starts once it heads the acknowledgement queue. The
    // upstream send-time timer is only a backstop sized for a full window.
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

impl UploadSession {
    /// Discard an exclusively owned partial after checking it against the
    /// recorded source, using the same checks as [`UploadStart::FromCheckpoint`].
    /// Supply its saved byte count, or `None` to require a matching final window.
    /// The caller must verify the endpoint and source identity, hold the upload
    /// lock and supply the recorded partial path. Any missing-path or other
    /// server status is returned to the caller. Pass the partial's recorded
    /// [`UploadLayout`]. Consumes the session like [`Self::upload_resumable`].
    pub async fn verify_and_remove_partial(
        self,
        local_path: impl AsRef<Path>,
        partial_path: impl AsRef<[u8]>,
        layout: UploadLayout,
        total: u64,
        checkpoint: Option<u64>,
    ) -> Result<(), TransferError> {
        let local_path = local_path.as_ref();
        let partial_path = partial_path.as_ref();
        let session = &self;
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
                session,
                partial_path,
                None,
                &mut source,
                total,
                checkpoint,
                layout,
            )
            .await?;
            let (closed, stored) = tokio::join!(
                session.timed(session.client.close(&file)),
                session.symlink_metadata(partial_path),
            );
            closed?;
            check_size(stored?, size)?;
            session.timed(session.client.remove(partial_path)).await?;
            Ok(())
        })
        .await
    }
}

/// Open the partial, checking at the same time that the destination is absent.
async fn open_upload_partial(
    session: &UploadSession,
    path: &[u8],
    final_path: &[u8],
    source: &mut tokio::fs::File,
    total: u64,
    start: UploadStart,
    layout: UploadLayout,
) -> Result<(SftpHandle, u64, u64), TransferError> {
    let checkpoint = match start {
        UploadStart::Create => {
            let (absent, opened) = tokio::join!(
                ensure_absent(session, final_path),
                session.timed(session.client.open(
                    path,
                    OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::EXCLUDE,
                    FileAttributes::empty(),
                )),
            );
            return match (absent, opened) {
                (Ok(()), opened) => Ok((opened?.handle, 0, 0)),
                (Err(error), Ok(opened)) => {
                    // This attempt created the partial and reported no
                    // progress, so the caller has no record of it.
                    let file = opened.handle;
                    let _ = tokio::join!(
                        session.timed(session.client.close(&file)),
                        session.timed(session.client.remove(path)),
                    );
                    Err(error)
                }
                (Err(error), Err(_)) => Err(error),
            };
        }
        UploadStart::Resume => None,
        UploadStart::FromCheckpoint(offset) => Some(offset),
    };
    validated_partial(
        session,
        path,
        Some(final_path),
        source,
        total,
        checkpoint,
        layout,
    )
    .await
}

/// Open and verify an existing partial. With an upload `destination`, which
/// must be absent, the partial opens for writing; without one, read-only.
async fn validated_partial(
    session: &UploadSession,
    path: &[u8],
    destination: Option<&[u8]>,
    source: &mut tokio::fs::File,
    total: u64,
    checkpoint: Option<u64>,
    layout: UploadLayout,
) -> Result<(SftpHandle, u64, u64), TransferError> {
    let attributes = session.symlink_metadata(path);
    let (attributes, flags) = match destination {
        Some(final_path) => {
            let (absent, attributes) = tokio::join!(ensure_absent(session, final_path), attributes);
            absent?;
            (attributes?, OpenFlags::READ | OpenFlags::WRITE)
        }
        None => (attributes.await?, OpenFlags::READ),
    };
    let size = partial_size(attributes)?;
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
        .timed(session.client.open(path, flags, FileAttributes::empty()))
        .await?
        .handle;
    let verified = async {
        check_size(
            session.timed(session.client.fstat(&file)).await?.attrs,
            size,
        )?;
        let offset = verify_boundary(session, source, &file, size, checkpoint, layout).await?;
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
            let _ = session.timed(session.client.close(file)).await;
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
    layout: UploadLayout,
) -> io::Result<u64> {
    // A persisted count may lag behind the live acknowledgement stream.
    // Compare everything after it as well as the preceding boundary.
    let acknowledged = checkpoint.unwrap_or(size);
    let mut position = acknowledged.saturating_sub(LEGACY_WINDOW);
    // Holes left by unacknowledged writes lie within the final in-flight
    // window. Old clients also drained each 256 KiB group, so a hole in their
    // partials can start at the last group boundary instead.
    let tail = size - acknowledged;
    let block = layout.block() as u64;
    let sliding_start = tail.saturating_sub(layout.in_flight()).div_ceil(block) * block;
    let repair_start = if layout.grouped() {
        let group_start = tail.saturating_sub(1) / LEGACY_WINDOW * LEGACY_WINDOW;
        group_start.min(sliding_start)
    } else {
        sliding_start
    };
    let repair_from = acknowledged + repair_start;
    source.seek(SeekFrom::Start(position)).await?;
    // The prefix is compared in bounded chunks; the repair region, at most one
    // in-flight window or legacy group, is compared as a single buffer.
    let capacity = (repair_from - position)
        .min(LEGACY_WINDOW)
        .max(size - repair_from) as usize;
    let mut local = vec![0u8; capacity];
    let mut remote = vec![0u8; capacity];
    while position < size {
        // Read the possibly incomplete window as one buffer aligned to the
        // original WRITE requests, even if the saved checkpoint was unaligned.
        let count = if position < repair_from {
            (repair_from - position).min(LEGACY_WINDOW)
        } else {
            size - position
        } as usize;
        let local = &mut local[..count];
        let remote = &mut remote[..count];
        source.read_exact(local).await?;
        session.read_exact_at(partial, position, remote).await?;
        if local != remote {
            if position == repair_from
                && let Some(offset) = interrupted_write_offset(local, remote, layout.block())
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

// Accept only complete missing layout writes followed by an applied write that
// extended EOF. Records carry no negotiated packet sizes, so smaller gaps fail.
fn interrupted_write_offset(local: &[u8], remote: &[u8], block: usize) -> Option<usize> {
    let mut resume = remote.len();
    for (index, written) in remote.chunks(block).enumerate() {
        let start = index * block;
        let end = start + written.len();
        if written != &local[start..end] {
            if end == remote.len() || written.iter().any(|&byte| byte != 0) {
                return None;
            }
            resume = resume.min(start);
        }
    }
    Some(resume)
}
