use super::*;
use gpui_kit::{
    component::{
        Selectable,
        menu::{DropdownMenu, PopupMenuItem},
        progress::Progress,
    },
    rems,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Filter {
    All,
    Active,
    Paused,
    Failed,
    Completed,
}

impl Filter {
    const OPTIONS: [Self; 5] = [
        Self::All,
        Self::Active,
        Self::Paused,
        Self::Failed,
        Self::Completed,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::All => "transfers-all",
            Self::Active => "files-task-running",
            Self::Paused => "files-task-paused",
            Self::Failed => "files-task-failed",
            Self::Completed => "files-task-completed",
        }
    }

    fn category(state: &TransferState) -> Self {
        match state {
            TransferState::Queued | TransferState::Running | TransferState::Pausing => Self::Active,
            TransferState::Paused | TransferState::WaitingForConnection => Self::Paused,
            TransferState::Failed(_) => Self::Failed,
            TransferState::Completed(..) => Self::Completed,
        }
    }
}

#[derive(Default)]
struct Summary {
    counts: [usize; 5],
    upload: u64,
    download: u64,
}

impl Summary {
    fn include(&mut self, row: &TransferTask, filter: Filter) -> bool {
        let category = Filter::category(&row.state);
        self.counts[Filter::All as usize] += 1;
        self.counts[category as usize] += 1;
        if row.active() {
            let rate = row
                .progress
                .lock()
                .unwrap()
                .rate
                .bytes_per_second(Instant::now());
            if row.transfer.is_upload() {
                self.upload += rate;
            } else {
                self.download += rate;
            }
        }
        filter == Filter::All || filter == category
    }

    fn footer(&self, cx: &App) -> Div {
        crate::ui::status_bar(cx)
            .child(format!(
                "{} {}",
                self.counts[Filter::Active as usize],
                tr("files-task-running")
            ))
            .child(Icon::new(Glyph::ArrowUp).xsmall())
            .child(format!("{}/s", file_size(self.upload)))
            .child(Icon::new(Glyph::ArrowDown).xsmall())
            .child(format!("{}/s", file_size(self.download)))
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .text_right()
                    .truncate()
                    .child(tr_count("files-count", self.counts[0] as u64, &[])),
            )
    }
}

#[derive(IntoElement)]
pub(crate) struct TransferList {
    sessions: Vec<(String, Entity<FilesWindow>)>,
    focus: FocusHandle,
    scoped: bool,
}

impl TransferList {
    pub(crate) fn new(sessions: Vec<(String, Entity<FilesWindow>)>, focus: FocusHandle) -> Self {
        Self {
            sessions,
            focus,
            scoped: false,
        }
    }
    pub(crate) fn for_source(mut self, source: Option<gpui_kit::EntityId>) -> Self {
        if let Some(id) = source {
            self.sessions.retain(|(_, panel)| panel.entity_id() == id);
            self.scoped = true;
        }
        self
    }
}

impl RenderOnce for TransferList {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        container_query(move |size, window, cx| {
            self.table(size.width / window.rem_size(), window, cx)
        })
    }
}

fn lane(width: f32) -> Div {
    div().w(rems(width)).flex_shrink_0().min_w_0().truncate()
}
const PROGRESS: f32 = 10.;
const SIZE: f32 = 10.;
const SPEED: f32 = 6.;
const STATE: f32 = 8.;
const ACTIONS: f32 = 8.;

impl TransferList {
    fn table(self, width: f32, window: &mut Window, cx: &mut App) -> impl IntoElement + use<> {
        let compact = width < 59.;
        let focus = self.focus.clone();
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
        let selection = window.use_keyed_state("transfer-filter", cx, |_, _| Filter::All);
        let selected = *selection.read(cx);
        let mut summary = Summary::default();
        let panels: Vec<_> = self
            .sessions
            .iter()
            .map(|(_, panel)| panel.downgrade())
            .collect();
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
                    .filter(|(_, row)| summary.include(row, selected))
                    .peekable();
                if rows.peek().is_none() && files.transfers.recovery_error.is_none() {
                    return None;
                }
                Some(
                    div()
                        .flex()
                        .flex_col()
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
                            div().id(row.id).child(files.render_transfer(
                                index,
                                row,
                                compact,
                                &self.focus,
                                cx,
                            ))
                        })),
                )
            });
            if let Some(section) = section {
                let files = panel.read(cx);
                let waiting = files
                    .transfers
                    .rows
                    .iter()
                    .filter(|row| row.state == TransferState::WaitingForConnection)
                    .count();
                sections.push((
                    id,
                    name,
                    files.endpoint().to_owned(),
                    files.connected(),
                    waiting,
                    section,
                ));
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
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .flex_wrap()
                    .gap_2()
                    .px_4()
                    .py_3()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(
                        div()
                            .text_lg()
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .child(tr("sidebar-transfers")),
                    )
                    .when(self.scoped, |bar| {
                        bar.child(
                            crate::ui::button("transfers-show-all", true)
                                .small()
                                .outline()
                                .label(tr("transfers-show-all"))
                                .on_click(move |_, window, cx| {
                                    focus.dispatch_action(
                                        &crate::terminal_view::ShowTransfers,
                                        window,
                                        cx,
                                    )
                                }),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_0p5()
                            .p_0p5()
                            .rounded(cx.theme().radius)
                            .bg(cx.theme().muted)
                            .border_1()
                            .border_color(cx.theme().border)
                            .children(Filter::OPTIONS.map(|filter| {
                                let selection = selection.clone();
                                let count = summary.counts[filter as usize];
                                let label = tr(filter.label());
                                crate::ui::button(filter.label(), true)
                                    .ghost()
                                    .small()
                                    .selected(filter == selected)
                                    .toggled(filter == selected)
                                    .accessibility_label(format!("{label} {count}"))
                                    .child(
                                        div().flex().gap_2().child(label).child(
                                            div()
                                                .text_color(cx.theme().muted_foreground)
                                                .child(count.to_string()),
                                        ),
                                    )
                                    .when(filter == selected, |b| {
                                        b.bg(cx.theme().background)
                                            .shadow_sm()
                                            .text_color(cx.theme().foreground)
                                    })
                                    .on_click(move |_, _, cx| {
                                        selection.update(cx, |active, cx| {
                                            *active = filter;
                                            cx.notify();
                                        })
                                    })
                            })),
                    )
                    .child(div().flex_1())
                    .child(
                        crate::ui::button(
                            "clear-completed",
                            summary.counts[Filter::Completed as usize] > 0,
                        )
                        .ghost()
                        .small()
                        .label(tr("transfers-clear"))
                        .on_click(move |_, _, cx| {
                            for panel in &panels {
                                let _ = panel.update(cx, |files, cx| {
                                    files.transfers.rows.retain(|row| {
                                        !matches!(row.state, TransferState::Completed(..))
                                    });
                                    cx.notify();
                                });
                            }
                        }),
                    ),
            )
            .when(!compact, |page| {
                page.child(
                    div()
                        .flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap_2()
                        .px_4()
                        .h_8()
                        .text_xs()
                        .bg(cx.theme().muted)
                        .text_color(cx.theme().muted_foreground)
                        .border_b_1()
                        .border_color(cx.theme().border)
                        .child(div().w_4())
                        .child(div().flex_1().child(tr("files-name")))
                        .child(lane(PROGRESS).child(tr("transfers-progress")))
                        .child(lane(SIZE).text_right().child(tr("files-size")))
                        .child(lane(SPEED).text_right().child(tr("transfers-speed")))
                        .child(lane(STATE).child(tr("transfers-status")))
                        .child(lane(ACTIONS)),
                )
            })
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
                            |(id, name, endpoint, online, waiting, rows)| {
                                let focus = self.focus.clone();
                                div()
                                    .id(("transfer-session", id))
                                    .test_support()
                                    .aria_label(name.clone())
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap_3()
                                            .px_4()
                                            .py_2()
                                            .border_b_1()
                                            .border_color(cx.theme().border)
                                            .child(
                                                div()
                                                    .truncate()
                                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                    .child(name),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .min_w_0()
                                                    .flex_1()
                                                    .truncate()
                                                    .font_family(
                                                        cx.theme().mono_font_family.clone(),
                                                    )
                                                    .text_color(cx.theme().muted_foreground)
                                                    .child(endpoint),
                                            )
                                            .child(crate::ui::status_dot(online, cx))
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(cx.theme().muted_foreground)
                                                    .child(if online {
                                                        tr("session-connected")
                                                    } else if waiting > 0 {
                                                        tr_count(
                                                            "transfers-waiting",
                                                            waiting as u64,
                                                            &[],
                                                        )
                                                    } else {
                                                        tr("session-disconnected")
                                                    }),
                                            )
                                            .when(!online, |header| {
                                                header.child(
                                                    crate::ui::button(
                                                        ("transfers-reconnect", id),
                                                        true,
                                                    )
                                                    .small()
                                                    .outline()
                                                    .label(tr("session-reconnect"))
                                                    .on_click(move |_, window, cx| {
                                                        focus.dispatch_action(
                                                            &crate::app::ReconnectFiles(id),
                                                            window,
                                                            cx,
                                                        )
                                                    }),
                                                )
                                            }),
                                    )
                                    .child(rows)
                            },
                        )),
                    ))
                }
            })
            .child(summary.footer(cx))
    }
}

impl FilesWindow {
    fn render_transfer(
        &self,
        index: usize,
        row: &TransferTask,
        compact: bool,
        focus: &FocusHandle,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let name = row.transfer.name();
        let (label, icon, source, destination) = match &row.transfer {
            Transfer::Upload {
                local, directory, ..
            } => (
                "files-task-upload",
                Glyph::ArrowUp,
                local.display().to_string(),
                iterm_files::display_remote_path(directory),
            ),
            Transfer::Download {
                remote, directory, ..
            } => (
                "files-task-download",
                Glyph::ArrowDown,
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
            TransferState::Completed(..) => "files-task-completed",
            TransferState::Failed(_) => "files-task-failed",
        });
        let percent = total.map(|total| {
            if total == 0 {
                if matches!(row.state, TransferState::Completed(..)) {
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
            TransferState::Completed(message, _) => format!("{paths}\n{message}"),
            _ => paths.clone(),
        };
        let running = matches!(row.state, TransferState::Running);
        let muted = cx.theme().muted_foreground;
        let (state_icon, state_color) = match &row.state {
            TransferState::Completed(..) => (Some(Glyph::Check), cx.theme().success),
            TransferState::Failed(_) => (Some(Glyph::Info), cx.theme().danger),
            TransferState::Paused | TransferState::WaitingForConnection => {
                (Some(Glyph::Pause), muted)
            }
            _ => (None, muted),
        };
        let status = match total {
            Some(total) if running && started && speed > 0 && total > bytes => {
                let seconds = (total - bytes).div_ceil(speed);
                let duration = if seconds >= 3600 {
                    format!(
                        "{}:{:02}:{:02}",
                        seconds / 3600,
                        seconds / 60 % 60,
                        seconds % 60
                    )
                } else {
                    format!("{}:{:02}", seconds / 60, seconds % 60)
                };
                tr_args("transfers-eta", &[("time", &duration)])
            }
            _ => state.clone(),
        };
        let progress = div()
            .flex()
            .items_center()
            .gap_2()
            .text_xs()
            .when(!compact, |bar| bar.w(rems(PROGRESS)).flex_shrink_0())
            .when(compact, |bar| bar.min_w_0().flex_1())
            .child(
                div().min_w_0().flex_1().child(
                    Progress::new(("files-task-progress", index))
                        .xsmall()
                        .color(if running { cx.theme().primary } else { muted })
                        .accessibility_label(title.clone())
                        .loading(percent.is_none() && running)
                        .value(percent.unwrap_or_default() as f32),
                ),
            )
            .child(lane(2.5).text_right().child(
                Label::new(percent.map_or_else(|| "—".into(), |p| format!("{p}%"))).text_xs(),
            ));
        let size = total.map_or_else(|| done.clone(), |n| format!("{done} / {}", file_size(n)));
        let numbers = div()
            .id(("files-task-metrics", index))
            .test_support()
            .role(gpui_kit::Role::Label)
            .aria_value(metrics.clone())
            .tooltip(move |window, cx| Tooltip::new(metrics.clone()).build(window, cx))
            .flex()
            .items_center()
            .gap_2()
            .text_xs()
            .when(!compact, |el| el.flex_shrink_0())
            .when(compact, |el| el.flex_1().min_w_0())
            .child(progress)
            .child(lane(SIZE).text_right().child(Label::new(size).text_xs()))
            .child(
                lane(SPEED).text_right().child(
                    Label::new(if running && started {
                        format!("{}/s", file_size(speed))
                    } else {
                        "—".into()
                    })
                    .text_xs(),
                ),
            );
        let status = lane(STATE)
            .flex()
            .gap_1()
            .items_center()
            .text_xs()
            .text_color(state_color)
            .children(state_icon.map(|icon| Icon::new(icon).xsmall()))
            .child(div().min_w_0().truncate().child(status));
        let identity = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .child(
                div()
                    .id("transfer-name")
                    .truncate()
                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                    .aria_label(title.clone())
                    .aria_description(description.clone())
                    .tooltip(move |window, cx| Tooltip::new(description.clone()).build(window, cx))
                    .child(name),
            )
            .child(div().truncate().text_xs().text_color(muted).child(paths));
        let mut columns = div()
            .flex()
            .items_center()
            .gap_2()
            .min_w_0()
            .child(
                div()
                    .w_4()
                    .flex_shrink_0()
                    .child(Icon::new(icon).small().text_color(muted)),
            )
            .child(identity);
        let mut result = div()
            .id(("files-task", index))
            .role(gpui_kit::Role::Group)
            .aria_label(format!("{title} · {state}"))
            .test_support()
            .flex()
            .flex_col()
            .gap_1()
            .px_4()
            .py_2()
            .border_b_1()
            .border_color(cx.theme().border);
        let controls = self
            .transfer_controls(index, row, started, focus, cx)
            .render(index);
        if compact {
            result = result.child(columns.child(controls)).child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_1()
                    .child(status)
                    .child(numbers),
            );
        } else {
            columns = columns.child(numbers).child(status).child(controls);
            result = result.child(columns);
        }
        result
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

    fn download_controls(&self, index: usize, row: &TransferTask, cx: &Context<Self>) -> Controls {
        let mut controls = Controls::default();
        if row.state == TransferState::Running
            && let Some(id) = row.checkpoint
        {
            return controls.primary(
                task_button(("files-task-pause", index), self.connected(), "files-pause")
                    .on_click(cx.listener(move |this, _, _, cx| this.pause_download(id, cx))),
            );
        }
        if !row.can_resume_download() {
            return controls;
        }
        // A failed setup can leave no checkpoint. Wait until reconciliation tells
        // us whether Retry should resume the partial or start a new download.
        if matches!(row.state, TransferState::Failed(_))
            && self.transfers.pending_load.is_some()
            && row.unverified_download
        {
            return controls;
        }
        let ready = self.ready();
        let row_id = row.id;
        let failed = matches!(row.state, TransferState::Failed(_));
        let (button, label) = if failed {
            ("files-task-download-again", "files-retry")
        } else {
            ("files-task-resume", "files-resume")
        };
        controls = controls.primary(task_button((button, index), ready, label).on_click(
            cx.listener(move |this, _, window, cx| {
                this.resume_download(|row| row.id == row_id, false, window, cx)
            }),
        ));
        if let Some(id) = row.checkpoint {
            controls = controls.secondary(
                secondary(
                    ("files-task-resume-strict", index),
                    ready,
                    "files-verify-resume",
                    Glyph::ShieldCheck,
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.resume_download(|row| row.checkpoint == Some(id), true, window, cx)
                })),
            );
            let name = row.transfer.name();
            controls = controls.secondary(
                secondary(
                    ("files-task-discard", index),
                    ready,
                    "files-discard-download",
                    Glyph::Trash,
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
        } else {
            // No saved progress or partial file to discard. Only remove the failed row.
            return controls.secondary(
                secondary(
                    ("files-task-remove", index),
                    true,
                    "files-remove-download",
                    Glyph::Trash,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.transfers.rows.retain(|row| {
                        row.id != row_id || !row.can_resume_download() || row.checkpoint.is_some()
                    });
                    cx.notify();
                })),
            );
        }
        if failed {
            let transfer = row.transfer.clone();
            controls = controls.secondary(
                secondary(
                    ("files-task-download-copy", index),
                    ready,
                    "files-download-new-copy",
                    Glyph::Copy,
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
        focus: &FocusHandle,
        cx: &Context<Self>,
    ) -> Controls {
        let ready = self.ready();
        let mut controls = Controls::default();
        if let TransferState::Completed(_, path) = &row.state {
            let id = row.id;
            let path = path.clone();
            let folder = match &row.transfer {
                Transfer::Upload { directory, .. } => Some(directory.clone()),
                _ => None,
            };
            let focus = focus.clone();
            let panel = cx.entity_id();
            controls = controls.primary(
                task_button(
                    ("files-task-show", index),
                    path.is_some() || ready,
                    "transfers-show",
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    if let Some(path) = &path {
                        cx.reveal_path(path);
                    } else if let Some(folder) = &folder
                        && this.ready()
                    {
                        this.list(folder.clone(), None, window, cx);
                        focus.dispatch_action(&crate::app::ShowTransferFolder(panel), window, cx);
                    }
                })),
            );
            return controls.secondary(
                secondary(
                    ("files-task-remove", index),
                    true,
                    "files-remove-completed",
                    Glyph::Trash,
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
            controls = controls.secondary(
                secondary(
                    ("files-task-remove", index),
                    self.connected() && controllable,
                    "files-remove-upload",
                    Glyph::ListMinus,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.control_upload(id, UploadCommand::Remove, cx);
                })),
            );
        }
        if row.state == TransferState::Running && started && controllable {
            controls = controls.primary(
                task_button(("files-task-pause", index), self.connected(), "files-pause").on_click(
                    cx.listener(move |this, _, _, cx| {
                        this.control_upload(id, UploadCommand::Pause, cx)
                    }),
                ),
            );
        } else if row.can_resume_upload() {
            let resume = row.checkpoint.is_some() || row.state == TransferState::Paused;
            controls = controls.primary(
                task_button(
                    ("files-task-resume", index),
                    self.can_choose_upload(),
                    if resume {
                        "files-resume"
                    } else {
                        "files-retry"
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
                controls = controls.secondary(
                    secondary(
                        ("files-task-discard", index),
                        ready,
                        "files-discard",
                        Glyph::Trash,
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
                controls = controls.secondary(
                    secondary(
                        ("files-task-forget", index),
                        ready,
                        "files-remove-upload",
                        Glyph::ListMinus,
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
            controls = controls.secondary(
                secondary(
                    ("files-task-remove", index),
                    ready,
                    "files-remove-upload",
                    Glyph::ListMinus,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    if this.ready()
                        && let Some(position) = this.transfers.rows.iter().position(|row| {
                            row.id == id
                                && row.transfer.is_upload()
                                && !row.active()
                                && row.checkpoint.is_none()
                        })
                    {
                        this.transfers.rows.remove(position);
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
) -> gpui_kit::component::button::Button {
    let label = tr(label);
    crate::ui::button(id, enabled)
        .small()
        .outline()
        .label(label)
}

#[derive(Default)]
struct Controls {
    primary: Option<gpui_kit::component::button::Button>,
    menu: Vec<Box<dyn Fn() -> PopupMenuItem>>,
}

impl Controls {
    fn primary(mut self, button: gpui_kit::component::button::Button) -> Self {
        self.primary = Some(button);
        self
    }
    fn secondary(mut self, item: impl Fn() -> PopupMenuItem + 'static) -> Self {
        self.menu.push(Box::new(item));
        self
    }
    fn render(self, index: usize) -> Div {
        lane(ACTIONS)
            .flex()
            .items_center()
            .justify_end()
            .gap_1()
            .children(self.primary)
            .child(
                div()
                    .w_6()
                    .flex_shrink_0()
                    .when(!self.menu.is_empty(), |slot| {
                        slot.child(
                            crate::ui::button(("files-task-more", index), true)
                                .small()
                                .ghost()
                                .icon(Glyph::More)
                                .accessibility_label(tr("transfers-more"))
                                .tooltip(tr("transfers-more"))
                                .dropdown_menu(move |menu, _, _| {
                                    self.menu
                                        .iter()
                                        .fold(menu, |menu, build| menu.item(build()))
                                }),
                        )
                    }),
            )
    }
}

struct Secondary {
    id: (&'static str, usize),
    enabled: bool,
    label: &'static str,
    icon: Glyph,
}

fn secondary(
    id: (&'static str, usize),
    enabled: bool,
    label: &'static str,
    icon: Glyph,
) -> Secondary {
    Secondary {
        id,
        enabled,
        label,
        icon,
    }
}
impl Secondary {
    fn on_click(
        self,
        click: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
    ) -> impl Fn() -> PopupMenuItem {
        let click = std::rc::Rc::new(click);
        move || {
            let label = tr(self.label);
            let id = self.id;
            let click = click.clone();
            PopupMenuItem::element(move |_, _| div().id(id).test_support().child(label.clone()))
                .accessibility_label(tr(self.label))
                .icon(self.icon)
                .disabled(!self.enabled)
                .on_click(move |event, window, cx| click(event, window, cx))
        }
    }
}
