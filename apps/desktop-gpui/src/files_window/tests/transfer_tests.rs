use super::*;
use gpui_kit::test::TestQueryExt;

fn show_tasks(view: &Entity<FilesWindow>, cx: &mut TestAppContext) {
    cx.update(|cx| view.update(cx, |view, cx| view.set_tasks_visible(true, cx)));
    cx.run_until_parked();
}

fn drop_files(handle: AnyWindowHandle, paths: &[PathBuf], cx: &mut TestAppContext) {
    use gpui_kit::{ExternalPaths, FileDropEvent, PlatformInput};
    handle
        .update(cx, |_, window, cx| {
            window.render_frame(cx);
            let position = window.find("files-list-surface").bounds().center();
            for event in [
                FileDropEvent::Entered {
                    position,
                    paths: ExternalPaths(paths.iter().cloned().collect()),
                },
                FileDropEvent::Submit { position },
            ] {
                window.dispatch_event(PlatformInput::FileDrop(event), cx);
            }
        })
        .unwrap();
}

fn wait_for_upload_open(server: &TestServer, runtime: &Runtime, cx: &mut TestAppContext) {
    wait_for_transfer_signal(&server.file_open_started, runtime, cx);
}

pub(crate) fn wait_for_transfer_signal(
    signal: &tokio::sync::Notify,
    runtime: &Runtime,
    cx: &mut TestAppContext,
) {
    let notified = signal.notified();
    tokio::pin!(notified);
    wait_for_ui(runtime, cx, |_| {
        runtime.block_on(async {
            tokio::time::timeout(Duration::from_millis(2), notified.as_mut())
                .await
                .is_ok()
        })
    });
}

#[gpui_kit::test]
fn picker_batches_and_drops_share_slots_across_tabs(cx: &mut TestAppContext) {
    let runtime = Builder::new_current_thread().enable_all().build().unwrap();
    let (server, _session, handle, view) = open(Behavior::DelayedFileOpen, &runtime, cx);
    let backend = cx.update(|cx| view.read(cx).backend.clone());
    let (other, second_view) = mount_panel(backend, cx);
    wait_for_directory("/", &second_view, &runtime, cx);
    let local = tempfile::tempdir().unwrap();
    let paths = ["a", "b", "c", "d", "e"].map(|name| {
        let path = local.path().join(name);
        std::fs::write(&path, name).unwrap();
        path
    });
    click(handle, "files-upload", cx);
    cx.simulate_path_prompt_response(|options| {
        assert!(options.multiple);
        Some(paths[..3].to_vec())
    });
    let partials = || {
        server
            .files
            .lock()
            .unwrap()
            .keys()
            .filter(|name| name.starts_with("/.iterm-upload-"))
            .count()
    };
    wait_for_ui(&runtime, cx, |_| partials() == 2);
    // A second toolbar selection can join the same tab while both slots are busy.
    click(handle, "files-upload", cx);
    cx.simulate_path_prompt_response(|_| Some(vec![paths[3].clone()]));
    show_tasks(&view, cx);
    let row_label = |handle: AnyWindowHandle, index: usize, cx: &mut TestAppContext| {
        handle
            .update(cx, |_, window, cx| {
                window.render_frame(cx);
                window
                    .try_find(("files-task", index))
                    .and_then(|row| row.label().map(str::to_owned))
            })
            .unwrap()
    };
    wait_for_ui(&runtime, cx, |cx| {
        row_label(handle, 3, cx).is_some_and(|label| label.contains("Queued"))
    });
    drop_files(other, &paths[4..], cx);
    show_tasks(&second_view, cx);
    wait_for_ui(&runtime, cx, |cx| {
        row_label(other, 0, cx).is_some_and(|label| label.contains("Queued"))
    });
    assert_eq!(partials(), 2);
    // Removing b must release precisely its slot. c is ahead of d and e.
    click(handle, ("files-task-more", 1usize), cx);
    click(handle, ("files-task-remove", 1usize), cx);
    wait_for_ui(&runtime, cx, |cx| {
        partials() == 3
            && row_label(handle, 1, cx).is_some_and(|label| label == "Upload · c · Preparing…")
    });
    assert!(row_label(other, 0, cx).unwrap().contains("Queued"));
    wait_for_ui(&runtime, cx, |_| {
        server.allow_file_open.notify_waiters();
        let files = server.files.lock().unwrap();
        ["/a", "/c", "/d", "/e"]
            .iter()
            .all(|path| files.contains_key(*path))
    });
    wait_for_directory("/", &view, &runtime, cx);
    wait_for_directory("/", &second_view, &runtime, cx);
    let files = server.files.lock().unwrap();
    for name in ["a", "c", "d", "e"] {
        assert_eq!(files[&format!("/{name}")], name.as_bytes());
    }
    assert!(!files.contains_key("/b"));
}

#[gpui_kit::test]
fn pausing_the_second_upload_admits_the_next_file_and_resumes_the_selected_row(
    cx: &mut TestAppContext,
) {
    let runtime = Builder::new_current_thread().enable_all().build().unwrap();
    let (server, _session, handle, view) = open(Behavior::SlowWrite, &runtime, cx);
    let disk = tempfile::tempdir().unwrap();
    let files =
        [("first", 128 * 1024), ("second", 256 * 1024), ("third", 8)].map(|(name, size)| {
            let path = disk.path().join(name);
            std::fs::write(&path, vec![name.as_bytes()[0]; size]).unwrap();
            path
        });
    drop_files(handle, &files, cx);
    show_tasks(&view, cx);
    wait_for_ui(&runtime, cx, |cx| {
        cx.executor().advance_clock(Duration::from_millis(500));
        handle
            .update(cx, |_, window, cx| {
                window.render_frame(cx);
                window.try_find(("files-task-pause", 1usize)).is_some()
            })
            .unwrap()
    });
    click(handle, ("files-task-pause", 1usize), cx);
    wait_for_directory("/", &view, &runtime, cx);
    {
        let files = server.files.lock().unwrap();
        assert!(files.contains_key("/first") && files.contains_key("/third"));
        assert!(!files.contains_key("/second"));
    }
    click(handle, "files-task-paused", cx);
    handle
        .update(cx, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find(("files-task", 0usize)).is_none());
            assert!(window.try_find(("files-task", 2usize)).is_none());
            assert!(window.find(("files-task", 1usize)).visible());
        })
        .unwrap();
    click(handle, ("files-task-resume", 1usize), cx);
    wait_for_directory("/", &view, &runtime, cx);
    assert_eq!(
        server.files.lock().unwrap()["/second"],
        vec![b's'; 256 * 1024]
    );
}

#[cfg(target_os = "linux")]
#[gpui_kit::test]
fn queued_batch_keeps_a_bounded_number_of_journal_descriptors(cx: &mut TestAppContext) {
    let runtime = Builder::new_current_thread().enable_all().build().unwrap();
    let (server, _session, handle, view) = open(Behavior::DelayedFileOpen, &runtime, cx);
    let local = tempfile::tempdir().unwrap();
    let files: Vec<_> = (0..64)
        .map(|i| {
            let path = local.path().join(format!("file-{i}.bin"));
            std::fs::write(&path, b"x").unwrap();
            path
        })
        .collect();
    drop_files(handle, &files, cx);
    wait_for_upload_open(&server, &runtime, cx);
    let backend = cx.update(|cx| view.read(cx).backend.clone());
    let pending = runtime.block_on(backend.pending_uploads()).unwrap();
    assert_eq!(pending.len(), files.len());
    let locks: std::collections::HashSet<_> = pending
        .iter()
        .map(|record| format!("{}.lock", record.id))
        .collect();
    let fds: Vec<_> = std::fs::read_dir("/proc/self/fd")
        .unwrap()
        .filter_map(|fd| std::fs::read_link(fd.ok()?.path()).ok())
        .collect();
    let endpoint = fds
        .iter()
        .find(|fd| {
            fd.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| locks.contains(name))
        })
        .expect("running upload owns its job lock")
        .parent()
        .unwrap();
    let count = fds
        .iter()
        .filter(|fd| fd.parent() == Some(endpoint))
        .count();
    assert!(
        count <= 4,
        "{count} journal descriptors for {} files",
        files.len()
    );
}

#[gpui_kit::test]
fn dropped_batch_survives_disconnect_during_its_first_upload(cx: &mut TestAppContext) {
    let runtime = Builder::new_current_thread().enable_all().build().unwrap();
    let (server, _session, handle, view) = open(Behavior::DelayedFileOpen, &runtime, cx);
    let local = tempfile::tempdir().unwrap();
    let files = ["a.bin", "b.bin", "c.bin"].map(|name| {
        let path = local.path().join(name);
        std::fs::write(&path, name).unwrap();
        path
    });
    drop_files(handle, &files, cx);

    wait_for_upload_open(&server, &runtime, cx);

    show_tasks(&view, cx);
    handle
        .update(cx, |_, window, cx| {
            window.render_frame(cx);
            assert!(
                window
                    .find(("files-task", 1usize))
                    .label()
                    .unwrap()
                    .contains("Preparing")
            );
            assert!(
                window
                    .find(("files-task", 2usize))
                    .label()
                    .unwrap()
                    .contains("Queued")
            );
        })
        .unwrap();
    let original = cx.update(|cx| view.read(cx).backend.clone());
    let active = runtime.block_on(original.pending_uploads()).unwrap();
    assert_eq!(active.len(), 3);
    assert!(active.iter().all(|record| record.active));
    server.break_transport();
    runtime.block_on(async {
        tokio::time::timeout(DEADLINE, original.wait_closed())
            .await
            .unwrap()
    });
    cx.run_until_parked();
    let (_fresh_session, reconnected) = runtime.block_on(start(&server));
    let until = Instant::now() + DEADLINE;
    let pending = loop {
        cx.run_until_parked();
        let pending = runtime.block_on(reconnected.pending_uploads()).unwrap();
        if pending.iter().all(|record| !record.active) {
            break pending;
        }
        assert!(
            Instant::now() < until,
            "disconnected tab retained upload leases"
        );
    };
    let saved: Vec<_> = pending
        .into_iter()
        .map(|record| (record.local, record.directory))
        .collect();
    assert_eq!(saved, files.map(|path| (path, "/".to_string())));
    let (reopened, panel) = mount_panel(reconnected, cx);
    wait_for_directory("/", &panel, &runtime, cx);
    show_tasks(&panel, cx);
    let until = Instant::now() + DEADLINE;
    loop {
        cx.run_until_parked();
        if reopened
            .update(cx, |_, window, cx| {
                window.render_frame(cx);
                (0usize..3).all(|i| window.try_find(("files-task-resume", i)).is_some())
            })
            .unwrap()
        {
            break;
        }
        runtime.block_on(async { tokio::time::sleep(Duration::from_millis(2)).await });
        assert!(Instant::now() < until, "missing resumable task");
    }
    click(reopened, ("files-task-resume", 1usize), cx);
    wait_for_ui(&runtime, cx, |_| {
        server.allow_file_open.notify_waiters();
        server.files.lock().unwrap().contains_key("/b.bin")
    });
    wait_for_directory("/", &panel, &runtime, cx);
    assert_eq!(server.files.lock().unwrap()["/b.bin"], b"b.bin");
}

#[gpui_kit::test]
fn open_task_page_withdraws_resume_while_a_sibling_upload_owns_the_record(cx: &mut TestAppContext) {
    let runtime = Builder::new_current_thread().enable_all().build().unwrap();
    let (server, _session, handle, view) = open(Behavior::DelayedFileOpen, &runtime, cx);
    let local = tempfile::tempdir().unwrap();
    let path = local.path().join("shared.bin");
    std::fs::write(&path, b"shared").unwrap();
    let backend = cx.update(|cx| view.read(cx).backend.clone());
    drop(backend.reserve_upload(path.clone(), "/", None).unwrap());
    show_tasks(&view, cx);
    let resume_visible = |cx: &mut TestAppContext| {
        handle
            .update(cx, |_, window, cx| {
                window.render_frame(cx);
                window.try_find(("files-task-resume", 0usize)).is_some()
            })
            .unwrap()
    };
    let until = Instant::now() + DEADLINE;
    while !resume_visible(cx) {
        runtime.block_on(async { tokio::time::sleep(Duration::from_millis(2)).await });
        cx.run_until_parked();
        assert!(Instant::now() < until, "missing paused upload");
    }
    let (second, other_view) = mount_panel(backend, cx);
    wait_for_directory("/", &other_view, &runtime, cx);
    click(second, "files-upload", cx);
    cx.simulate_path_prompt_response(|_| Some(vec![path]));
    cx.run_until_parked();
    wait_for_upload_open(&server, &runtime, cx);

    let until = Instant::now() + DEADLINE;
    while resume_visible(cx) {
        cx.executor().advance_clock(Duration::from_secs(5));
        cx.run_until_parked();
        runtime.block_on(async { tokio::time::sleep(Duration::from_millis(2)).await });
        cx.run_until_parked();
        assert!(Instant::now() < until, "stale Resume remained visible");
    }
    server.allow_file_open.notify_one();
    wait_for_directory("/", &other_view, &runtime, cx);
}

#[gpui_kit::test]
fn file_drop_during_directory_refresh_uploads_when_the_listing_finishes(cx: &mut TestAppContext) {
    let runtime = Builder::new_current_thread().enable_all().build().unwrap();
    let (server, _session, handle, view) = open(Behavior::Normal, &runtime, cx);
    let local = tempfile::tempdir().unwrap();
    let file = local.path().join("during-refresh.txt");
    std::fs::write(&file, b"refresh").unwrap();
    click(handle, "files-refresh", cx);
    drop_files(handle, &[file], cx);
    assert!(cx.update(|cx| view.read(cx).busy_operation().is_some()));
    wait_for_directory("/", &view, &runtime, cx);
    assert_eq!(
        server.files.lock().unwrap()["/during-refresh.txt"],
        b"refresh"
    );
}

#[gpui_kit::test]
fn failed_drop_reservation_can_be_retried_without_losing_the_rest_of_the_batch(
    cx: &mut TestAppContext,
) {
    let runtime = Builder::new_current_thread().enable_all().build().unwrap();
    let (server, _session, handle, view) = open(Behavior::Normal, &runtime, cx);
    let disk = tempfile::tempdir().unwrap();
    let missing = disk.path().join("missing.bin");
    let valid = disk.path().join("valid.bin");
    std::fs::write(&valid, b"valid").unwrap();
    drop_files(handle, &[missing.clone(), valid], cx);
    wait_for_directory("/", &view, &runtime, cx);
    assert_eq!(server.files.lock().unwrap()["/valid.bin"], b"valid");
    show_tasks(&view, cx);
    handle
        .update(cx, |_, window, cx| {
            window.render_frame(cx);
            assert!(
                window
                    .find(("files-task", 0usize))
                    .label()
                    .unwrap()
                    .contains("Failed")
            );
        })
        .unwrap();
    std::fs::write(missing, b"recovered").unwrap();
    click(handle, ("files-task-resume", 0usize), cx);
    wait_for_directory("/", &view, &runtime, cx);
    assert_eq!(server.files.lock().unwrap()["/missing.bin"], b"recovered");
}

#[gpui_kit::test]
fn paused_upload_can_resume_from_a_reopened_transfer_page(cx: &mut TestAppContext) {
    let runtime = Builder::new_current_thread().enable_all().build().unwrap();
    let (server, session, handle, view) = open(Behavior::DelayedFileOpen, &runtime, cx);
    let local = tempfile::tempdir().unwrap();
    let source = local.path().join("resume.bin");
    let contents: Vec<u8> = (0..(2 * 1024 * 1024)).map(|n| (n % 251) as u8).collect();
    std::fs::write(&source, &contents).unwrap();
    click(handle, "files-upload", cx);
    cx.simulate_path_prompt_response(|_| Some(vec![source.clone()]));
    show_tasks(&view, cx);
    wait_for_upload_open(&server, &runtime, cx);

    handle
        .update(cx, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find(("files-task-pause", 0usize)).is_none());
            assert_eq!(
                window.find(("files-task-metrics", 0usize)).value(),
                Some("0 B / 2.0 MiB (0%)")
            );
        })
        .unwrap();
    server.allow_file_open.notify_one();
    let until = Instant::now() + DEADLINE;
    loop {
        runtime.block_on(async { tokio::time::sleep(Duration::from_millis(1)).await });
        cx.executor().advance_clock(Duration::from_millis(500));
        cx.run_until_parked();
        if handle
            .update(cx, |_, window, cx| {
                window.render_frame(cx);
                window
                    .find(("files-task-metrics", 0usize))
                    .value()
                    .is_some_and(|text| {
                        text.contains(" / 2.0 MiB")
                            && text.contains(" · Upload ")
                            && !text.starts_with("0 B")
                    })
            })
            .unwrap()
        {
            break;
        }
        assert!(Instant::now() < until, "upload did not report progress");
    }
    click(handle, ("files-task-pause", 0usize), cx);
    wait_for_directory("/", &view, &runtime, cx);
    assert!(cx.update(|cx| view.read(cx).status.contains("Upload paused")));
    drop(session);

    let (session, backend) = runtime.block_on(start(&server));
    let (reopened, fresh_view) = mount_panel(backend, cx);
    wait_for_directory("/", &fresh_view, &runtime, cx);
    show_tasks(&fresh_view, cx);
    let until = Instant::now() + DEADLINE;
    loop {
        cx.run_until_parked();
        if reopened
            .update(cx, |_, window, cx| {
                window.render_frame(cx);
                window.try_find(("files-task-resume", 0usize)).is_some()
            })
            .unwrap()
        {
            break;
        }
        assert!(Instant::now() < until, "missing saved upload");
        runtime.block_on(async { tokio::time::sleep(Duration::from_millis(2)).await });
    }
    let saved_metrics = reopened
        .update(cx, |_, window, _| {
            let metrics = window
                .find(("files-task-metrics", 0usize))
                .value()
                .unwrap()
                .to_owned();
            assert!(
                metrics.contains(" / 2.0 MiB") && !metrics.starts_with("0 B"),
                "{metrics}"
            );
            metrics
        })
        .unwrap();
    click(reopened, ("files-task-more", 0usize), cx);
    click(reopened, ("files-task-discard", 0usize), cx);
    assert_eq!(
        cx.pending_prompt(),
        Some((
            tr_args("files-discard-confirm", &[("name", "resume.bin")]),
            tr("files-discard-detail"),
        ))
    );
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();
    click(reopened, ("files-task-resume", 0usize), cx);
    wait_for_upload_open(&server, &runtime, cx);
    reopened
        .update(cx, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(
                window.find(("files-task-metrics", 0usize)).value(),
                Some(saved_metrics.as_str())
            );
        })
        .unwrap();
    server.allow_file_open.notify_one();
    wait_for_directory("/", &fresh_view, &runtime, cx);
    assert_eq!(&server.files.lock().unwrap()["/resume.bin"], &contents);
    reopened
        .update(cx, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(
                window.find(("files-task-metrics", 0usize)).value(),
                Some("2.0 MiB / 2.0 MiB (100%)")
            );
            assert!(window.try_find(("files-task-resume", 0usize)).is_none());
        })
        .unwrap();
    drop(session);
}

#[gpui_kit::test]
fn retrying_a_failed_download_reuses_only_the_selected_row(cx: &mut TestAppContext) {
    let runtime = Builder::new_current_thread().enable_all().build().unwrap();
    let (server, _session, handle, view) = open(Behavior::Normal, &runtime, cx);
    let disk = tempfile::tempdir().unwrap();
    cx.update(|cx| crate::settings::set_test_download_directory(disk.path(), cx));
    click(handle, "/hello.bin", cx);
    // The file disappears after listing, before the server can open it.
    let bytes = server.files.lock().unwrap().remove("/hello.bin").unwrap();
    for _ in 0..2 {
        click(handle, "files-download", cx);
        wait_for_directory("/", &view, &runtime, cx);
    }
    show_tasks(&view, cx);
    let wait_for_failure = |cx: &mut TestAppContext| {
        wait_for_ui(&runtime, cx, |cx| {
            handle
                .update(cx, |_, window, cx| {
                    window.render_frame(cx);
                    window
                        .try_find(("files-task-download-again", 0usize))
                        .is_some()
                        && window.try_find(("files-task-more", 0usize)).is_some()
                })
                .unwrap()
        });
    };
    wait_for_failure(cx);
    click(handle, ("files-task-download-again", 0usize), cx);
    wait_for_directory("/", &view, &runtime, cx);
    wait_for_failure(cx);
    handle
        .update(cx, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find(("files-task", 2usize)).is_none());
        })
        .unwrap();

    server
        .files
        .lock()
        .unwrap()
        .insert("/hello.bin".into(), bytes.clone());
    click(handle, ("files-task-download-again", 0usize), cx);
    wait_for_directory("/", &view, &runtime, cx);
    handle
        .update(cx, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(
                window.find(("files-task", 0usize)).label(),
                Some("Download · hello.bin · Completed")
            );
            assert_eq!(
                window.find(("files-task", 1usize)).label(),
                Some("Download · hello.bin · Failed")
            );
            assert!(window.try_find(("files-task", 2usize)).is_none());
        })
        .unwrap();
    assert_eq!(std::fs::read(disk.path().join("hello.bin")).unwrap(), bytes);
}

#[gpui_kit::test]
fn a_failed_download_can_be_removed_offline_without_deleting_files(cx: &mut TestAppContext) {
    let runtime = Builder::new_current_thread().enable_all().build().unwrap();
    let (server, _session, handle, view) = open(Behavior::Normal, &runtime, cx);
    let disk = tempfile::tempdir().unwrap();
    let existing = disk.path().join("hello.bin");
    std::fs::write(&existing, b"local copy").unwrap();
    cx.update(|cx| crate::settings::set_test_download_directory(disk.path(), cx));
    click(handle, "/hello.bin", cx);
    server.files.lock().unwrap().remove("/hello.bin");
    click(handle, "files-download", cx);
    wait_for_directory("/", &view, &runtime, cx);
    show_tasks(&view, cx);
    wait_for_ui(&runtime, cx, |cx| {
        handle
            .update(cx, |_, window, cx| {
                window.render_frame(cx);
                window.try_find(("files-task-more", 0usize)).is_some()
            })
            .unwrap()
    });
    server.break_transport();
    wait_for_ui(&runtime, cx, |cx| {
        cx.update(|cx| !view.read(cx).connected())
    });
    click(handle, ("files-task-more", 0usize), cx);
    click(handle, ("files-task-remove", 0usize), cx);
    handle
        .update(cx, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find(("files-task", 0usize)).is_none());
        })
        .unwrap();
    assert_eq!(std::fs::read(existing).unwrap(), b"local copy");
}

#[gpui_kit::test]
fn concurrent_toolbar_downloads_pause_and_resume_independently(cx: &mut TestAppContext) {
    let runtime = Builder::new_current_thread().enable_all().build().unwrap();
    let (server, _session, handle, view) = open(Behavior::SlowRead, &runtime, cx);
    let first = vec![1; 256 * 1024];
    let second = vec![2; 256 * 1024];
    {
        let mut files = server.files.lock().unwrap();
        files.insert("/hello.bin".into(), first.clone());
        files.insert("/empty".into(), second.clone());
    }
    let disk = tempfile::tempdir().unwrap();
    cx.update(|cx| crate::settings::set_test_download_directory(disk.path(), cx));
    click(handle, "/hello.bin", cx);
    click(handle, "files-download", cx);
    wait_for_ui(&runtime, cx, |cx| {
        cx.update(|cx| view.read(cx).transfers.active_download().is_some())
    });
    click(handle, "/empty", cx);
    click(handle, "files-download", cx);
    show_tasks(&view, cx);
    wait_for_ui(&runtime, cx, |cx| {
        handle
            .update(cx, |_, window, cx| {
                window.render_frame(cx);
                window.try_find(("files-task-pause", 0usize)).is_some()
                    && window.try_find(("files-task-pause", 1usize)).is_some()
            })
            .unwrap()
    });
    click(handle, ("files-task-pause", 1usize), cx);
    wait_for_directory("/", &view, &runtime, cx);
    assert_eq!(std::fs::read(disk.path().join("hello.bin")).unwrap(), first);
    assert!(!disk.path().join("empty").exists());
    click(handle, ("files-task-resume", 1usize), cx);
    wait_for_directory("/", &view, &runtime, cx);
    assert_eq!(std::fs::read(disk.path().join("empty")).unwrap(), second);
}

#[gpui_kit::test]
fn paused_download_restores_on_a_new_connection_and_resumes_into_its_original_directory(
    cx: &mut TestAppContext,
) {
    let runtime = Builder::new_current_thread().enable_all().build().unwrap();
    let (server, session, handle, view) = open(Behavior::SlowRead, &runtime, cx);
    let expected: Vec<u8> = (0..256 * 1024).map(|n| (n % 251) as u8).collect();
    server
        .files
        .lock()
        .unwrap()
        .insert("/hello.bin".into(), expected.clone());
    let disk = tempfile::tempdir().unwrap();
    cx.update(|cx| crate::settings::set_test_download_directory(disk.path(), cx));
    click(handle, "/hello.bin", cx);
    click(handle, "files-download", cx);
    show_tasks(&view, cx);
    wait_for_ui(&runtime, cx, |cx| {
        handle
            .update(cx, |_, window, cx| {
                window.render_frame(cx);
                window
                    .try_find(("files-task-metrics", 0usize))
                    .is_some_and(|el| {
                        el.value()
                            .is_some_and(|s| s.contains("/ 256.0 KiB") && !s.starts_with("0 B"))
                    })
            })
            .unwrap()
    });
    click(handle, ("files-task-pause", 0usize), cx);
    wait_for_directory("/", &view, &runtime, cx);
    assert!(!disk.path().join("hello.bin").exists());
    cx.update(|cx| view.update(cx, |view, _| view.cancel_pending()));
    drop(session);

    let (_session, backend) = runtime.block_on(start(&server));
    let (reopened, new_view) = mount_panel(backend, cx);
    wait_for_directory("/", &new_view, &runtime, cx);
    // Re-selecting the remote file also discovers the saved job before the task page is opened.
    click(reopened, "/hello.bin", cx);
    click(reopened, "files-download", cx);
    wait_for_ui(&runtime, cx, |cx| cx.pending_prompt().is_some());
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();
    let different = tempfile::tempdir().unwrap();
    cx.update(|cx| crate::settings::set_test_download_directory(different.path(), cx));
    show_tasks(&new_view, cx);
    wait_for_ui(&runtime, cx, |cx| {
        reopened
            .update(cx, |_, window, cx| {
                window.render_frame(cx);
                window.try_find(("files-task-more", 0usize)).is_some()
            })
            .unwrap()
    });
    click(reopened, ("files-task-more", 0usize), cx);
    click(reopened, ("files-task-resume-strict", 0usize), cx);
    wait_for_directory("/", &new_view, &runtime, cx);
    assert_eq!(
        std::fs::read(disk.path().join("hello.bin")).unwrap(),
        expected
    );
    assert_eq!(std::fs::read_dir(different.path()).unwrap().count(), 0);
}

#[cfg(unix)]
#[gpui_kit::test]
fn a_toolbar_download_can_save_another_copy_then_resume_the_original_through_a_directory_alias(
    cx: &mut TestAppContext,
) {
    use crate::files_backend::DownloadAttempt;
    use std::os::unix::fs::symlink;
    use uuid::Uuid;

    let runtime = Builder::new_current_thread().enable_all().build().unwrap();
    let (server, _session, handle, view) = open(Behavior::Normal, &runtime, cx);
    let bytes = b"remote filename is reserved on Windows";
    server
        .files
        .lock()
        .unwrap()
        .insert("/CON".into(), bytes.to_vec());
    click(handle, "files-refresh", cx);
    wait_for_directory("/", &view, &runtime, cx);
    let disk = tempfile::tempdir().unwrap();
    let folder = disk.path().join("Downloads");
    let alias = disk.path().join("alias");
    std::fs::create_dir(&folder).unwrap();
    symlink(&folder, &alias).unwrap();
    let backend = cx.update(|cx| view.read(cx).backend.clone());
    let id = Uuid::new_v4();
    let (_pause, paused) = tokio::sync::watch::channel(true);
    assert!(
        runtime
            .block_on(backend.run_download(
                DownloadAttempt::New(id),
                "/CON".into(),
                "CON".into(),
                alias,
                |_, _| {},
                paused,
            ))
            .unwrap()
            .is_none()
    );

    cx.update(|cx| crate::settings::set_test_download_directory(&folder, cx));
    click(handle, "/CON", cx);
    click(handle, "files-download", cx);
    wait_for_ui(&runtime, cx, |cx| cx.pending_prompt().is_some());
    cx.simulate_prompt_answer("Save another copy");
    wait_for_directory("/", &view, &runtime, cx);
    assert_eq!(std::fs::read(folder.join("download")).unwrap(), bytes);
    let jobs = runtime.block_on(backend.pending_downloads()).unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].id, id);
    click(handle, "files-download", cx);
    wait_for_ui(&runtime, cx, |cx| cx.pending_prompt().is_some());
    cx.simulate_prompt_answer("Resume");
    wait_for_directory("/", &view, &runtime, cx);
    assert_eq!(std::fs::read(folder.join("download (1)")).unwrap(), bytes);
    assert!(
        runtime
            .block_on(backend.pending_downloads())
            .unwrap()
            .is_empty()
    );
}

#[gpui_kit::test]
fn downloading_again_after_a_source_change_keeps_the_failed_job_until_discarded(
    cx: &mut TestAppContext,
) {
    use crate::files_backend::DownloadAttempt;
    use uuid::Uuid;

    let runtime = Builder::new_current_thread().enable_all().build().unwrap();
    let (server, _session, handle, view) = open(Behavior::Normal, &runtime, cx);
    let disk = tempfile::tempdir().unwrap();
    let backend = cx.update(|cx| view.read(cx).backend.clone());
    let id = Uuid::new_v4();
    let (pause, paused) = tokio::sync::watch::channel(false);
    server
        .files
        .lock()
        .unwrap()
        .insert("/hello.bin".into(), vec![13; 128 * 1024]);
    let stopped = runtime
        .block_on(backend.run_download(
            DownloadAttempt::New(id),
            "/hello.bin".into(),
            "hello.bin".into(),
            disk.path().to_owned(),
            move |done, _| {
                if done > 0 {
                    pause.send_replace(true);
                }
            },
            paused,
        ))
        .unwrap();
    assert!(stopped.is_none());
    let replacement = b"replacement file";
    server
        .files
        .lock()
        .unwrap()
        .insert("/hello.bin".into(), replacement.to_vec());
    show_tasks(&view, cx);
    wait_for_ui(&runtime, cx, |cx| {
        handle
            .update(cx, |_, window, cx| {
                window.render_frame(cx);
                window.try_find(("files-task-resume", 0usize)).is_some()
            })
            .unwrap()
    });
    click(handle, ("files-task-resume", 0usize), cx);
    wait_for_directory("/", &view, &runtime, cx);
    assert!(!disk.path().join("hello.bin").exists());
    click(handle, ("files-task-download-again", 0usize), cx);
    wait_for_directory("/", &view, &runtime, cx);
    assert!(!disk.path().join("hello.bin").exists());
    handle
        .update(cx, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find(("files-task", 1usize)).is_none());
            assert!(window.try_find(("files-task-remove", 0usize)).is_none());
        })
        .unwrap();
    click(handle, ("files-task-more", 0usize), cx);
    click(handle, ("files-task-download-copy", 0usize), cx);
    wait_for_directory("/", &view, &runtime, cx);
    assert_eq!(
        std::fs::read(disk.path().join("hello.bin")).unwrap(),
        replacement
    );
    let pending = runtime.block_on(backend.pending_downloads()).unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].id, id);
    click(handle, ("files-task-more", 0usize), cx);
    click(handle, ("files-task-discard", 0usize), cx);
    cx.simulate_prompt_answer("Discard download");
    wait_for_directory("/", &view, &runtime, cx);
    assert!(
        runtime
            .block_on(backend.pending_downloads())
            .unwrap()
            .is_empty()
    );
    assert_eq!(std::fs::read_dir(disk.path()).unwrap().count(), 1);
    assert_eq!(
        std::fs::read(disk.path().join("hello.bin")).unwrap(),
        replacement
    );
}

#[gpui_kit::test]
fn transport_loss_allows_an_acknowledged_transfers_local_publication_to_finish(
    cx: &mut TestAppContext,
) {
    let runtime = Builder::new_current_thread().enable_all().build().unwrap();
    let (server, _session, _handle, view) = open(Behavior::Normal, &runtime, cx);
    let disk = tempfile::tempdir().unwrap();
    let part = disk.path().join("part");
    let saved = disk.path().join("saved.bin");
    std::fs::write(&part, b"acknowledged bytes").unwrap();
    let (release, gate) = tokio::sync::oneshot::channel();
    let destination = saved.clone();
    let publication = runtime.spawn(async move {
        gate.await.unwrap();
        std::fs::rename(part, destination).map_err(|e| e.to_string())
    });
    cx.update(|cx| {
        view.update(cx, |view, _| {
            let (pause, _) = tokio::sync::watch::channel(false);
            view.transfers
                .track_download(uuid::Uuid::new_v4(), pause, publication.abort_handle());
        })
    });
    server.break_transport();
    wait_for_ui(&runtime, cx, |cx| {
        cx.update(|cx| view.read(cx).status == tr("files-disconnected"))
    });
    assert!(
        release.send(()).is_ok(),
        "disconnect aborted local publication"
    );
    wait_for_ui(&runtime, cx, |_| saved.exists());
    assert_eq!(std::fs::read(saved).unwrap(), b"acknowledged bytes");
}

fn wait_for_ui(
    runtime: &Runtime,
    cx: &mut TestAppContext,
    mut predicate: impl FnMut(&mut TestAppContext) -> bool,
) {
    let until = Instant::now() + DEADLINE;
    loop {
        cx.run_until_parked();
        if predicate(cx) {
            return;
        }
        assert!(
            Instant::now() < until,
            "transfer UI did not reach the expected state"
        );
        runtime.block_on(async { tokio::time::sleep(Duration::from_millis(2)).await });
    }
}

#[gpui_kit::test]
fn removing_a_running_upload_also_removes_its_recovery_record(cx: &mut TestAppContext) {
    let runtime = Builder::new_current_thread().enable_all().build().unwrap();
    let (server, _session, handle, view) = open(Behavior::DelayedFileOpen, &runtime, cx);
    let disk = tempfile::tempdir().unwrap();
    let source = disk.path().join("remove.bin");
    std::fs::write(&source, b"keep source").unwrap();
    click(handle, "files-upload", cx);
    cx.simulate_path_prompt_response(|_| Some(vec![source.clone()]));
    show_tasks(&view, cx);
    wait_for_upload_open(&server, &runtime, cx);
    click(handle, ("files-task-more", 0usize), cx);
    click(handle, ("files-task-remove", 0usize), cx);
    wait_for_directory("/", &view, &runtime, cx);
    assert!(cx.update(|cx| view.read(cx).status.contains("Upload task removed")));
    let backend = cx.update(|cx| view.read(cx).backend.clone());
    assert!(
        runtime
            .block_on(backend.pending_uploads())
            .unwrap()
            .is_empty()
    );
    assert!(!server.files.lock().unwrap().contains_key("/remove.bin"));
    assert_eq!(std::fs::read(source).unwrap(), b"keep source");
}

#[gpui_kit::test]
fn completed_upload_and_download_records_can_be_removed_offline_without_deleting_files(
    cx: &mut TestAppContext,
) {
    let runtime = Builder::new_current_thread().enable_all().build().unwrap();
    let (server, _session, handle, view) = open(Behavior::Normal, &runtime, cx);
    let local = tempfile::tempdir().unwrap();
    let source = local.path().join("sample.txt");
    std::fs::write(&source, b"keep both copies").unwrap();
    click(handle, "files-upload", cx);
    cx.simulate_path_prompt_response(|_| Some(vec![source.clone()]));
    wait_for_directory("/", &view, &runtime, cx);
    let downloads = tempfile::tempdir().unwrap();
    cx.update(|cx| crate::settings::set_test_download_directory(downloads.path(), cx));
    click(handle, "/sample.txt", cx);
    click(handle, "files-download", cx);
    wait_for_directory("/", &view, &runtime, cx);
    show_tasks(&view, cx);
    server.break_transport();
    wait_for_ui(&runtime, cx, |cx| {
        cx.update(|cx| !view.read(cx).connected())
    });
    click(handle, ("files-task-more", 0usize), cx);
    click(handle, ("files-task-remove", 0usize), cx);
    handle
        .update(cx, |_, window, cx| {
            window.render_frame(cx);
            assert!(
                window
                    .find_by_label("Download · sample.txt · Completed")
                    .visible()
            );
            assert!(window.try_find(("files-task", 1usize)).is_none());
        })
        .unwrap();
    click(handle, "files-task-completed", cx);
    click(handle, "clear-completed", cx);
    click(handle, "transfers-all", cx);
    handle
        .update(cx, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find(("files-task", 0usize)).is_none());
        })
        .unwrap();
    assert_eq!(std::fs::read(source).unwrap(), b"keep both copies");
    assert_eq!(
        std::fs::read(downloads.path().join("sample.txt")).unwrap(),
        b"keep both copies"
    );
    assert_eq!(
        server.files.lock().unwrap()["/sample.txt"],
        b"keep both copies"
    );
}

#[gpui_kit::test]
fn reconnect_resumes_only_interrupted_downloads(cx: &mut TestAppContext) {
    let runtime = Builder::new_current_thread().enable_all().build().unwrap();
    let (server, _session, handle, view) = open(Behavior::SilentRead, &runtime, cx);
    let disk = tempfile::tempdir().unwrap();
    cx.update(|cx| crate::settings::set_test_download_directory(disk.path(), cx));
    click(handle, "/hello.bin", cx);
    click(handle, "files-download", cx);
    wait_for_transfer_signal(&server.read_started, &runtime, cx);
    show_tasks(&view, cx);
    click(handle, ("files-task-pause", 0usize), cx);
    wait_for_directory("/", &view, &runtime, cx);
    cx.update(|cx| view.update(cx, |this, cx| this.set_tasks_visible(false, cx)));
    click(handle, "/hello.bin", cx);
    click(handle, "files-download", cx);
    wait_for_ui(&runtime, cx, |cx| cx.pending_prompt().is_some());
    cx.simulate_prompt_answer(&tr("files-download-new-copy"));
    wait_for_transfer_signal(&server.read_started, &runtime, cx);
    server.break_transport();
    wait_for_ui(&runtime, cx, |cx| {
        cx.update(|cx| {
            let panel = view.read(cx);
            !panel.connected() && panel.active_transfers() == 0
        })
    });
    let (_session, backend) = runtime.block_on(start(&server));
    handle
        .update(cx, |_, window, cx| {
            view.update(cx, |panel, cx| panel.reconnect(backend, window, cx))
        })
        .unwrap();
    wait_for_transfer_signal(&server.read_started, &runtime, cx);
    show_tasks(&view, cx);
    handle
        .update(cx, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.find(("files-task-resume", 0usize)).visible());
            assert!(window.find(("files-task-pause", 1usize)).visible());
        })
        .unwrap();
}
