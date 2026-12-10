use std::{io, path::PathBuf};

use crate::i18n::tr_args;
use iterm_core::sftp;
use tokio::{
    fs::File,
    io::AsyncWriteExt,
    runtime::{Handle, RuntimeFlavor},
    sync::watch,
};
use uuid::Uuid;

use super::{
    FilesBackend, PendingDownload, PendingUpload, RemoteEntry, display_remote_path,
    download_journal::DownloadLease, operation_error, operations, remote_path_bytes,
};

#[derive(Clone, Copy, Debug)]
pub enum DownloadAttempt {
    New(Uuid),
    Resume { id: Uuid, strict: bool },
}

async fn journal_task<T: Send + 'static>(
    operation: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tokio::task::spawn_blocking(operation)
        .await
        .map_err(|error| operation_error("files-download-journal-failed", error))?
}

// A cancelled Tokio file write can still be running on the blocking pool.
// Keep the journal lease until that write finishes, including on tab close.
struct DownloadWriter<'a> {
    parts: Option<(DownloadLease, File)>,
    backend: &'a FilesBackend,
}

impl Drop for DownloadWriter<'_> {
    fn drop(&mut self) {
        let Some((mut lease, file)) = self.parts.take() else {
            return;
        };
        if !self.backend.is_open() {
            lease.keep();
        }
        if let Err(mut file) = file.try_into_std() {
            self.backend.runtime.spawn(async move {
                let _ = file.flush().await;
                drop(file);
                drop(lease);
            });
        }
    }
}

impl FilesBackend {
    pub async fn stage_remote_file(
        &self,
        source: &FilesBackend,
        entry: RemoteEntry,
        directory: String,
    ) -> Result<PendingUpload, String> {
        let (_, name) = operations::entry_parts(&entry)?;
        operations::mutation_path(&directory, name)?;
        let name = name.to_owned();
        self.while_connected(async {
            let mut temporary = source
                .while_connected(async {
                    let channel = source.open_channel().await?;
                    let attributes = operations::inspect(&channel, &entry.path, &entry).await?;
                    if !attributes.file_type().is_file() {
                        return Err(tr_args("files-relay-regular", &[("name", &entry.name)]));
                    }
                    let journal = self.uploads.clone();
                    let (file, path) = tokio::task::spawn_blocking(move || journal.relay_file())
                        .await
                        .map_err(|e| operation_error("files-upload-journal-failed", e))??
                        .into_parts();
                    let bytes = sftp::download_to_file(
                        &channel,
                        remote_path_bytes(&entry.path)?,
                        tokio::fs::File::from_std(file),
                    )
                    .await
                    .map_err(|e| operation_error("files-download-failed", e))?;
                    if attributes.size.is_some_and(|expected| expected != bytes) {
                        return Err(tr_args(
                            "files-fs-path-changed",
                            &[("path", &display_remote_path(&entry.path))],
                        ));
                    }
                    Ok(path)
                })
                .await?;
            let backend = self.clone();
            // Transfer ownership from the download guard to a durable upload record.
            // A cancelled partial download drops the guard and never starts an upload.
            tokio::task::spawn_blocking(move || {
                let lease =
                    backend.reserve_upload(temporary.to_path_buf(), &directory, Some(&name))?;
                temporary.disable_cleanup(true);
                Ok(lease.record.pending())
            })
            .await
            .map_err(|e| operation_error("files-upload-journal-failed", e))?
        })
        .await
    }

    pub async fn pending_downloads(&self) -> Result<Vec<PendingDownload>, String> {
        let journal = self.downloads.clone();
        journal_task(move || journal.pending()).await
    }

    pub async fn discard_download(&self, id: Uuid) -> Result<Option<PathBuf>, String> {
        let journal = self.downloads.clone();
        journal_task(move || journal.discard(id)).await
    }

    pub async fn run_download(
        &self,
        attempt: DownloadAttempt,
        remote: String,
        name: String,
        directory: PathBuf,
        progress: impl FnMut(u64, Option<u64>) + Send,
        mut paused: watch::Receiver<bool>,
    ) -> Result<Option<(u64, PathBuf)>, String> {
        let journal = self.downloads.clone();
        let (lease, published) = journal_task(move || {
            let mut lease = match attempt {
                DownloadAttempt::New(id) => journal.create(id, remote, name, directory)?,
                DownloadAttempt::Resume { id, .. } => journal.claim(id)?,
            };
            let published = lease.published()?;
            Ok((lease, published))
        })
        .await?;
        let checkpoint = lease.checkpoint();
        if let Some(path) = published {
            return Ok(Some((checkpoint.map_or(0, |cp| cp.completed), path)));
        }
        let remote = lease.remote().to_owned();
        let file = File::from_std(lease.file()?);
        let mut writer = DownloadWriter {
            parts: Some((lease, file)),
            backend: self,
        };
        let (lease, file) = writer.parts.as_mut().unwrap();
        // Reconciliation, publication and cleanup are local. Once the server has
        // acknowledged CLOSE, losing the connection must not mask a saved download.
        // Wait for a download slot first; pausing while queued keeps the record.
        let (_slot, channel) = tokio::select! {
            biased;
            Ok(_) = paused.wait_for(|stop| *stop) => {
                lease.keep();
                return Ok(None);
            }
            opened = self.while_connected(async {
                let slot = self
                    .download_slots
                    .clone()
                    .acquire_owned()
                    .await
                    .expect("download slots are never closed");
                Ok((slot, self.open_channel().await?))
            }) => opened?,
        };
        let connection = channel.connection_id().as_u64();
        let start = match checkpoint {
            Some(checkpoint) => sftp::DownloadStart::Resume {
                checkpoint,
                strict: matches!(attempt, DownloadAttempt::Resume { strict: true, .. })
                    || lease.same_connection(connection),
            },
            None => sftp::DownloadStart::Create,
        };
        let outcome = self
            .while_connected(async {
                sftp::download_resumable(
                    channel,
                    remote_path_bytes(&remote)?,
                    file,
                    start,
                    paused,
                    progress,
                    |checkpoint| {
                        // A local journal can live on a slow volume. Hand the desktop's
                        // Tokio worker to other SSH jobs while committing the checkpoint.
                        let mut save = || lease.save(checkpoint, connection);
                        let saved =
                            if Handle::current().runtime_flavor() == RuntimeFlavor::MultiThread {
                                tokio::task::block_in_place(save)
                            } else {
                                save()
                            };
                        saved.map_err(|e| io::Error::other(e).into())
                    },
                )
                .await
                .map_err(|error| operation_error("files-download-failed", error))
            })
            .await;
        // A failed READ can precede transport notification, even at offset zero.
        if outcome.is_err() && lease.checkpoint().is_some() {
            lease.keep();
        }
        match outcome? {
            sftp::DownloadOutcome::Paused(_) => {
                lease.keep();
                Ok(None)
            }
            sftp::DownloadOutcome::Complete(bytes) => {
                let (mut lease, file) = writer.parts.take().unwrap();
                drop(file);
                journal_task(move || lease.publish().map(|path| Some((bytes, path)))).await
            }
        }
    }

    #[cfg(test)]
    pub async fn download(
        &self,
        remote: String,
        directory: PathBuf,
    ) -> Result<(u64, PathBuf), String> {
        let name = display_remote_path(remote.rsplit('/').next().unwrap_or_default());
        let (_control, paused) = watch::channel(false);
        self.download_with_progress(remote, name, directory, |_, _| {}, paused)
            .await
    }

    #[cfg(test)]
    pub async fn download_with_progress(
        &self,
        remote: String,
        name: String,
        directory: PathBuf,
        progress: impl FnMut(u64, Option<u64>) + Send,
        paused: watch::Receiver<bool>,
    ) -> Result<(u64, PathBuf), String> {
        self.run_download(
            DownloadAttempt::New(Uuid::new_v4()),
            remote,
            name,
            directory,
            progress,
            paused,
        )
        .await
        .map(|result| result.expect("test did not request a pause"))
    }
}

pub(super) fn numbered_filename(name: &str, copy: u64) -> String {
    let dot = name.rfind('.').filter(|&dot| dot > 0).unwrap_or(name.len());
    let (stem, extension) = name.split_at(dot);
    let suffix = format!(" ({copy}){extension}");
    if suffix.len() >= 255 {
        return format!("download ({copy})");
    }
    let limit = stem.floor_char_boundary(255 - suffix.len());
    format!("{}{suffix}", &stem[..limit])
}

// Remote names must remain a single, portable local filename.
pub(super) fn portable_filename(name: &str) -> &str {
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    let numbered_device = stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"))
        .is_some_and(|suffix| {
            matches!(
                suffix,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        });
    if name.is_empty()
        || name.len() > 255
        || name.ends_with(['.', ' '])
        || name.contains(['/', '\\', ':', '<', '>', '"', '|', '?', '*'])
        || name.chars().any(char::is_control)
        || matches!(
            stem.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        )
        || numbered_device
    {
        "download"
    } else {
        name
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbered_copies_fit_even_at_the_filename_length_limit() {
        assert_eq!(numbered_filename(".env", 1), ".env (1)");
        let stem = "界".repeat(83);
        let numbered = numbered_filename(&format!("{stem}.txt"), 1);
        assert_eq!(numbered, format!("{} (1).txt", "界".repeat(82)));
        assert_eq!(
            numbered_filename(&format!("a.{}", "z".repeat(253)), 1),
            "download (1)"
        );
    }

    #[test]
    fn download_name_is_a_portable_basename() {
        for valid in ["hello.bin", "报告 1.txt", ".hidden", "console", "com10.txt"] {
            assert_eq!(portable_filename(valid), valid);
        }
        for invalid in [
            "",
            ".",
            "..",
            "a/b",
            r"a\b",
            "report:",
            "a\nfile",
            "a*b",
            "a?b",
            "ab.",
            "ab ",
            "Nul",
            "cOn .txt",
            "COM1.log",
            "Lpt².txt",
            "CONOUT$",
        ] {
            assert_eq!(portable_filename(invalid), "download", "{invalid:?}");
        }
    }
}
