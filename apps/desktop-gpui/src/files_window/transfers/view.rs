use super::*;
use gpui_kit::component::progress::Progress;

#[derive(IntoElement)]
pub(crate) struct TransferList {
    sessions: Vec<(String, Entity<FilesWindow>)>,
    focus: FocusHandle,
}

impl TransferList {
    pub(crate) fn new(sessions: Vec<(String, Entity<FilesWindow>)>, focus: FocusHandle) -> Self {
        Self { sessions, focus }
    }
}

impl RenderOnce for TransferList {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        // Sessions to the same host can discover the same saved checkpoint. Prefer
        // the worker that owns it, then a connected session that can resume it.
        let mut owners = HashMap::new();
        for (_, panel) in &self.sessions {
            let files = panel.read(cx);
            for row in &files.transfers.rows {
                let Some(id) = row.checkpoint else { continue };
                let rank = (row.active(), files.connected(), !row.restored);
                let owner = owners.entry(id).or_insert((rank, panel.entity_id()));
                if rank > owner.0 {
                    *owner = (rank, panel.entity_id());
                }
            }
        }
        let grouped = self.sessions.len() > 1;
        let mut sections = Vec::new();
        for (name, panel) in self.sessions {
            let id = panel.entity_id();
            let section = panel.update(cx, |files, cx| {
                let mut rows = files
                    .transfers
                    .rows
                    .iter()
                    .enumerate()
                    .rev()
                    .filter(|(_, row)| row.checkpoint.is_none_or(|job| owners[&job].1 == id))
                    .peekable();
                if rows.peek().is_none() && files.transfers.recovery_error.is_none() {
                    return None;
                }
                Some(
                    div()
                        .flex()
                        .flex_col()
                        .when(!files.connected(), |section| {
                            section.child(
                                div()
                                    .px_3()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(tr("files-disconnected")),
                            )
                        })
                        .when_some(files.transfers.recovery_error.as_ref(), |section, error| {
                            section.child(
                                div()
                                    .px_3()
                                    .text_sm()
                                    .text_color(cx.theme().danger)
                                    .child(error.clone()),
                            )
                        })
                        .children(rows.map(|(index, row)| {
                            div()
                                .id(row.id)
                                .child(files.render_transfer(index, row, cx))
                        })),
                )
            });
            if let Some(section) = section {
                sections.push((id, name, section));
            }
        }
        crate::ui::content_surface(cx)
            .id("files-transfers")
            .test_support()
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .flex_col()
            .text_sm()
            .child(
                div()
                    .flex_shrink_0()
                    .px_3()
                    .py_2()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(tr("sidebar-transfers")),
            )
            .map(|page| {
                if sections.is_empty() {
                    page.child(
                        div()
                            .flex_1()
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_color(cx.theme().muted_foreground)
                            .child(tr("files-transfers-empty")),
                    )
                } else {
                    page.child(div().flex_1().min_h_0().overflow_y_scrollbar().child(
                        div().flex().flex_col().children(sections.into_iter().map(
                            |(id, name, rows)| {
                                div()
                                    .id(("transfer-session", id))
                                    .test_support()
                                    .aria_label(name.clone())
                                    .when(grouped, |section| {
                                        section.child(
                                            div()
                                                .px_3()
                                                .py_1()
                                                .text_xs()
                                                .bg(cx.theme().muted)
                                                .text_color(cx.theme().muted_foreground)
                                                .truncate()
                                                .child(name),
                                        )
                                    })
                                    .child(rows)
                            },
                        )),
                    ))
                }
            })
    }
}

impl FilesWindow {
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
                iterm_files::display_remote_path(directory),
            ),
            Transfer::Download {
                remote, directory, ..
            } => (
                "files-task-download",
                IconName::Download,
                iterm_files::display_remote_path(remote),
                directory.display().to_string(),
            ),
        };
        let title = tr_args(label, &[("name", &name)]);
        let (bytes, total, speed, started) = {
            let progress = row.progress.lock().unwrap();
            (
                progress.bytes,
                progress.total,
                progress.rate.bytes_per_second(Instant::now()),
                progress.rate.started(),
            )
        };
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
            TransferState::Running if !started => "files-task-preparing",
            TransferState::Running => "files-task-running",
            TransferState::Pausing => "files-task-pausing",
            TransferState::Paused => "files-task-paused",
            TransferState::WaitingForConnection => "files-task-waiting-for-connection",
            TransferState::Completed(_) => "files-task-completed",
            TransferState::Failed(_) => "files-task-failed",
        });
        let percent = total.map(|total| {
            if total == 0 {
                if matches!(row.state, TransferState::Completed(_)) {
                    100
                } else {
                    0
                }
            } else {
                (u128::from(bytes) * 100 / u128::from(total)).min(100) as u64
            }
        });
        let done = file_size(bytes);
        let mut metrics = if let (Some(total), Some(percent)) = (total, percent) {
            tr_args(
                "files-task-progress",
                &[
                    ("done", &done),
                    ("total", &file_size(total)),
                    ("percent", &percent.to_string()),
                ],
            )
        } else {
            tr_args("files-task-progress-unknown", &[("done", &done)])
        };
        if matches!(row.state, TransferState::Running) && started {
            metrics = tr_args(
                if row.transfer.is_upload() {
                    "files-task-upload-speed"
                } else {
                    "files-task-download-speed"
                },
                &[("progress", &metrics), ("speed", &file_size(speed))],
            );
        }
        let paths = tr_args(
            "files-task-paths",
            &[("source", &source), ("destination", &destination)],
        );
        let description = match &row.state {
            TransferState::Completed(message) => format!("{paths}\n{message}"),
            _ => paths,
        };
        let show_progress = row.active() || row.state == TransferState::Paused;
        div()
            .id(("files-task", index))
            .role(gpui_kit::Role::Group)
            .aria_label(format!("{title} · {state}"))
            .test_support()
            .flex()
            .flex_col()
            .gap_1()
            .px_3()
            .py_1()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .min_h_7()
                    .child(
                        Icon::new(icon)
                            .small()
                            .text_color(cx.theme().muted_foreground),
                    )
                    .child(
                        div()
                            .id("transfer-name")
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .aria_label(title.clone())
                            .aria_description(description.clone())
                            .tooltip(move |window, cx| {
                                Tooltip::new(description.clone()).build(window, cx)
                            })
                            .child(name),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(state),
                    )
                    .child(self.transfer_controls(index, row, started, cx)),
            )
            .child(
                Label::new(metrics)
                    .id(("files-task-metrics", index))
                    .text_xs()
                    .text_color(cx.theme().muted_foreground),
            )
            .when(show_progress, |el| {
                el.child(
                    Progress::new(("files-task-progress", index))
                        .xsmall()
                        .accessibility_label(title)
                        .loading(percent.is_none() && row.active())
                        .value(percent.unwrap_or_default() as f32),
                )
            })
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
            .when_some(
                match &row.state {
                    TransferState::Failed(error) => Some(error),
                    _ => None,
                },
                |el, error| {
                    el.child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().danger)
                            .child(error.clone()),
                    )
                },
            )
    }

    fn download_controls(&self, index: usize, row: &TransferTask, cx: &Context<Self>) -> Div {
        let mut controls = div().flex().gap_1().items_center();
        if row.state == TransferState::Running
            && let Some(id) = row.checkpoint
        {
            return controls.child(
                task_button(
                    ("files-task-pause", index),
                    self.connected(),
                    "files-pause",
                    IconName::Pause,
                )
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
                    task_button(
                        (button, index),
                        ready,
                        label,
                        if strict {
                            IconName::ShieldCheck
                        } else {
                            IconName::Play
                        },
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.resume_download(id, strict, window, cx)
                    })),
                );
            }
            let name = row.transfer.name();
            controls = controls.child(
                task_button(
                    ("files-task-discard", index),
                    ready,
                    "files-discard-download",
                    IconName::Trash,
                )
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
                task_button(
                    ("files-task-download-again", index),
                    ready,
                    "files-download-again",
                    IconName::RotateCcw,
                )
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
        let mut controls = div().flex().gap_1().items_center();
        if matches!(row.state, TransferState::Completed(_)) {
            let id = row.id;
            return controls.child(
                task_button(
                    ("files-task-remove", index),
                    true,
                    "files-remove-completed",
                    IconName::Trash,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.transfers.rows.retain(|row| row.id != id);
                    cx.notify();
                })),
            );
        }
        if !row.transfer.is_upload() {
            return self.download_controls(index, row, cx);
        }
        let id = row.id;
        let controllable = self
            .transfers
            .uploads
            .get(&id)
            .is_some_and(|upload| upload.control.is_some());
        if row.state == TransferState::Running {
            controls = controls.child(
                task_button(
                    ("files-task-remove", index),
                    self.connected() && controllable,
                    "files-remove-upload",
                    IconName::ListMinus,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.control_upload(id, UploadCommand::Remove, cx);
                })),
            );
        }
        if row.state == TransferState::Running && started && controllable {
            controls = controls.child(
                task_button(
                    ("files-task-pause", index),
                    self.connected(),
                    "files-pause",
                    IconName::Pause,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.control_upload(id, UploadCommand::Pause, cx)
                })),
            );
        } else if row.can_resume_upload() {
            let resume = row.checkpoint.is_some() || row.state == TransferState::Paused;
            controls = controls.child(
                task_button(
                    ("files-task-resume", index),
                    self.can_choose_upload(),
                    if resume {
                        "files-resume"
                    } else {
                        "files-retry"
                    },
                    if resume {
                        IconName::Play
                    } else {
                        IconName::RotateCcw
                    },
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    if this.can_choose_upload()
                        && let Some(index) = this
                            .transfers
                            .rows
                            .iter()
                            .position(|row| row.id == id && row.can_resume_upload())
                    {
                        this.start_transfer(index, None, false, window, cx);
                    }
                })),
            );
            if let Some(id) = row.checkpoint {
                let name = row.transfer.name();
                let discard_name = name.clone();
                controls = controls.child(
                    task_button(
                        ("files-task-discard", index),
                        ready,
                        "files-discard",
                        IconName::Trash,
                    )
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
                    task_button(
                        ("files-task-forget", index),
                        ready,
                        "files-remove-upload",
                        IconName::ListMinus,
                    )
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
                task_button(
                    ("files-task-remove", index),
                    ready,
                    "files-remove-upload",
                    IconName::ListMinus,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    if this.ready()
                        && this.transfers.rows.get(index).is_some_and(|row| {
                            row.transfer.is_upload() && !row.active() && row.checkpoint.is_none()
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

fn task_button(
    id: (&'static str, usize),
    enabled: bool,
    label: &'static str,
    icon: IconName,
) -> gpui_kit::component::button::Button {
    let label = tr(label);
    crate::ui::button(id, enabled)
        .small()
        .ghost()
        .icon(icon)
        .accessibility_label(label.clone())
        .tooltip(label)
}
