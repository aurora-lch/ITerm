use super::*;
use gpui_kit::component::progress::Progress;

impl FilesWindow {
    pub(in crate::files_window) fn render_transfers(
        &self,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let list = div().flex().flex_col().children(
            self.transfers
                .rows
                .iter()
                .enumerate()
                .rev()
                .map(|(index, row)| self.render_transfer(index, row, cx)),
        );
        div()
            .id("files-transfers")
            .test_support()
            .size_full()
            .flex()
            .flex_col()
            .font_family(cx.theme().font_family.clone())
            .text_sm()
            .track_focus(&self.list_focus)
            .child(
                div()
                    .px_4()
                    .py_3()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(tr_args(
                        "files-transfers-title",
                        &[("host", &self.backend.host)],
                    )),
            )
            .when(!self.connected(), |page| {
                page.child(div().px_4().child(tr("files-disconnected")))
            })
            .when_some(self.transfers.recovery_error.as_ref(), |page, error| {
                page.child(
                    div()
                        .px_4()
                        .text_color(cx.theme().danger)
                        .child(error.clone()),
                )
            })
            .when(self.transfers.rows.is_empty(), |page| {
                page.child(
                    div()
                        .flex_1()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_color(cx.theme().muted_foreground)
                        .child(tr("files-transfers-empty")),
                )
            })
            .when(!self.transfers.rows.is_empty(), |page| {
                page.child(div().flex_1().min_h_0().overflow_y_scrollbar().child(list))
            })
    }

    fn render_transfer(
        &self,
        index: usize,
        row: &TransferTask,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let name = row.transfer.name();
        let (label, icon, source, destination) = match &row.transfer {
            Transfer::Upload {
                local, directory, ..
            } => (
                "files-task-upload",
                IconName::Upload,
                local.display().to_string(),
                directory.clone(),
            ),
            Transfer::Download {
                remote, directory, ..
            } => (
                "files-task-download",
                IconName::Download,
                remote.clone(),
                directory.display().to_string(),
            ),
        };
        let title = tr_args(label, &[("name", &name)]);
        let progress = *row.progress.lock().unwrap();
        let state = tr(match &row.state {
            TransferState::Queued
                if row
                    .reservation
                    .as_ref()
                    .is_some_and(|job| job.lease.is_none()) =>
            {
                "files-task-saving"
            }
            TransferState::Queued => "files-task-queued",
            TransferState::Running if !progress.started() => "files-task-preparing",
            TransferState::Running => "files-task-running",
            TransferState::Pausing => "files-task-pausing",
            TransferState::Paused => "files-task-paused",
            TransferState::WaitingForConnection => "files-task-waiting-for-connection",
            TransferState::Completed(_) => "files-task-completed",
            TransferState::Failed(_) => "files-task-failed",
        });
        let percent = progress.total.map(|total| {
            if total == 0 {
                if matches!(row.state, TransferState::Completed(_)) {
                    100
                } else {
                    0
                }
            } else {
                (u128::from(progress.bytes) * 100 / u128::from(total)).min(100) as u64
            }
        });
        let mut metrics = file_size(progress.bytes);
        if let (Some(total), Some(percent)) = (progress.total, percent) {
            metrics = tr_args(
                "files-task-progress",
                &[
                    ("done", &metrics),
                    ("total", &file_size(total)),
                    ("percent", &percent.to_string()),
                ],
            );
        }
        if row.active() {
            metrics = tr_args(
                "files-task-speed",
                &[
                    ("progress", &metrics),
                    ("speed", &file_size(progress.speed)),
                ],
            );
        }
        let detail = match &row.state {
            TransferState::Failed(message) | TransferState::Completed(message) => Some(message),
            _ => None,
        };
        div()
            .id(("files-task", index))
            .role(gpui_kit::Role::Group)
            .aria_label(format!("{title} · {state}"))
            .test_support()
            .flex()
            .flex_col()
            .gap_1()
            .px_4()
            .py_3()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(Icon::new(icon).small())
                    .child(div().flex_1().min_w_0().truncate().child(title.clone()))
                    .child(state),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(tr_args(
                        "files-task-paths",
                        &[("source", &source), ("destination", &destination)],
                    )),
            )
            .when(row.active() || row.state == TransferState::Paused, |row| {
                row.child(
                    Progress::new(("files-task-progress", index))
                        .xsmall()
                        .accessibility_label(title)
                        .loading(percent.is_none())
                        .value(percent.unwrap_or_default() as f32),
                )
            })
            .child(
                div()
                    .flex()
                    .gap_2()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .id(("files-task-metrics", index))
                            .aria_label(metrics.clone())
                            .test_support()
                            .child(metrics),
                    )
                    .child(self.transfer_controls(index, row, progress.started(), cx)),
            )
            .when_some(
                self.transfers
                    .removal_error
                    .as_ref()
                    .filter(|(failed, _)| row.checkpoint == Some(*failed)),
                |el, (_, error)| {
                    el.child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().danger)
                            .child(error.clone()),
                    )
                },
            )
            .when_some(detail, |el, detail| {
                el.child(div().text_xs().child(detail.clone()))
            })
    }

    fn download_controls(&self, index: usize, row: &TransferTask, cx: &Context<Self>) -> Div {
        let mut controls = div().flex().flex_wrap().gap_2().items_center();
        if row.state == TransferState::Running
            && let Some(id) = row.checkpoint
        {
            return controls.child(
                crate::ui::button(("files-task-pause", index), self.connected())
                    .small()
                    .label(tr("files-pause"))
                    .on_click(cx.listener(move |this, _, _, cx| this.pause_download(id, cx))),
            );
        }
        if !matches!(row.state, TransferState::Failed(_) | TransferState::Paused) {
            return controls;
        }
        let ready = self.ready();
        if let Some(id) = row.checkpoint {
            for (button, label, strict) in [
                ("files-task-resume", "files-resume", false),
                ("files-task-resume-strict", "files-verify-resume", true),
            ] {
                controls = controls.child(
                    crate::ui::button((button, index), ready)
                        .small()
                        .label(tr(label))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.resume_download(id, strict, window, cx)
                        })),
                );
            }
            let name = row.transfer.name();
            controls = controls.child(
                crate::ui::button(("files-task-discard", index), ready)
                    .small()
                    .ghost()
                    .label(tr("files-discard-download"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.remove_transfer(
                            RemoveTransfer::DiscardDownload,
                            id,
                            name.clone(),
                            window,
                            cx,
                        )
                    })),
            );
        }
        if matches!(row.state, TransferState::Failed(_)) {
            let transfer = row.transfer.clone();
            controls = controls.child(
                crate::ui::button(("files-task-download-again", index), ready)
                    .small()
                    .label(tr("files-download-again"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.transfer(transfer.clone(), window, cx)
                    })),
            );
        }
        controls
    }

    fn transfer_controls(
        &self,
        index: usize,
        row: &TransferTask,
        started: bool,
        cx: &Context<Self>,
    ) -> Div {
        let ready = self.ready();
        let mut controls = div().flex().gap_2().items_center();
        if !row.transfer.is_upload() {
            return self.download_controls(index, row, cx);
        }
        if row.state == TransferState::Running {
            controls = controls.child(
                crate::ui::button(
                    ("files-task-remove", index),
                    self.connected() && self.transfers.upload_control.is_some(),
                )
                .small()
                .ghost()
                .label(tr("files-remove-upload"))
                .on_click(cx.listener(|this, _, _, cx| {
                    if let Some(remove) = this.transfers.upload_control.take() {
                        let _ = remove.send(UploadCommand::Remove);
                        cx.notify();
                    }
                })),
            );
        }
        if row.state == TransferState::Running && started && self.transfers.upload_control.is_some()
        {
            controls = controls.child(
                crate::ui::button(("files-task-pause", index), self.connected())
                    .small()
                    .label(tr("files-pause"))
                    .on_click(cx.listener(|this, _, _, cx| this.pause_upload(cx))),
            );
        } else if row.can_resume_upload() {
            let transfer = row.transfer.clone();
            let resume = row.checkpoint.is_some() || row.state == TransferState::Paused;
            controls = controls.child(
                crate::ui::button(("files-task-resume", index), ready)
                    .small()
                    .label(tr(if resume {
                        "files-resume"
                    } else {
                        "files-retry"
                    }))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.transfer(transfer.clone(), window, cx)
                    })),
            );
            if let Some(id) = row.checkpoint {
                let name = row.transfer.name();
                let discard_name = name.clone();
                controls = controls.child(
                    crate::ui::button(("files-task-discard", index), ready)
                        .small()
                        .ghost()
                        .label(tr("files-discard"))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.remove_transfer(
                                RemoveTransfer::DiscardUpload,
                                id,
                                discard_name.clone(),
                                window,
                                cx,
                            )
                        })),
                );
                controls = controls.child(
                    crate::ui::button(("files-task-forget", index), ready)
                        .small()
                        .ghost()
                        .label(tr("files-remove-upload"))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.remove_transfer(
                                RemoveTransfer::ForgetLocalRecord,
                                id,
                                name.clone(),
                                window,
                                cx,
                            )
                        })),
                );
            }
        }
        if !row.active()
            && row.state != TransferState::Queued
            && row.checkpoint.is_none()
            && self.transfers.pending_load.is_none()
            && self.transfers.recovery_error.is_none()
        {
            controls = controls.child(
                crate::ui::button(("files-task-remove", index), ready)
                    .small()
                    .ghost()
                    .label(tr("files-remove-upload"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this.ready()
                            && this.transfers.rows.get(index).is_some_and(|row| {
                                row.transfer.is_upload()
                                    && !row.active()
                                    && row.checkpoint.is_none()
                            })
                        {
                            this.transfers.rows.remove(index);
                            cx.notify();
                        }
                    })),
            );
        }
        controls
    }
}
