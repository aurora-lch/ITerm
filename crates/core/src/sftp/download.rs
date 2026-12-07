use std::future::Future;

use tokio::io::{self, AsyncReadExt, AsyncWriteExt};

use super::{
    BUFFER_SIZE, SftpError, SftpSession, TransferError, fs,
    protocol::{FileAttributes, StatusCode},
    transfer,
};

/// Single-attempt download shared by the non-resumable helpers. Pausing and
/// resuming belong to [`super::download_resumable`], which keeps a durable
/// checkpoint instead of re-reading the delivered prefix.
pub(super) async fn download_with_destination(
    session: &SftpSession,
    remote_path: impl Into<russh_sftp::protocol::SftpString>,
    destination: impl Future<Output = io::Result<tokio::fs::File>>,
    mut progress: Option<impl FnMut(u64, Option<u64>)>,
) -> Result<u64, TransferError> {
    transfer(&session.transport, async {
        let mut source = session.open(remote_path).await?;
        let copied = async {
            let original = initial_attributes(&source).await?;
            let total = original.size;
            let mut done = 0u64;
            if let Some(report) = &mut progress {
                report(0, total);
            }
            let mut buffer = vec![0u8; BUFFER_SIZE];
            let mut read = read_chunk(&mut source, &mut buffer, &original, done).await?;
            let mut destination = destination.await?;
            while read > 0 {
                destination.write_all(&buffer[..read]).await?;
                done += read as u64;
                if let Some(report) = &mut progress {
                    destination.flush().await?;
                    report(done, total);
                }
                read = read_chunk(&mut source, &mut buffer, &original, done).await?;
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

pub(super) async fn initial_attributes(source: &fs::File) -> io::Result<FileAttributes> {
    match source.metadata().await {
        Ok(attributes) => Ok(attributes),
        Err(SftpError::Status(status))
            if matches!(
                status.status_code,
                StatusCode::OpUnsupported | StatusCode::PermissionDenied
            ) =>
        {
            Ok(FileAttributes::empty())
        }
        Err(error) => Err(io::Error::from(error)),
    }
}

/// Read the next chunk after `done` bytes, checking it against the size and
/// modification time observed when the file was opened.
async fn read_chunk(
    source: &mut fs::File,
    buffer: &mut [u8],
    original: &FileAttributes,
    done: u64,
) -> io::Result<usize> {
    let count = source.read(buffer).await?;
    if count == 0 {
        check_metadata(source, original).await?;
    }
    if let Some(total) = original.size {
        let end = done + count as u64;
        if end > total {
            return Err(source_changed());
        }
        if count == 0 && end < total {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "download ended before the reported source size",
            ));
        }
    }
    Ok(count)
}

pub(super) async fn check_metadata(source: &fs::File, original: &FileAttributes) -> io::Result<()> {
    if original.size.is_some() || original.mtime.is_some() {
        let current = source.metadata().await?;
        if (original.size.is_some() && original.size != current.size)
            || (original.mtime.is_some() && original.mtime != current.mtime)
        {
            return Err(source_changed());
        }
    }
    Ok(())
}

pub(super) fn source_changed() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "download source changed during transfer",
    )
}
