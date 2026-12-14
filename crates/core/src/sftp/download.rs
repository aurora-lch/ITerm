use std::future::Future;

use tokio::io::{self, AsyncWriteExt};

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
        // Requests discarded after a short read or EOF stay queued on the server,
        // so the EOF check and CLOSE also wait under stall deadlines.
        let mut pipeline = None;
        let copied = async {
            let original = initial_attributes(&source).await?;
            let total = original.size;
            let mut done = 0u64;
            if let Some(report) = &mut progress {
                report(0, total);
            }
            let mut buffer = vec![0u8; BUFFER_SIZE];
            let pipeline = pipeline.insert(session.pipeline());
            let mut read = pipeline.read(&mut source, &mut buffer).await?;
            check_bounds(&original, done, read)?;
            if read == 0 {
                // Validate an empty source before the destination can be truncated.
                pipeline.wait(check_eof(&source, &original, done)).await?;
                let mut destination = destination.await?;
                destination.flush().await?;
                return Ok(0);
            }
            let mut destination = destination.await?;
            while read > 0 {
                destination.write_all(&buffer[..read]).await?;
                done += read as u64;
                if let Some(report) = &mut progress {
                    destination.flush().await?;
                    report(done, total);
                }
                read = pipeline.read(&mut source, &mut buffer).await?;
                check_bounds(&original, done, read)?;
            }
            pipeline.wait(check_eof(&source, &original, done)).await?;
            destination.flush().await?;
            Ok::<u64, TransferError>(done)
        }
        .await;
        let closed = match &pipeline {
            Some(pipeline) => pipeline.wait(source.close()).await,
            None => source.close().await.map_err(TransferError::from),
        };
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

/// Reject a chunk that extends past the size observed when the file was opened.
fn check_bounds(original: &FileAttributes, done: u64, count: usize) -> io::Result<()> {
    if original
        .size
        .is_some_and(|total| done + count as u64 > total)
    {
        return Err(source_changed());
    }
    Ok(())
}

/// At EOF, the source must be unchanged and as long as it was when opened.
async fn check_eof(source: &fs::File, original: &FileAttributes, done: u64) -> io::Result<()> {
    check_metadata(source, original).await?;
    if original.size.is_some_and(|size| done < size) {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "download ended before the reported source size",
        ));
    }
    Ok(())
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
