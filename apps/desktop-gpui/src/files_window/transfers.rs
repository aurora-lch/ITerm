use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

mod downloads;
mod view;
use gpui_kit::{ExternalPaths, WeakEntity};
use uuid::Uuid;
pub(crate) use view::TransferList;

use super::{transfer_progress::TransferProgress, *};
use crate::files_backend::{
    DownloadAttempt, PendingDownload, PendingUpload, UploadCommand, UploadLease,
};

#[derive(Clone, PartialEq, Eq)]
pub(super) enum Transfer {
    Upload {
        local: PathBuf,
        directory: String,
        relay_name: Option<String>,
    },
    Download {
        remote: String,
        name: String,
        directory: PathBuf,
    },
}

impl Transfer {
    pub(super) fn name(&self) -> String {
        match self {
            Self::Upload {
                relay_name: Some(name),
                ..
            } => name.clone(),
            Self::Upload { local, .. } => local
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            Self::Download { name, .. } => name.clone(),
        }
    }

    fn is_upload(&self) -> bool {
        matches!(self, Self::Upload { .. })
    }
}

#[derive(PartialEq, Eq)]
enum TransferState {
    Queued,
    Running,
    Pausing,
    Paused,
    WaitingForConnection,
    Completed(String),
    Failed(String),
}

struct TransferTask {
    id: Uuid,
    transfer: Transfer,
    state: TransferState,
    progress: Arc<Mutex<TransferProgress>>,
    checkpoint: Option<Uuid>,
    restored: bool,
    reservation: Option<Reservation>,
}

struct Reservation {
    batch: Uuid,
    lease: Option<UploadLease>,
}

impl TransferTask {
    fn new(transfer: Transfer, state: TransferState) -> Self {
        Self {
            id: Uuid::new_v4(),
            transfer,
            state,
            progress: Arc::new(Mutex::new(TransferProgress::default())),
            checkpoint: None,
            restored: false,
            reservation: None,
        }
    }

    fn can_resume_upload(&self) -> bool {
        self.transfer.is_upload()
            && matches!(self.state, TransferState::Paused | TransferState::Failed(_))
    }

    fn active(&self) -> bool {
        matches!(self.state, TransferState::Running | TransferState::Pausing)
    }
}

#[derive(Clone, Copy)]
enum RemoveTransfer {
    DiscardDownload,
    DiscardUpload,
    ForgetLocalRecord,
}

struct ActiveDownload {
    pause: tokio::sync::watch::Sender<bool>,
    task: AbortHandle,
}

impl Drop for ActiveDownload {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[derive(Default)]
pub(super) struct Transfers {
    pub(super) visible: bool,
    rows: Vec<TransferTask>,
    upload_control: Option<tokio::sync::oneshot::Sender<UploadCommand>>,
    downloads: HashMap<Uuid, ActiveDownload>,
    refresh_directory: Option<String>,
    pub(super) saving_batches: usize,
    last_admission: Option<tokio::sync::oneshot::Receiver<()>>,
    pending_load: Option<Task<()>>,
    recovery_watch: Option<Task<()>>,
    recovery_error: Option<String>,
    removal_error: Option<(Uuid, String)>,
}

impl Transfers {
    pub(super) fn active_download(&self) -> Option<&Transfer> {
        self.rows
            .iter()
            .find(|row| !row.transfer.is_upload() && row.active())
            .map(|row| &row.transfer)
    }

    pub(super) fn cancel_downloads(&mut self) {
        self.downloads.clear();
    }

    pub(super) fn next_queued(&self) -> Option<&Transfer> {
        self.rows
            .iter()
            .find(|row| row.state == TransferState::Queued)
            .map(|row| &row.transfer)
    }

    pub(super) fn release_queue(&mut self) {
        for row in &mut self.rows {
            if row
                .reservation
                .as_ref()
                .is_some_and(|job| job.lease.is_some())
            {
                row.reservation = None;
                row.state = TransferState::Paused;
            }
        }
    }

    fn reconcile_uploads(&mut self, pending: Vec<PendingUpload>) {
        let owners: HashMap<_, _> = pending
            .iter()
            .map(|record| ((&record.local, &record.directory), record))
            .collect();
        self.rows.retain(|row| {
            if !row.transfer.is_upload() {
                return true;
            }
            if row.restored {
                return false;
            }
            if let Transfer::Upload {
                local, directory, ..
            } = &row.transfer
                && row.can_resume_upload()
            {
                let record = owners.get(&(local, directory));
                if record.is_some_and(|record| record.active) {
                    return false;
                }
                if row.state == TransferState::Paused
                    && let Some(id) = row.checkpoint
                {
                    return record.is_some_and(|record| record.id == id);
                }
            }
            true
        });
        for row in &mut self.rows {
            if row.transfer.is_upload() && row.state != TransferState::Queued {
                row.checkpoint = None;
            }
        }
        for record in pending.into_iter().filter(|record| !record.active) {
            let transfer = Transfer::Upload {
                local: record.local,
                directory: record.directory,
                relay_name: record.relay_name,
            };
            if let Some(row) = self.rows.iter_mut().rev().find(|row| {
                row.transfer == transfer && !matches!(row.state, TransferState::Completed(_))
            }) {
                row.checkpoint = Some(record.id);
                if row.can_resume_upload() {
                    let mut progress = row.progress.lock().unwrap();
                    progress.total = Some(record.total);
                    progress.bytes = progress.bytes.max(record.completed);
                }
                continue;
            }
            let mut progress = TransferProgress::default();
            progress.report(record.completed, Some(record.total), Instant::now());
            self.rows.push(TransferTask {
                id: record.id,
                transfer,
                state: TransferState::Paused,
                progress: Arc::new(Mutex::new(progress)),
                checkpoint: Some(record.id),
                restored: true,
                reservation: None,
            });
        }
    }
}

impl FilesWindow {
    pub(crate) fn upload_drop_target<E: InteractiveElement>(
        element: E,
        panel: WeakEntity<Self>,
    ) -> E {
        let target = panel.clone();
        let remote_target = panel.clone();
        element
            .can_drop(move |item, _, cx| {
                if let Some(file) = item.downcast_ref::<RemoteFile>() {
                    return file.panel != target
                        && target
                            .read_with(cx, |view, _| view.ready() && view.directory.is_some())
                            .unwrap_or(false);
                }
                !item.is::<ExternalPaths>()
                    || target
                        .read_with(cx, |view, _| view.accepts_upload_drop())
                        .unwrap_or(false)
            })
            .drag_over::<RemoteFile>(|style, _, _, cx| style.bg(cx.theme().list_hover))
            .on_drop(move |file: &RemoteFile, window, cx| {
                let _ =
                    remote_target.update(cx, |view, cx| view.copy_from_server(file, window, cx));
            })
            .drag_over::<ExternalPaths>(|style, _, _, cx| style.bg(cx.theme().list_hover))
            .on_drop(move |paths: &ExternalPaths, window, cx| {
                let _ = panel.update(cx, |view, cx| view.enqueue_uploads(paths, window, cx));
            })
    }

    fn accepts_upload_drop(&self) -> bool {
        self.connected()
            && self.directory.is_some()
            && match self.operation {
                None | Some(Operation::Transfer(_)) => true,
                Some(Operation::Listing { refreshing, .. }) => refreshing,
                _ => false,
            }
    }

    fn enqueue_uploads(
        &mut self,
        paths: &ExternalPaths,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(directory) = &self.directory else {
            return;
        };
        let directory = directory.clone();
        let paths = paths.paths().to_vec();
        let count = paths.len();
        if count == 0 {
            return;
        }
        let batch = Uuid::new_v4();
        for local in &paths {
            let transfer = Transfer::Upload {
                local: local.clone(),
                relay_name: None,
                directory: directory.clone(),
            };
            let mut row = TransferTask::new(transfer, TransferState::Queued);
            row.reservation = Some(Reservation { batch, lease: None });
            self.transfers.rows.push(row);
        }
        let backend = self.backend.clone();
        // Reserve successive drops in submission order when they target the same name.
        let (finished, after) = tokio::sync::oneshot::channel();
        self.transfers.saving_batches += 1;
        let previous = self.transfers.last_admission.replace(after);
        let saving = self.backend.runtime.spawn(async move {
            if let Some(previous) = previous {
                let _ = previous.await;
            }
            let result =
                tokio::task::spawn_blocking(move || backend.reserve_batch(paths, &directory)).await;
            let _ = finished.send(());
            result
        });
        cx.spawn_in(window, async move |this, cx| {
            let results = saving
                .await
                .and_then(|result| result)
                .unwrap_or_else(|error| (0..count).map(|_| Err(error.to_string())).collect());
            let _ = cx.update(|window, cx| {
                this.update(cx, |this, cx| {
                    this.finish_admission(batch, results, window, cx);
                    cx.notify();
                })
            });
        })
        .detach();
        cx.notify();
    }

    fn finish_admission(
        &mut self,
        batch: Uuid,
        results: Vec<Result<UploadLease, String>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.transfers.saving_batches -= 1;
        let connected = self.connected();
        let jobs = self.transfers.rows.iter_mut().filter(|row| {
            row.reservation
                .as_ref()
                .is_some_and(|job| job.batch == batch)
        });
        for (row, result) in jobs.zip(results) {
            match result {
                Ok(lease) => {
                    let record = lease.pending();
                    row.checkpoint = Some(record.id);
                    let mut progress = row.progress.lock().unwrap();
                    progress.total = Some(record.total);
                    progress.bytes = record.completed;
                    if connected {
                        row.reservation.as_mut().unwrap().lease = Some(lease);
                    } else {
                        row.reservation = None;
                        row.state = TransferState::Paused;
                    }
                }
                Err(error) => {
                    self.status = tr_args(
                        "files-upload-error",
                        &[("name", &row.transfer.name()), ("error", &error)],
                    );
                    row.state = TransferState::Failed(error);
                    row.reservation = None;
                }
            }
        }
        if connected
            && self.operation.is_none()
            && !self.start_next_upload(window, cx)
            && let Some(path) = self.transfers.refresh_directory.take()
        {
            self.list(path, Some(self.status.clone()), window, cx);
        }
    }

    pub(super) fn start_next_upload(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(index) = self
            .transfers
            .rows
            .iter()
            .position(|row| row.state == TransferState::Queued)
        else {
            return false;
        };
        if let Some(lease) = self.transfers.rows[index]
            .reservation
            .as_mut()
            .and_then(|job| job.lease.take())
        {
            self.transfers.rows[index].reservation = None;
            self.start_transfer(index, Some(lease), false, window, cx);
        }
        true
    }

    pub(crate) fn set_tasks_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if self.transfers.visible != visible {
            self.transfers.visible = visible;
            self.file_menu = None;
            if visible {
                self.load_pending_transfers(cx);
                // Other tabs and app processes can claim or release jobs while this page is open.
                self.transfers.recovery_watch = Some(cx.spawn(async move |this, cx| {
                    loop {
                        cx.background_executor().timer(Duration::from_secs(5)).await;
                        if this
                            .update(cx, |this, cx| {
                                if this.ready() && this.transfers.pending_load.is_none() {
                                    this.load_pending_transfers(cx);
                                }
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                }));
            } else {
                self.transfers.recovery_watch = None;
            }
            cx.notify();
        }
    }

    fn load_pending_transfers(&mut self, cx: &mut Context<Self>) {
        let backend = self.backend.clone();
        let pending = self.backend.runtime.spawn(async move {
            tokio::join!(backend.pending_uploads(), backend.pending_downloads())
        });
        self.transfers.pending_load = Some(cx.spawn(async move |this, cx| {
            let result = pending.await;
            let _ = this.update(cx, |this, cx| {
                this.transfers.pending_load = None;
                this.transfers.recovery_error = match result {
                    Ok((uploads, downloads)) => {
                        let upload_error = uploads
                            .map(|jobs| this.transfers.reconcile_uploads(jobs))
                            .err();
                        let download_error = downloads
                            .map(|jobs| this.transfers.reconcile_downloads(jobs))
                            .err();
                        match (upload_error, download_error) {
                            (Some(a), Some(b)) => Some(format!("{a}\n{b}")),
                            (a, b) => a.or(b),
                        }
                    }
                    Err(error) => Some(error.to_string()),
                };
                cx.notify();
            });
        }));
    }

    pub(super) fn transfer(
        &mut self,
        transfer: Transfer,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.ready() {
            return;
        }
        let index = self
            .transfers
            .rows
            .iter()
            .rposition(|row| row.transfer == transfer && row.can_resume_upload())
            .unwrap_or_else(|| {
                self.transfers
                    .rows
                    .push(TransferTask::new(transfer, TransferState::Running));
                self.transfers.rows.len() - 1
            });
        self.start_transfer(index, None, false, window, cx);
    }

    fn start_transfer(
        &mut self,
        index: usize,
        prepared: Option<UploadLease>,
        strict: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let row = &mut self.transfers.rows[index];
        let transfer = row.transfer.clone();
        let name = transfer.name();
        let mut initial = TransferProgress::default();
        if !transfer.is_upload() && row.checkpoint.is_some() {
            let saved = row.progress.lock().unwrap();
            initial.bytes = saved.bytes;
            initial.total = saved.total;
        }
        let progress = Arc::new(Mutex::new(initial));
        // Keep the latest counters at network speed and repaint at a fixed rate.
        // Seeding the rate meter here also preserves the very first offset when
        // several chunks arrive between frames.
        row.state = TransferState::Running;
        row.progress = progress.clone();
        row.restored = false;
        let counters = progress.clone();
        let report = move |bytes, total| {
            counters
                .lock()
                .unwrap()
                .report(bytes, total, Instant::now())
        };
        let backend = self.backend.clone();
        let upload = transfer.is_upload();
        let (download_id, mut task) = match transfer {
            Transfer::Upload {
                local,
                directory,
                relay_name,
            } => {
                let uploaded = name.clone();
                let (sender, removed) = tokio::sync::oneshot::channel();
                let task = self.backend.runtime.spawn(async move {
                    backend
                        .upload_task(local, directory, relay_name, report, removed, prepared)
                        .await
                        .map(|result| result.map(|bytes| (bytes, uploaded)))
                });
                self.transfers.upload_control = Some(sender);
                self.operation = Some(Operation::Transfer(task.abort_handle()));
                (None, task)
            }
            Transfer::Download {
                remote,
                name,
                directory,
            } => {
                let (id, attempt) = match row.checkpoint {
                    Some(id) => (id, DownloadAttempt::Resume { id, strict }),
                    None => {
                        let id = Uuid::new_v4();
                        row.checkpoint = Some(id);
                        (id, DownloadAttempt::New(id))
                    }
                };
                let (sender, paused) = tokio::sync::watch::channel(false);
                let task = self.backend.runtime.spawn(async move {
                    backend
                        .run_download(attempt, remote, name, directory, report, paused)
                        .await
                        .map(|result| {
                            result.map(|(bytes, path)| (bytes, path.display().to_string()))
                        })
                });
                self.transfers.downloads.insert(
                    id,
                    ActiveDownload {
                        pause: sender,
                        task: task.abort_handle(),
                    },
                );
                (Some(id), task)
            }
        };
        self.transfers.pending_load = None;
        self.status = tr_args(
            if upload {
                "files-uploading"
            } else {
                "files-downloading"
            },
            &[("name", &name)],
        );
        cx.spawn_in(window, async move |this, cx| {
            let result = loop {
                tokio::select! {
                    biased;
                    result = &mut task => break result,
                    _ = cx.background_executor().timer(Duration::from_millis(500)) => {
                        progress.lock().unwrap().sample_speed(Instant::now());
                        if this.update(cx, |view, cx| {
                            if view.transfers.visible { cx.notify(); }
                        }).is_err() {
                            return;
                        }
                    }
                }
            };
            let _ = cx.update(|window, cx| {
                this.update(cx, |this, cx| {
                    this.finish_transfer(download_id, result, window, cx);
                })
            });
        })
        .detach();
        cx.notify();
    }

    fn finish_transfer(
        &mut self,
        download_id: Option<Uuid>,
        result: Result<Result<Option<(u64, String)>, String>, tokio::task::JoinError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(id) = download_id {
            self.transfers.downloads.remove(&id);
        } else {
            self.operation = None;
            self.transfers.upload_control = None;
        }
        if self.closing {
            return;
        }
        let connected = self.connected();
        let Some(index) = self
            .transfers
            .rows
            .iter()
            .position(|row| match download_id {
                Some(id) => row.checkpoint == Some(id) && !row.transfer.is_upload(),
                None => row.transfer.is_upload() && row.active(),
            })
        else {
            return;
        };
        let row = &mut self.transfers.rows[index];
        let name = row.transfer.name();
        let upload = row.transfer.is_upload();
        let result = result.unwrap_or_else(|error| {
            Err(if error.is_cancelled() && !connected {
                tr("files-disconnected")
            } else {
                error.to_string()
            })
        });
        let message = match result {
            Ok(None) if row.state == TransferState::Pausing => {
                row.state = TransferState::Paused;
                tr_args(
                    if upload {
                        "files-upload-paused"
                    } else {
                        "files-download-paused"
                    },
                    &[("name", &name)],
                )
            }
            Ok(None) => {
                self.transfers.pending_load = None;
                self.transfers.rows.remove(index);
                tr("files-upload-removed")
            }
            Ok(Some((bytes, destination))) => {
                let message = tr_count(
                    if upload {
                        "files-uploaded"
                    } else {
                        "files-downloaded"
                    },
                    bytes,
                    &[("name", &destination)],
                );
                row.progress
                    .lock()
                    .unwrap()
                    .report(bytes, Some(bytes), Instant::now());
                row.state = TransferState::Completed(message.clone());
                row.checkpoint = None;
                if let Transfer::Upload { directory, .. } = &row.transfer
                    && let Some(current) = &self.directory
                    && current.trim_end_matches('/') == directory.trim_end_matches('/')
                {
                    self.transfers.refresh_directory = Some(current.clone());
                }
                message
            }
            Err(detail) => {
                let message = tr_args(
                    if upload {
                        "files-upload-error"
                    } else {
                        "files-download-error"
                    },
                    &[("name", &name), ("error", &detail)],
                );
                row.state = if !upload && !connected {
                    TransferState::WaitingForConnection
                } else {
                    TransferState::Failed(detail)
                };
                message
            }
        };
        if connected && !upload && self.operation.is_none() {
            self.status = message;
        } else if connected && upload {
            if self.start_next_upload(window, cx) {
                return;
            }
            if let Some(path) = self.transfers.refresh_directory.take() {
                self.list(path, Some(message), window, cx);
            } else {
                self.status = message;
            }
        }

        if self.transfers.visible {
            self.load_pending_transfers(cx);
        }
        cx.notify();
    }

    fn pause_upload(&mut self, cx: &mut Context<Self>) {
        if !self.connected() {
            return;
        }
        if let Some(row) = self.transfers.rows.iter_mut().find(|row| {
            row.transfer.is_upload()
                && row.state == TransferState::Running
                && row.progress.lock().unwrap().started()
        }) && let Some(control) = self.transfers.upload_control.take()
            && control.send(UploadCommand::Pause).is_ok()
        {
            row.state = TransferState::Pausing;
            cx.notify();
        }
    }

    fn remove_transfer(
        &mut self,
        action: RemoveTransfer,
        id: Uuid,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.ready() {
            return;
        }
        let (label, title, detail) = match action {
            RemoveTransfer::DiscardDownload => (
                "files-discard-download",
                "files-discard-download-confirm",
                "files-discard-download-detail",
            ),
            RemoveTransfer::DiscardUpload => (
                "files-discard",
                "files-discard-confirm",
                "files-discard-detail",
            ),
            RemoveTransfer::ForgetLocalRecord => (
                "files-forget",
                "files-forget-confirm",
                "files-forget-detail",
            ),
        };
        let mut detail = tr(detail);
        if self.transfers.rows.iter().any(|row| {
            row.checkpoint == Some(id)
                && matches!(
                    row.transfer,
                    Transfer::Upload {
                        relay_name: Some(_),
                        ..
                    }
                )
        }) {
            detail = tr_args("files-relay-removal-detail", &[("detail", &detail)]);
        }
        let answer = window.prompt(
            PromptLevel::Warning,
            &tr_args(title, &[("name", &name)]),
            Some(&detail),
            &[
                PromptButton::cancel(tr("files-action-cancel")),
                PromptButton::new(tr(label)),
            ],
            cx,
        );
        let response = cx.spawn_in(window, async move |this, cx| {
            let confirmed = matches!(answer.await, Ok(1));
            let _ = cx.update(|window, cx| {
                this.update(cx, |this, cx| {
                    this.operation = None;
                    if confirmed && this.connected() {
                        let backend = this.backend.clone();
                        let task = this.backend.runtime.spawn(async move {
                            match action {
                                RemoveTransfer::DiscardDownload => {
                                    backend.discard_download(id).await
                                }
                                RemoveTransfer::DiscardUpload => {
                                    backend.discard_upload(id).await.map(|()| None)
                                }
                                RemoveTransfer::ForgetLocalRecord => {
                                    backend.forget_upload(id).await.map(|()| None)
                                }
                            }
                        });
                        this.run(
                            task,
                            Operation::Changing,
                            move |this, result, _, cx| this.finish_removal(action, id, result, cx),
                            window,
                            cx,
                        );
                    }
                    cx.notify();
                })
            });
        });
        self.operation = Some(Operation::Picker {
            _response: response,
        });
        cx.notify();
    }

    fn finish_removal(
        &mut self,
        action: RemoveTransfer,
        id: Uuid,
        result: Result<Option<PathBuf>, String>,
        cx: &mut Context<Self>,
    ) {
        let upload = !matches!(action, RemoveTransfer::DiscardDownload);
        let matches =
            |row: &TransferTask| row.checkpoint == Some(id) && row.transfer.is_upload() == upload;
        match result {
            Ok(published) => {
                self.transfers.removal_error = None;
                if let Some(path) = published {
                    let message = tr_args(
                        "files-download-already-saved",
                        &[("path", &path.to_string_lossy())],
                    );
                    self.status = message.clone();
                    if let Some(row) = self.transfers.rows.iter_mut().find(|row| matches(row)) {
                        row.checkpoint = None;
                        row.restored = false;
                        row.state = TransferState::Completed(message);
                    }
                } else {
                    self.transfers.rows.retain(|row| !matches(row));
                }
            }
            Err(error) => self.transfers.removal_error = Some((id, error)),
        }
        self.load_pending_transfers(cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_locally_paused_upload_becomes_unavailable_when_resumed_elsewhere() {
        let record = PendingUpload {
            id: Uuid::new_v4(),
            local: PathBuf::from("source.bin"),
            directory: "/".into(),
            relay_name: None,
            completed: 1024,
            total: 4096,
            active: false,
        };
        let transfer = Transfer::Upload {
            local: record.local.clone(),
            directory: record.directory.clone(),
            relay_name: record.relay_name.clone(),
        };
        let mut tasks = Transfers::default();
        tasks
            .rows
            .push(TransferTask::new(transfer, TransferState::Paused));
        tasks.reconcile_uploads(vec![record.clone()]);
        assert!(tasks.rows[0].can_resume_upload());
        tasks.reconcile_uploads(vec![PendingUpload {
            active: true,
            ..record.clone()
        }]);
        assert!(tasks.rows.iter().all(|row| !row.can_resume_upload()));
        tasks.reconcile_uploads(vec![record]);
        assert_eq!(tasks.rows.len(), 1);
        assert!(tasks.rows[0].can_resume_upload());
    }
}
