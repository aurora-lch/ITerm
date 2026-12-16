use std::{
    collections::HashMap,
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

mod downloads;
mod view;
use gpui_kit::{ExternalPaths, WeakEntity};
use iterm_core::session::{TransferHandle, TransferState as CoreTransferState};
use uuid::Uuid;
pub(crate) use view::TransferList;

use super::{transfer_progress::TransferProgress, *};
use crate::files_backend::{
    DownloadAttempt, PendingDownload, PendingUpload, UploadCommand, UploadLease,
};
use crate::ui::confirm_destructive;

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
            } => iterm_files::display_remote_path(name),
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
    Completed(String, Option<PathBuf>),
    Failed(String),
}

struct TransferTask {
    id: Uuid,
    transfer: Transfer,
    state: TransferState,
    progress: Arc<Mutex<TransferProgress>>,
    checkpoint: Option<Uuid>,
    restored: bool,
    // Fresh downloads receive an id before the worker can create the checkpoint.
    unverified_download: bool,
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
            unverified_download: false,
            reservation: None,
        }
    }

    fn can_resume_upload(&self) -> bool {
        self.transfer.is_upload()
            && matches!(self.state, TransferState::Paused | TransferState::Failed(_))
    }

    fn can_resume_download(&self) -> bool {
        !self.transfer.is_upload()
            && (matches!(self.state, TransferState::Failed(_))
                || self.state == TransferState::Paused && self.checkpoint.is_some())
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

type TransferResult = Result<Result<Option<(u64, PathBuf)>, String>, tokio::task::JoinError>;

struct ActiveUpload {
    handle: TransferHandle,
    control: Option<tokio::sync::oneshot::Sender<UploadCommand>>,
}

impl Drop for ActiveUpload {
    fn drop(&mut self) {
        self.handle.cancel();
    }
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
    uploads: HashMap<Uuid, ActiveUpload>,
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

    pub(super) fn active_upload(&self) -> Option<&Transfer> {
        self.rows
            .iter()
            .find(|row| row.transfer.is_upload() && row.active())
            .map(|row| &row.transfer)
    }

    pub(super) fn uploading(&self) -> bool {
        !self.uploads.is_empty()
    }

    pub(super) fn track_download(
        &mut self,
        id: Uuid,
        pause: tokio::sync::watch::Sender<bool>,
        task: AbortHandle,
    ) {
        self.downloads.insert(id, ActiveDownload { pause, task });
    }

    pub(super) fn cancel_transfers(&mut self) {
        self.uploads.clear();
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
            if self
                .uploads
                .get(&row.id)
                .is_some_and(|upload| matches!(upload.handle.state(), CoreTransferState::Queued))
            {
                self.uploads.remove(&row.id);
                row.state = TransferState::WaitingForConnection;
            }
            if row
                .reservation
                .as_ref()
                .is_some_and(|job| job.lease.is_some())
            {
                row.reservation = None;
                row.state = TransferState::WaitingForConnection;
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
            if row.can_resume_upload() {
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
                row.transfer == transfer && !matches!(row.state, TransferState::Completed(..))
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
                unverified_download: false,
                reservation: None,
            });
        }
    }
}

impl FilesWindow {
    pub(super) fn resume_waiting(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // A manual pause stays paused, including checkpoints rediscovered on disk.
        for index in 0..self.transfers.rows.len() {
            if self.transfers.rows[index].state == TransferState::WaitingForConnection {
                self.start_transfer(index, None, false, window, cx);
            }
        }
    }

    pub(super) fn transfer_status(&self, cx: &Context<Self>) -> Option<impl IntoElement + use<>> {
        let count = self.active_transfers();
        if count == 0 {
            return None;
        }
        let mut done = 0_u128;
        let mut total = Some(0_u128);
        for task in self.transfers.rows.iter().filter(|t| t.active()) {
            let progress = task.progress.lock().unwrap();
            done += u128::from(progress.bytes);
            total = total
                .zip(progress.total)
                .map(|(sum, n)| sum + u128::from(n));
        }
        let percent = total.filter(|n| *n > 0).map(|n| (100 * done / n).min(100));
        let focus = self.list_focus.clone();
        let id = cx.entity_id();
        let label = format!("{} · {count}", tr("sidebar-transfers"));
        Some(
            div()
                .flex()
                .items_center()
                .gap_1()
                .child(
                    div().w_12().child(
                        gpui_kit::component::progress::Progress::new("files-active-progress")
                            .xsmall()
                            .accessibility_label(label.clone())
                            .loading(percent.is_none())
                            .value(percent.unwrap_or_default() as f32),
                    ),
                )
                .child(
                    crate::ui::button("files-active-transfers", true)
                        .ghost()
                        .xsmall()
                        .label(percent.map_or_else(|| label.clone(), |p| format!("{label} · {p}%")))
                        .on_click(move |_, window, cx| {
                            focus.dispatch_action(&crate::app::TransfersFor(id), window, cx)
                        }),
                ),
        )
    }

    pub(crate) fn active_transfers(&self) -> usize {
        self.transfers
            .rows
            .iter()
            .filter(|task| task.active())
            .count()
    }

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
                let _ = panel.update(cx, |view, cx| {
                    if let Some(directory) = view.directory.clone() {
                        view.enqueue_uploads(paths.paths().to_vec(), directory, window, cx);
                    }
                });
            })
    }

    fn accepts_upload_drop(&self) -> bool {
        self.connected()
            && self.directory.is_some()
            && match self.operation {
                None => true,
                Some(Operation::Listing { refreshing, .. }) => refreshing,
                _ => false,
            }
    }

    pub(super) fn enqueue_uploads(
        &mut self,
        paths: Vec<PathBuf>,
        directory: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let count = paths.len();
        if count == 0 {
            return;
        }
        let batch = Uuid::new_v4();
        let mut submitted = Vec::with_capacity(count);
        for local in &paths {
            let transfer = Transfer::Upload {
                local: local.clone(),
                relay_name: None,
                directory: directory.clone(),
            };
            // Selecting a paused or failed file again retries its existing task.
            let mut row = match self
                .transfers
                .rows
                .iter()
                .rposition(|row| row.transfer == transfer && row.can_resume_upload())
            {
                Some(index) => self.transfers.rows.remove(index),
                None => TransferTask::new(transfer, TransferState::Queued),
            };
            row.state = TransferState::Queued;
            row.restored = false;
            row.reservation = Some(Reservation { batch, lease: None });
            submitted.push(row);
        }
        self.transfers.rows.extend(submitted);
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
                        row.state = TransferState::WaitingForConnection;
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
        self.dispatch_uploads(window, cx);
    }

    pub(super) fn dispatch_uploads(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.connected() || self.operation.is_some() {
            return;
        }
        for index in 0..self.transfers.rows.len() {
            let row = &mut self.transfers.rows[index];
            let Some(reservation) = &mut row.reservation else {
                continue;
            };
            // Preserve submission order if a later batch finishes saving first.
            let Some(lease) = reservation.lease.take() else {
                break;
            };
            row.reservation = None;
            self.start_transfer(index, Some(lease), false, window, cx);
        }
        self.refresh_after_uploads(window, cx);
    }

    fn refresh_after_uploads(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.ready()
            && let Some(path) = self.transfers.refresh_directory.take()
        {
            self.list(path, Some(self.status.clone()), window, cx);
        }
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
        if !(self.ready() || transfer.is_upload() && self.can_choose_upload()) {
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
        if row.checkpoint.is_some() {
            // Show the saved offset during setup. The first new report starts the speed sample.
            let saved = row.progress.lock().unwrap();
            initial.bytes = saved.bytes;
            initial.total = saved.total;
        }
        let progress = Arc::new(Mutex::new(initial));
        row.state = TransferState::Running;
        row.progress = progress.clone();
        let attempt = Arc::downgrade(&progress);
        let connection = self.backend.closed.clone();
        row.restored = false;
        // Keep the latest counters at network speed and repaint at a fixed rate.
        let report = move |bytes, total| {
            progress
                .lock()
                .unwrap()
                .report(bytes, total, Instant::now())
        };
        let backend = self.backend.clone();
        let upload = transfer.is_upload();
        let row_id = row.id;
        let mut admission = None;
        let mut task: Pin<Box<dyn Future<Output = TransferResult>>> = match transfer {
            Transfer::Upload {
                local,
                directory,
                relay_name,
            } => {
                let uploaded = PathBuf::from(&name);
                let (sender, removed) = tokio::sync::oneshot::channel();
                let handle = match backend
                    .schedule_upload(local, directory, relay_name, report, removed, prepared)
                {
                    Ok(handle) => handle,
                    Err(error) => {
                        row.state = TransferState::Failed(error.clone());
                        self.status =
                            tr_args("files-upload-error", &[("name", &name), ("error", &error)]);
                        cx.notify();
                        return;
                    }
                };
                if matches!(handle.state(), CoreTransferState::Queued) {
                    row.state = TransferState::Queued;
                    admission = Some(handle.subscribe());
                }
                self.transfers.uploads.insert(
                    row_id,
                    ActiveUpload {
                        handle: handle.clone(),
                        control: Some(sender),
                    },
                );
                Box::pin(async move {
                    Ok(match handle.wait().await {
                        CoreTransferState::Completed { bytes } => Ok(Some((bytes, uploaded))),
                        CoreTransferState::Failed { error } => Err(match error.as_ref() {
                            iterm_core::session::TransferFailure::Task(detail) => detail.clone(),
                            other => other.to_string(),
                        }),
                        CoreTransferState::Cancelled => Ok(None),
                        _ => unreachable!("wait returns a terminal transfer state"),
                    })
                })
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
                        row.unverified_download = true;
                        (id, DownloadAttempt::New(id))
                    }
                };
                let (sender, paused) = tokio::sync::watch::channel(false);
                let task = self.backend.runtime.spawn(async move {
                    backend
                        .run_download(attempt, remote, name, directory, report, paused)
                        .await
                });
                self.transfers
                    .track_download(id, sender, task.abort_handle());
                Box::pin(task)
            }
        };
        self.transfers.pending_load = None;
        let status = tr_args(
            if upload {
                "files-uploading"
            } else {
                "files-downloading"
            },
            &[("name", &name)],
        );
        if admission.is_none() {
            self.status = status.clone();
        }
        cx.spawn_in(window, async move |this, cx| {
            if let Some(mut state) = admission {
                let _ = state
                    .wait_for(|state| !matches!(state, CoreTransferState::Queued))
                    .await;
                let _ = this.update(cx, |view, cx| {
                    if let Some(row) = view.transfers.rows.iter_mut().find(|row| row.id == row_id)
                        && row.state == TransferState::Queued
                        && matches!(*state.borrow(), CoreTransferState::Running)
                    {
                        row.state = TransferState::Running;
                        if view.operation.is_none() && view.connected() {
                            view.status = status;
                        }
                        cx.notify();
                    }
                });
            }
            let result = loop {
                tokio::select! {
                    biased;
                    result = &mut task => break result,
                    _ = cx.background_executor().timer(Duration::from_millis(500)) => {
                        if this.update(cx, |_, cx| cx.notify()).is_err() {
                            return;
                        }
                    }
                }
            };
            let _ = cx.update(|window, cx| {
                this.update(cx, |this, cx| {
                    // A queued worker can finish cancelling after this row was restarted.
                    if this.transfers.rows.iter().any(|row| {
                        row.id == row_id && attempt.ptr_eq(&Arc::downgrade(&row.progress))
                    }) {
                        let replaced = !connection.same_channel(&this.backend.closed);
                        this.finish_transfer(row_id, result, replaced, window, cx);
                    }
                })
            });
        })
        .detach();
        cx.notify();
    }

    fn finish_transfer(
        &mut self,
        row_id: Uuid,
        result: TransferResult,
        replaced: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let user_stopped = self
            .transfers
            .uploads
            .remove(&row_id)
            .is_some_and(|upload| upload.control.is_none());
        if self.closing {
            return;
        }
        let connected = self.connected() && !replaced;
        let Some(index) = self.transfers.rows.iter().position(|row| row.id == row_id) else {
            return;
        };
        let row = &mut self.transfers.rows[index];
        if !row.transfer.is_upload()
            && let Some(id) = row.checkpoint
        {
            self.transfers.downloads.remove(&id);
        }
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
            Ok(None) if row.state == TransferState::Pausing || !connected => {
                row.state = if !connected && !user_stopped && row.state != TransferState::Pausing {
                    TransferState::WaitingForConnection
                } else {
                    TransferState::Paused
                };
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
                    &[("name", &destination.to_string_lossy())],
                );
                row.progress
                    .lock()
                    .unwrap()
                    .report(bytes, Some(bytes), Instant::now());
                if !upload {
                    self.last_download = Some((message.clone(), destination.clone()));
                }
                row.state =
                    TransferState::Completed(message.clone(), (!upload).then_some(destination));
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
                row.state = if !connected && !user_stopped && row.state != TransferState::Pausing {
                    TransferState::WaitingForConnection
                } else {
                    TransferState::Failed(detail)
                };
                message
            }
        };
        if replaced && self.connected() {
            self.resume_waiting(window, cx);
        }
        if connected && self.operation.is_none() {
            self.status = message;
        }
        if upload {
            self.refresh_after_uploads(window, cx);
        }

        if self.transfers.visible {
            self.load_pending_transfers(cx);
        }
        cx.notify();
    }

    fn control_upload(&mut self, id: Uuid, command: UploadCommand, cx: &mut Context<Self>) {
        if self.connected()
            && let Some(upload) = self.transfers.uploads.get_mut(&id)
            && let Some(control) = upload.control.take()
            && control.send(command).is_ok()
        {
            if matches!(command, UploadCommand::Pause)
                && let Some(row) = self.transfers.rows.iter_mut().find(|row| row.id == id)
            {
                row.state = TransferState::Pausing;
            }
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
        let answer = confirm_destructive(
            window,
            &tr_args(title, &[("name", &name)]),
            Some(&detail),
            tr("files-action-cancel"),
            tr(label),
            cx,
        );
        let response = cx.spawn_in(window, async move |this, cx| {
            let confirmed = answer.await;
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
                        self.last_download = Some((message.clone(), path.clone()));
                        row.state = TransferState::Completed(message, Some(path));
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
