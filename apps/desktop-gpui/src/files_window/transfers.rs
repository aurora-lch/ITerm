use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

mod view;
use gpui_kit::{ExternalPaths, WeakEntity};
use uuid::Uuid;

use super::{transfer_progress::TransferProgress, *};
use crate::files_backend::PendingUpload;

#[derive(Clone, PartialEq, Eq)]
pub(super) enum Transfer {
    Upload {
        local: PathBuf,
        directory: String,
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
    Running,
    Pausing,
    Paused,
    Completed(String),
    Failed(String),
}

struct TransferTask {
    transfer: Transfer,
    state: TransferState,
    progress: Arc<Mutex<TransferProgress>>,
    checkpoint: Option<Uuid>,
    restored: bool,
}

impl TransferTask {
    fn can_resume(&self) -> bool {
        self.transfer.is_upload()
            && matches!(self.state, TransferState::Paused | TransferState::Failed(_))
    }

    fn active(&self) -> bool {
        matches!(self.state, TransferState::Running | TransferState::Pausing)
            || (!self.transfer.is_upload() && self.state == TransferState::Paused)
    }
}

#[derive(Clone, Copy)]
enum RemoveUpload {
    Discard,
    ForgetLocalRecord,
}

enum ActiveControl {
    Download(tokio::sync::watch::Sender<bool>),
    Upload(tokio::sync::oneshot::Sender<()>),
}

#[derive(Default)]
pub(super) struct Transfers {
    pub(super) visible: bool,
    rows: Vec<TransferTask>,
    control: Option<ActiveControl>,
    pub(super) queued_uploads: VecDeque<Transfer>,
    refresh_directory: Option<String>,
    pending_load: Option<Task<()>>,
    recovery_error: Option<String>,
    removal_error: Option<(Uuid, String)>,
}

impl Transfers {
    fn reconcile(&mut self, pending: Vec<PendingUpload>) {
        self.rows.retain(|row| !row.restored);
        for row in &mut self.rows {
            row.checkpoint = None;
        }
        for record in pending {
            let transfer = Transfer::Upload {
                local: record.local,
                directory: record.directory,
            };
            if let Some(row) = self.rows.iter_mut().rev().find(|row| {
                row.transfer == transfer && !matches!(row.state, TransferState::Completed(_))
            }) {
                row.checkpoint = Some(record.id);
                if row.can_resume() {
                    let mut progress = row.progress.lock().unwrap();
                    progress.total = Some(record.total);
                    progress.bytes = progress.bytes.max(record.completed);
                }
                continue;
            }
            let mut progress = TransferProgress::default();
            progress.report(record.completed, Some(record.total), Instant::now());
            self.rows.push(TransferTask {
                transfer,
                state: TransferState::Paused,
                progress: Arc::new(Mutex::new(progress)),
                checkpoint: Some(record.id),
                restored: true,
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
        element
            .can_drop(move |item, _, cx| {
                !item.is::<ExternalPaths>()
                    || target
                        .read_with(cx, |view, _| view.accepts_upload_drop())
                        .unwrap_or(false)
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
        self.transfers
            .queued_uploads
            .extend(paths.paths().iter().map(|local| Transfer::Upload {
                local: local.clone(),
                directory: directory.clone(),
            }));
        if self.ready() {
            self.start_next_upload(window, cx);
        }
    }

    pub(super) fn start_next_upload(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(next) = self.transfers.queued_uploads.pop_front() else {
            return false;
        };
        self.transfer(next, window, cx);
        true
    }

    pub(crate) fn set_tasks_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if self.transfers.visible != visible {
            self.transfers.visible = visible;
            self.file_menu = None;
            if visible {
                self.load_pending_uploads(cx);
            }
            cx.notify();
        }
    }

    fn load_pending_uploads(&mut self, cx: &mut Context<Self>) {
        let backend = self.backend.clone();
        let pending = self
            .backend
            .runtime
            .spawn(async move { backend.pending_uploads().await });
        self.transfers.pending_load = Some(cx.spawn(async move |this, cx| {
            let result = pending.await.unwrap_or_else(|error| Err(error.to_string()));
            let _ = this.update(cx, |this, cx| {
                this.transfers.pending_load = None;
                this.transfers.recovery_error = result
                    .map(|pending| this.transfers.reconcile(pending))
                    .err();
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
        let name = transfer.name();
        let progress = Arc::new(Mutex::new(TransferProgress::default()));
        // Keep the latest counters at network speed and repaint at a fixed rate.
        // Seeding the rate meter here also preserves the very first offset when
        // several chunks arrive between frames.
        let counters = progress.clone();
        let report = move |bytes, total| {
            counters
                .lock()
                .unwrap()
                .report(bytes, total, Instant::now())
        };
        let backend = self.backend.clone();
        let work = transfer.clone();
        let uploaded = name.clone();
        let (control, mut task) = match work {
            Transfer::Upload { local, directory } => {
                let (sender, removed) = tokio::sync::oneshot::channel();
                let task = self.backend.runtime.spawn(async move {
                    backend
                        .upload_task(local, directory, report, removed)
                        .await
                        .map(|result| result.map(|bytes| (bytes, uploaded)))
                });
                (ActiveControl::Upload(sender), task)
            }
            Transfer::Download {
                remote,
                name,
                directory,
            } => {
                let (sender, paused) = tokio::sync::watch::channel(false);
                let task = self.backend.runtime.spawn(async move {
                    backend
                        .download_with_progress(remote, name, directory, report, paused)
                        .await
                        .map(|(bytes, path)| Some((bytes, path.display().to_string())))
                });
                (ActiveControl::Download(sender), task)
            }
        };
        self.transfers.control = Some(control);
        self.transfers.pending_load = None;
        self.status = tr_args(
            if transfer.is_upload() {
                "files-uploading"
            } else {
                "files-downloading"
            },
            &[("name", &name)],
        );
        if let Some(row) = self
            .transfers
            .rows
            .iter_mut()
            .rev()
            .find(|row| row.transfer == transfer && row.can_resume())
        {
            row.state = TransferState::Running;
            row.progress = progress.clone();
            row.restored = false;
        } else {
            self.transfers.rows.push(TransferTask {
                transfer,
                state: TransferState::Running,
                progress: progress.clone(),
                checkpoint: None,
                restored: false,
            });
        }
        self.operation = Some(Operation::Transfer(task.abort_handle()));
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
                    this.finish_transfer(result, window, cx);
                })
            });
        })
        .detach();
        cx.notify();
    }

    fn finish_transfer(
        &mut self,
        result: Result<Result<Option<(u64, String)>, String>, tokio::task::JoinError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.operation = None;
        self.transfers.control = None;
        if self.closing {
            return;
        }
        let connected = self.connected();
        let Some(row) = self.transfers.rows.iter_mut().find(|row| row.active()) else {
            return;
        };
        let name = row.transfer.name();
        let upload = row.transfer.is_upload();
        let paused = row.state == TransferState::Pausing
            && result.as_ref().is_err_and(|error| error.is_cancelled());
        let result = result.unwrap_or_else(|error| {
            Err(if error.is_cancelled() && !connected {
                tr("files-disconnected")
            } else {
                error.to_string()
            })
        });
        let message = match result {
            Ok(None) => {
                self.transfers.pending_load = None;
                self.transfers.rows.retain(|row| !row.active());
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
                    && self.directory.as_ref() == Some(directory)
                {
                    self.transfers.refresh_directory = Some(directory.clone());
                }
                message
            }
            Err(_) if paused => {
                row.state = TransferState::Paused;
                tr_args("files-upload-paused", &[("name", &name)])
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
                row.state = TransferState::Failed(detail);
                message
            }
        };
        if connected {
            if self.start_next_upload(window, cx) {
                return;
            }
            if let Some(path) = self.transfers.refresh_directory.take() {
                self.list(path, Some(message), window, cx);
            } else {
                self.status = message;
            }
        }
        if upload && self.transfers.visible {
            self.load_pending_uploads(cx);
        }
        cx.notify();
    }

    fn set_download_paused(&mut self, paused: bool, cx: &mut Context<Self>) {
        if let Some(ActiveControl::Download(signal)) = &self.transfers.control
            && let Some(row) = self.transfers.rows.iter_mut().find(|row| row.active())
        {
            signal.send_replace(paused);
            row.state = if paused {
                TransferState::Paused
            } else {
                TransferState::Running
            };
            self.status = tr_args(
                if paused {
                    "files-download-paused"
                } else {
                    "files-downloading"
                },
                &[("name", &row.transfer.name())],
            );
            cx.notify();
        }
    }

    fn pause_upload(&mut self, cx: &mut Context<Self>) {
        if !self.connected() {
            return;
        }
        if let Some(Operation::Transfer(task)) = &self.operation
            && let Some(row) = self.transfers.rows.iter_mut().find(|row| {
                row.transfer.is_upload()
                    && row.state == TransferState::Running
                    && row.progress.lock().unwrap().started()
            })
        {
            row.state = TransferState::Pausing;
            task.abort();
            cx.notify();
        }
    }

    fn remove_upload(
        &mut self,
        action: RemoveUpload,
        id: Uuid,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.ready() {
            return;
        }
        let (label, title, detail) = match action {
            RemoveUpload::Discard => (
                "files-discard",
                "files-discard-confirm",
                "files-discard-detail",
            ),
            RemoveUpload::ForgetLocalRecord => (
                "files-forget",
                "files-forget-confirm",
                "files-forget-detail",
            ),
        };
        let answer = window.prompt(
            PromptLevel::Warning,
            &tr_args(title, &[("name", &name)]),
            Some(&tr(detail)),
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
                                RemoveUpload::Discard => backend.discard_upload(id).await,
                                RemoveUpload::ForgetLocalRecord => backend.forget_upload(id).await,
                            }
                        });
                        this.run(
                            task,
                            Operation::Changing,
                            move |this, result, _, cx| match result {
                                Ok(()) => {
                                    this.transfers.removal_error = None;
                                    this.transfers.rows.retain(|row| row.checkpoint != Some(id));
                                    this.load_pending_uploads(cx);
                                }
                                Err(error) => this.transfers.removal_error = Some((id, error)),
                            },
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
}
