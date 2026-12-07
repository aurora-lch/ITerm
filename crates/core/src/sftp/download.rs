use std::{future::Future, io::SeekFrom};

use sha2::{Digest, Sha256};
use tokio::{
    io::{self, AsyncReadExt, AsyncSeekExt, AsyncWriteExt},
    sync::watch,
};

use super::{
    BUFFER_SIZE, SftpError, SftpSession, TransferError, fs,
    protocol::{FileAttributes, StatusCode},
    transfer,
};

pub(super) async fn download_with_destination(
    session: &SftpSession,
    remote_path: impl Into<russh_sftp::protocol::SftpString>,
    destination: impl Future<Output = io::Result<tokio::fs::File>>,
    mut progress: Option<impl FnMut(u64, Option<u64>)>,
    mut paused: Option<watch::Receiver<bool>>,
) -> Result<u64, TransferError> {
    transfer(&session.transport, async {
        let mut source = session.open(remote_path).await?;
        let copied = async {
            let original = initial_attributes(&source).await?;
            let total = original.size;
            let mut reader = DownloadReader {
                source: &mut source,
                original,
                done: 0,
                pause: paused.as_mut().map(|signal| DownloadPause {
                    signal,
                    prefix: Sha256::new(),
                }),
            };
            if let Some(report) = &mut progress {
                report(0, total);
            }
            let mut buffer = vec![0u8; BUFFER_SIZE];
            let mut read = reader.read(&mut buffer).await?;
            let mut destination = destination.await?;
            while read > 0 {
                destination.write_all(&buffer[..read]).await?;
                if let Some(report) = &mut progress {
                    destination.flush().await?;
                    report(reader.done, total);
                }
                read = reader.read(&mut buffer).await?;
            }
            destination.flush().await?;
            Ok::<u64, io::Error>(reader.done)
        }
        .await;
        let closed = source.close().await;
        let bytes = copied?;
        closed?;
        // A pause can arrive during the final flush or CLOSE after all bytes were verified.
        if let Some(signal) = &mut paused {
            signal
                .wait_for(|paused| !paused)
                .await
                .map_err(controller_closed)?;
        }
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

struct DownloadReader<'a> {
    source: &'a mut fs::File,
    original: FileAttributes,
    done: u64,
    pause: Option<DownloadPause<'a>>,
}

impl DownloadReader<'_> {
    async fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let count = match &mut self.pause {
            Some(pause) => {
                pause
                    .read(self.source, buffer, self.done, &self.original)
                    .await?
            }
            None => read_chunk(self.source, buffer, &self.original).await?,
        };
        self.done += count as u64;
        if let Some(total) = self.original.size {
            if self.done > total {
                return Err(source_changed());
            }
            if count == 0 && self.done < total {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "download ended before the reported source size",
                ));
            }
        }
        Ok(count)
    }
}

struct DownloadPause<'a> {
    signal: &'a mut watch::Receiver<bool>,
    prefix: Sha256,
}

impl DownloadPause<'_> {
    async fn read(
        &mut self,
        source: &mut fs::File,
        buffer: &mut [u8],
        done: u64,
        original: &FileAttributes,
    ) -> io::Result<usize> {
        let mut verify = false;
        loop {
            // A complete pause/resume cycle may also arrive during a local write.
            let paused = {
                let state = self.signal.borrow_and_update();
                verify |= state.has_changed() || *state;
                *state
            };
            if paused {
                self.signal
                    .wait_for(|paused| !paused)
                    .await
                    .map_err(controller_closed)?;
            }
            tokio::select! {
                biased;
                Ok(()) = self.signal.changed() => verify = true,
                result = async {
                    if verify {
                        // Seeking drops buffered data and timed requests from the old read pipeline.
                        source.seek(SeekFrom::Start(0)).await?;
                        check_metadata(source, original).await?;
                        verify_prefix(source, buffer, done, &self.prefix).await?;
                    }
                    read_chunk(source, buffer, original).await
                } => {
                    let count = result?;
                    self.prefix.update(&buffer[..count]);
                    return Ok(count);
                }
            }
        }
    }
}

async fn read_chunk(
    source: &mut fs::File,
    buffer: &mut [u8],
    original: &FileAttributes,
) -> io::Result<usize> {
    let count = source.read(buffer).await?;
    if count == 0 {
        check_metadata(source, original).await?;
    }
    Ok(count)
}

pub(super) async fn verify_prefix(
    source: &mut fs::File,
    buffer: &mut [u8],
    mut remaining: u64,
    expected: &Sha256,
) -> io::Result<()> {
    let mut actual = Sha256::new();
    while remaining > 0 {
        let count = remaining.min(buffer.len() as u64) as usize;
        source.read_exact(&mut buffer[..count]).await?;
        actual.update(&buffer[..count]);
        remaining -= count as u64;
    }
    if actual.finalize() != expected.clone().finalize() {
        return Err(source_changed());
    }
    Ok(())
}

fn controller_closed(_: watch::error::RecvError) -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "download controller closed")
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
