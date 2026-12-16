use super::*;

impl Transfers {
    pub(super) fn reconcile_downloads(&mut self, pending: Vec<PendingDownload>) {
        // A filename can have several independent partials, even in the same directory.
        let records: HashMap<_, _> = pending.iter().map(|job| (job.id, job)).collect();
        self.rows.retain_mut(|row| {
            if row.transfer.is_upload() || row.active() {
                return true;
            }
            let Some(id) = row.checkpoint else {
                return true;
            };
            row.unverified_download = false;
            if let Some(record) = records.get(&id) {
                if record.active {
                    return false;
                }
                let mut progress = row.progress.lock().unwrap();
                progress.bytes = record.completed;
                progress.total = record.total;
                return true;
            }
            if matches!(row.state, TransferState::Failed(_)) && !row.restored {
                // Setup can fail before a record exists. The failed row can start over.
                row.checkpoint = None;
                return true;
            }
            false
        });
        let shown: std::collections::HashSet<_> = self
            .rows
            .iter()
            .filter(|row| !row.transfer.is_upload())
            .filter_map(|row| row.checkpoint)
            .collect();
        for job in pending {
            if job.active || shown.contains(&job.id) {
                continue;
            }
            let mut row = TransferTask::new(
                Transfer::Download {
                    remote: job.remote,
                    name: job.name,
                    directory: job.directory,
                },
                TransferState::Paused,
            );
            row.checkpoint = Some(job.id);
            row.restored = true;
            row.progress
                .lock()
                .unwrap()
                .report(job.completed, job.total, Instant::now());
            self.rows.push(row);
        }
    }
}

impl FilesWindow {
    pub(in crate::files_window) fn check_for_saved_download(
        &mut self,
        remote: String,
        name: String,
        directory: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let backend = self.backend.clone();
        self.status = tr_args("files-checking-downloads", &[("name", &name)]);
        let lookup = self.backend.runtime.spawn(async move {
            let jobs = backend.pending_downloads().await?;
            // The same folder can be selected through a symlink. The output basename can
            // also differ from the remote name when it contains reserved characters.
            let target = tokio::fs::canonicalize(&directory).await.ok();
            let mut matches = Vec::new();
            for job in jobs
                .iter()
                .filter(|job| !job.active && job.remote == remote)
            {
                if job.directory == directory
                    || (target.is_some()
                        && tokio::fs::canonicalize(&job.directory).await.ok() == target)
                {
                    matches.push(job.id);
                    if matches.len() == 2 {
                        break;
                    }
                }
            }
            Ok((jobs, matches, remote, directory))
        });
        self.run(
            lookup,
            Operation::Changing,
            move |this, result, window, cx| {
                let (jobs, matches, remote, directory) = match result {
                    Ok(found) => found,
                    Err(error) => {
                        this.status = tr_args(
                            "files-download-error",
                            &[("name", &name), ("error", &error)],
                        );
                        return;
                    }
                };
                this.transfers.pending_load = None;
                this.transfers.reconcile_downloads(jobs);
                let transfer = Transfer::Download {
                    remote,
                    name,
                    directory,
                };
                let Some(&id) = matches.first() else {
                    this.transfer(transfer, window, cx);
                    return;
                };
                let several = matches.len() > 1;
                let title = tr_args("files-download-match", &[("name", &transfer.name())]);
                let detail = tr(if several {
                    "files-download-match-several"
                } else {
                    "files-download-match-one"
                });
                let action = tr(if several {
                    "sidebar-transfers"
                } else {
                    "files-resume"
                });
                let answer = window.prompt(
                    PromptLevel::Info,
                    &title,
                    Some(&detail),
                    &[
                        PromptButton::cancel(tr("files-action-cancel")),
                        PromptButton::new(action),
                        PromptButton::new(tr("files-download-new-copy")),
                    ],
                    cx,
                );
                let response = cx.spawn_in(window, async move |view, cx| {
                    let choice = answer.await;
                    let _ = cx.update(|window, cx| {
                        view.update(cx, |view, cx| {
                            view.operation = None;
                            if !view.connected() {
                                return;
                            }
                            view.status.clear();
                            match choice {
                                Ok(1) if several => view.list_focus.dispatch_action(
                                    &crate::terminal_view::ShowTransfers,
                                    window,
                                    cx,
                                ),
                                Ok(1) => view.resume_download(
                                    |row| row.checkpoint == Some(id),
                                    false,
                                    window,
                                    cx,
                                ),
                                Ok(2) => view.transfer(transfer, window, cx),
                                _ => {}
                            }
                            cx.notify();
                        })
                    });
                });
                this.operation = Some(Operation::Picker {
                    _response: response,
                });
            },
            window,
            cx,
        );
    }

    pub(super) fn pause_download(&mut self, id: Uuid, cx: &mut Context<Self>) {
        if self.connected()
            && let Some(download) = self.transfers.downloads.get(&id)
            && let Some(row) = self
                .transfers
                .rows
                .iter_mut()
                .find(|row| row.checkpoint == Some(id) && row.state == TransferState::Running)
            && download.pause.send(true).is_ok()
        {
            row.state = TransferState::Pausing;
            cx.notify();
        }
    }

    pub(super) fn resume_download(
        &mut self,
        is_target: impl Fn(&TransferTask) -> bool,
        strict: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.ready()
            && let Some(index) = self
                .transfers
                .rows
                .iter()
                .position(|row| row.can_resume_download() && is_target(row))
        {
            self.start_transfer(index, None, strict, window, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claiming_one_of_two_identical_downloads_only_withdraws_its_own_task() {
        let first = PendingDownload {
            id: Uuid::new_v4(),
            remote: "/report.pdf".into(),
            name: "report.pdf".into(),
            directory: PathBuf::from("Downloads"),
            completed: 8192,
            total: Some(10000),
            active: false,
        };
        let second = PendingDownload {
            id: Uuid::new_v4(),
            completed: 2048,
            ..first.clone()
        };
        let mut tasks = Transfers::default();
        tasks.reconcile_downloads(vec![first.clone(), second.clone()]);
        tasks.reconcile_uploads(Vec::new());
        assert_eq!(tasks.rows.len(), 2);
        tasks.reconcile_downloads(vec![
            PendingDownload {
                active: true,
                ..first.clone()
            },
            second.clone(),
        ]);
        assert_eq!(tasks.rows.len(), 1);
        assert_eq!(tasks.rows[0].checkpoint, Some(second.id));
        assert_eq!(tasks.rows[0].progress.lock().unwrap().bytes, 2048);

        tasks.reconcile_downloads(vec![first.clone()]);
        assert_eq!(tasks.rows.len(), 1);
        assert_eq!(tasks.rows[0].checkpoint, Some(first.id));
        assert_eq!(tasks.rows[0].progress.lock().unwrap().bytes, 8192);
    }
}
