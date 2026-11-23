use std::{
    io,
    path::PathBuf,
    time::{Duration, Instant},
};

use iterm_core::sftp::{self, SftpError, SftpSession, protocol::StatusCode};

use super::{
    FilesBackend, operation_error,
    operations::{check_directory, mutation_path},
    upload_journal::SourceVersion,
};
use crate::i18n::{tr, tr_args};

fn partial_path(directory: &str, id: uuid::Uuid) -> Result<String, String> {
    mutation_path(directory, &format!(".iterm-upload-{id}.part"))
}

async fn exists(channel: &SftpSession, path: &str) -> Result<bool, String> {
    match channel.symlink_metadata(path).await {
        Ok(_) => Ok(true),
        Err(SftpError::Status(status)) if status.status_code == StatusCode::NoSuchFile => Ok(false),
        Err(error) => Err(operation_error("files-fs-inspect-failed", error)),
    }
}

impl FilesBackend {
    pub(crate) async fn discard_upload(&self, id: uuid::Uuid) -> Result<(), String> {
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
            sftp::verify_and_remove_partial(&channel, &pending.local, &partial, pending.total)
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
        let (_control, removed) = tokio::sync::oneshot::channel();
        self.upload_task(local, directory, progress, removed)
            .await
            .map(|size| size.expect("upload removal was not requested"))
    }

    pub async fn upload_task(
        &self,
        local: PathBuf,
        directory: String,
        mut progress: impl FnMut(u64, Option<u64>) + Send,
        removed: tokio::sync::oneshot::Receiver<()>,
    ) -> Result<Option<u64>, String> {
        self.while_connected(async {
            let name = local
                .file_name()
                .and_then(|s| s.to_str())
                .ok_or_else(|| tr("files-utf8-name-required"))?
                .to_owned();
            if name.contains('\\') {
                return Err(tr("files-backslash-in-name"));
            }
            let final_path = mutation_path(&directory, &name)?;
            let directory = final_path.rsplit_once('/').unwrap().0;
            let directory = if directory.is_empty() { "/" } else { directory };
            let mut lease = {
                let journal = self.uploads.clone();
                let directory = directory.to_owned();
                let local = std::path::absolute(&local)
                    .map_err(|e| operation_error("files-upload-failed", e))?;
                let name = name.clone();
                tokio::task::spawn_blocking(move || journal.prepare(local, directory, name))
                    .await
                    .map_err(|e| operation_error("files-upload-journal-failed", e))??
            };
            let upload = async {
                let channel = self.open_channel().await?;
                check_directory(&channel, directory).await?;
                let mut partial = partial_path(directory, lease.record.partial)?;
                if exists(&channel, &final_path).await? {
                    if lease.fresh {
                        lease.remove()?;
                    } else if lease.record.owned && !exists(&channel, &partial).await? {
                        return Err(tr_args("files-upload-commit-unknown", &[("name", &name)]));
                    }
                    return Err(tr_args("files-already-exists", &[("name", &name)]));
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
                let resume = lease.record.owned;
                let mut first = true;
                let mut last_save = Instant::now();
                let count = sftp::upload_resumable(
                    &channel,
                    &local,
                    &partial,
                    &final_path,
                    resume,
                    |completed, total| {
                        if (first || total == Some(completed))
                            && SourceVersion::read(&local)? != lease.record.source
                        {
                            return Err(io::Error::other(tr("files-upload-source-changed")).into());
                        }
                        // The first report follows the acknowledged exclusive OPEN or verified
                        // resume offset. Save it before allowing the first new write. Later
                        // samples are only display hints; retry reads the actual remote size.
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
                        progress(completed, total);
                        Ok(())
                    },
                )
                .await
                .map_err(|e| operation_error("files-upload-failed", e))?;
                lease.remove()?;
                Ok(count)
            };
            tokio::select! {
                biased;
                Ok(()) = removed => (),
                result = upload => return result.map(Some),
            }
            // The upload future has dropped its channel. Remove the local record
            // while this task still holds its exclusive lease.
            lease.remove()?;
            Ok(None)
        })
        .await
    }
}
