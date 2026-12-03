use std::{
    io,
    path::PathBuf,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

use iterm_core::sftp::{self, SftpError, SftpSession, protocol::StatusCode};

use super::{
    FilesBackend, UploadLease, display_remote_path, operation_error,
    operations::{check_directory, mutation_path},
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

async fn exists(channel: &SftpSession, path: &str) -> Result<bool, String> {
    match channel.symlink_metadata(remote_path_bytes(path)?).await {
        Ok(_) => Ok(true),
        Err(SftpError::Status(status)) if status.status_code == StatusCode::NoSuchFile => Ok(false),
        Err(error) => Err(operation_error("files-fs-inspect-failed", error)),
    }
}

impl FilesBackend {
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
        let channel = self.open_channel().await?;
        check_directory(&channel, &pending.directory).await?;
        if exists(&channel, &partial).await? {
            let same_source = matches!(SourceVersion::read(&pending.local), Ok(version) if version == lease.record.source);
            if !lease.record.owned || !same_source {
                return Err(tr("files-upload-cannot-discard"));
            }
            sftp::verify_and_remove_partial_from_checkpoint(
                &channel,
                &pending.local,
                remote_path_bytes(&partial)?,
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
                    let lease = lease.claim()?;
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
            let upload = async {
                let channel = self.open_channel().await?;
                check_directory(&channel, directory).await?;
                let mut partial = partial_path(directory, lease.record.partial)?;
                if exists(&channel, &final_path).await? {
                    if lease.fresh {
                        lease.remove()?;
                    } else if lease.record.owned && !exists(&channel, &partial).await? {
                        return Err(tr_args(
                            "files-upload-commit-unknown",
                            &[("name", &display_remote_path(&name))],
                        ));
                    }
                    return Err(tr_args(
                        "files-already-exists",
                        &[("name", &display_remote_path(&name))],
                    ));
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
                let mut first = true;
                let mut last_save = Instant::now();
                let count = sftp::upload_resumable(
                    &channel,
                    &local,
                    remote_path_bytes(&partial)?,
                    remote_path_bytes(&final_path)?,
                    resume,
                    |completed, total| {
                        if (first || total == Some(completed))
                            && SourceVersion::read(&local)? != lease.record.source
                        {
                            return Err(io::Error::other(tr("files-upload-source-changed")).into());
                        }
                        // The first report follows the acknowledged exclusive OPEN or verified
                        // resume offset. Save it before allowing the first new write. Later
                        // samples bound the prefix that recovery must verify on a retry.
                        if first
                            || (lease.record.completed == 0 && completed > 0)
                            || last_save.elapsed() >= Duration::from_secs(2)
                            || total == Some(completed)
                        {
                            lease.record.owned = true;
                            lease.record.completed = completed;
                            lease.save()?;
                            last_save = Instant::now();
                        }
                        first = false;
                        if total == Some(completed) {
                            publishing.store(true, Ordering::Relaxed);
                        }
                        progress(completed, total);
                        Ok(())
                    },
                )
                .await
                .map_err(|e| operation_error("files-upload-failed", e))?;
                lease.remove().map_err(|error| {
                    tr_args(
                        "files-upload-cleanup-failed",
                        &[("name", &display_remote_path(&name)), ("error", &error)],
                    )
                })?;
                Ok(count)
            };
            {
                tokio::pin!(upload);
                tokio::select! {
                    biased;
                    Ok(command) = command => {
                        // RENAME may already be on the wire. Keep the checkpoint until
                        // we know whether the server published the final file.
                        if publishing.load(Ordering::Relaxed) {
                            return upload.await.map(Some);
                        }
                        if matches!(command, UploadCommand::Pause) {
                            return Ok(None);
                        }
                    },
                    result = &mut upload => return result.map(Some),
                }
            }
            // The upload future has dropped its channel. Remove the local record
            // while this task still holds its exclusive lease.
            lease.remove()?;
            Ok(None)
        })
        .await
    }
}
