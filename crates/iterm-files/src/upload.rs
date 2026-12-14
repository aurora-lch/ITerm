use std::{
    io,
    path::PathBuf,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

use iterm_core::sftp::{self, SftpError, UploadSession, protocol::StatusCode};

use super::{
    FilesBackend, UploadLease, display_remote_path, operation_error,
    operations::{check_resolved_directory, mutation_path},
    remote_path_bytes,
    upload_journal::SourceVersion,
};
use crate::i18n::{tr, tr_args};

#[derive(Clone, Copy, Debug)]
pub enum UploadCommand {
    Pause,
    Remove,
}

fn partial_path(directory: &str, id: uuid::Uuid) -> Result<String, String> {
    mutation_path(directory, &format!(".iterm-upload-{id}.part"))
}

async fn exists(channel: &UploadSession, path: &str) -> Result<bool, String> {
    match channel.symlink_metadata(&remote_path_bytes(path)?).await {
        Ok(_) => Ok(true),
        Err(SftpError::Status(status)) if status.status_code == StatusCode::NoSuchFile => Ok(false),
        Err(error) => Err(operation_error("files-fs-inspect-failed", error)),
    }
}

impl FilesBackend {
    async fn open_upload_channel(&self, directory: &str) -> Result<UploadSession, String> {
        let channel = UploadSession::open(&self.connection, sftp::SftpOptions::default())
            .await
            .map_err(|e| operation_error("files-sftp-open-error", e))?;
        check_resolved_directory(
            directory,
            channel.canonicalize(&remote_path_bytes(directory)?).await,
        )?;
        Ok(channel)
    }

    pub async fn discard_upload(&self, id: uuid::Uuid) -> Result<(), String> {
        self.while_connected(self.discard_partial(id)).await
    }

    async fn discard_partial(&self, id: uuid::Uuid) -> Result<(), String> {
        let journal = self.uploads.clone();
        let lease = tokio::task::spawn_blocking(move || journal.find(id))
            .await
            .map_err(|e| operation_error("files-upload-journal-failed", e))??;
        let Some(lease) = lease else { return Ok(()) };
        let pending = lease.record.pending();
        let partial = partial_path(&pending.directory, lease.record.partial)?;
        if partial == mutation_path(&pending.directory, &lease.record.name)? {
            return Err(tr("files-upload-cannot-discard"));
        }
        let channel = self.open_upload_channel(&pending.directory).await?;
        if exists(&channel, &partial).await? {
            let same_source = matches!(SourceVersion::read(&pending.local), Ok(version) if version == lease.record.source);
            if !lease.record.owned || !same_source {
                return Err(tr("files-upload-cannot-discard"));
            }
            channel
                .verify_and_remove_partial(
                    &pending.local,
                    &remote_path_bytes(&partial)?,
                    lease.record.partial_layout(),
                    pending.total,
                    Some(pending.completed),
                )
                .await
                .map_err(|e| operation_error("files-upload-discard-failed", e))?;
        }
        lease.remove()
    }

    #[cfg(test)]
    pub async fn upload(&self, local: PathBuf, directory: String) -> Result<u64, String> {
        self.upload_with_progress(local, directory, |_, _| {}).await
    }

    #[cfg(test)]
    pub async fn upload_with_progress(
        &self,
        local: PathBuf,
        directory: String,
        progress: impl FnMut(u64, Option<u64>) + Send,
    ) -> Result<u64, String> {
        let (_control, command) = tokio::sync::oneshot::channel();
        self.upload_task(local, directory, None, progress, command, None)
            .await
            .map(|size| size.expect("upload removal was not requested"))
    }

    pub fn schedule_upload(
        &self,
        local: PathBuf,
        directory: String,
        relay_name: Option<String>,
        progress: impl FnMut(u64, Option<u64>) + Send + 'static,
        command: tokio::sync::oneshot::Receiver<UploadCommand>,
        prepared: Option<UploadLease>,
    ) -> Result<iterm_core::session::TransferHandle, String> {
        let backend = self.clone();
        let _entered = self.runtime.enter();
        self.upload_scheduler
            .start(move |_| async move {
                backend
                    .upload_task(local, directory, relay_name, progress, command, prepared)
                    .await
                    .map_err(iterm_core::session::TransferFailure::Task)
            })
            .map_err(|error| operation_error("files-upload-failed", error))
    }

    pub async fn upload_task(
        &self,
        local: PathBuf,
        directory: String,
        relay_name: Option<String>,
        mut progress: impl FnMut(u64, Option<u64>) + Send,
        command: tokio::sync::oneshot::Receiver<UploadCommand>,
        prepared: Option<UploadLease>,
    ) -> Result<Option<u64>, String> {
        self.while_connected(async {
            let backend = self.clone();
            let job_local = local.clone();
            let mut lease = tokio::task::spawn_blocking(move || match prepared {
                None => backend.reserve_upload(job_local, &directory, relay_name.as_deref()),
                Some(lease) => {
                    let lease = lease.claim(&backend.uploads.endpoint)?;
                    let source = SourceVersion::read(&job_local)
                        .map_err(|e| operation_error("files-upload-failed", e))?;
                    if source != lease.record.source {
                        return Err(tr("files-upload-source-changed"));
                    }
                    Ok(lease)
                }
            })
            .await
            .map_err(|e| operation_error("files-upload-journal-failed", e))??;
            let pending = lease.pending();
            let directory = pending.directory.as_str();
            let name = lease.record.name.clone();
            let final_path = mutation_path(directory, &name)?;
            let publishing = AtomicBool::new(false);
            let mut saved_bytes = lease.record.completed;
            let upload = async {
                let channel = self.open_upload_channel(directory).await?;
                let mut partial = partial_path(directory, lease.record.partial)?;
                let already_exists = || {
                    tr_args(
                        "files-already-exists",
                        &[("name", &display_remote_path(&name))],
                    )
                };
                // A fresh job has no partial yet; the upload itself refuses an
                // existing destination before reporting progress.
                if !lease.fresh && exists(&channel, &final_path).await? {
                    if lease.record.owned && !exists(&channel, &partial).await? {
                        return Err(tr_args(
                            "files-upload-commit-unknown",
                            &[("name", &display_remote_path(&name))],
                        ));
                    }
                    return Err(already_exists());
                }
                // An interrupted exclusive OPEN may have created a remote file without
                // acknowledging it. Never adopt or delete such a path. A new attempt
                // must use a fresh exclusive OPEN and establish its own ownership.
                if !lease.fresh && !lease.record.owned {
                    lease.record.partial = uuid::Uuid::new_v4();
                    partial = partial_path(directory, lease.record.partial)?;
                    lease
                        .save()
                        .map_err(|e| operation_error("files-upload-journal-failed", e))?;
                }
                let resume = if lease.record.owned {
                    sftp::UploadStart::FromCheckpoint(lease.record.completed)
                } else {
                    sftp::UploadStart::Create
                };
                let layout = lease.record.attempt_layout();
                let mut reported = false;
                let mut first = true;
                let mut last_save = Instant::now();
                let count = channel
                    .upload_resumable(
                        &local,
                        remote_path_bytes(&partial)?,
                        remote_path_bytes(&final_path)?,
                        layout,
                        resume,
                        |completed, total| {
                            reported = true;
                            if (first || total == Some(completed))
                                && SourceVersion::read(&local)? != lease.record.source
                            {
                                return Err(
                                    io::Error::other(tr("files-upload-source-changed")).into()
                                );
                            }
                            // A confirmed prefix is visible even while its next journal entry is syncing.
                            progress(completed, total);
                            lease.record.completed = completed;
                            // The first report follows the acknowledged exclusive OPEN or verified
                            // resume offset. Save it before allowing the first new write. Later
                            // samples bound the prefix that recovery must verify on a retry.
                            if first
                                || (saved_bytes == 0 && completed > 0)
                                || last_save.elapsed() >= Duration::from_secs(2)
                                || total == Some(completed)
                            {
                                lease.record.owned = true;
                                lease.save()?;
                                saved_bytes = completed;
                                last_save = Instant::now();
                            }
                            first = false;
                            if total == Some(completed) {
                                publishing.store(true, Ordering::Relaxed);
                            }
                            Ok(())
                        },
                    )
                    .await;
                let count = match count {
                    Err(sftp::TransferError::Io(error))
                        if !reported && error.kind() == io::ErrorKind::AlreadyExists =>
                    {
                        if lease.fresh {
                            lease.remove()?;
                        }
                        return Err(already_exists());
                    }
                    count => count.map_err(|e| operation_error("files-upload-failed", e))?,
                };
                lease.remove().map_err(|error| {
                    tr_args(
                        "files-upload-cleanup-failed",
                        &[("name", &display_remote_path(&name)), ("error", &error)],
                    )
                })?;
                Ok(count)
            };
            let command = {
                tokio::pin!(upload);
                tokio::select! {
                    biased;
                    Ok(command) = command => {
                        // RENAME may already be on the wire. Keep the checkpoint until
                        // we know whether the server published the final file.
                        if publishing.load(Ordering::Relaxed) {
                            return upload.await.map(Some);
                        }
                        command
                    },
                    result = &mut upload => return result.map(Some),
                }
            };
            // The channel has been retired. Keep the last confirmed offset on a
            // deliberate pause, even between periodic journal saves.
            match command {
                UploadCommand::Pause if saved_bytes != lease.record.completed => {
                    lease
                        .save()
                        .map_err(|e| operation_error("files-upload-journal-failed", e))?;
                }
                UploadCommand::Pause => {}
                UploadCommand::Remove => lease.remove()?,
            }
            Ok(None)
        })
        .await
    }
}
