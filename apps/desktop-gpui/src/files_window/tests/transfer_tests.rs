use super::*;

fn show_tasks(view: &Entity<FilesWindow>, cx: &mut TestAppContext) {
    cx.update(|cx| view.update(cx, |view, cx| view.set_tasks_visible(true, cx)));
    cx.run_until_parked();
}

#[gpui_kit::test]
fn file_drop_during_directory_refresh_uploads_when_the_listing_finishes(cx: &mut TestAppContext) {
    use gpui_kit::{ExternalPaths, FileDropEvent, PlatformInput};
    let runtime = Builder::new_current_thread().enable_all().build().unwrap();
    let (server, _session, handle, view) = open(Behavior::Normal, &runtime, cx);
    let local = tempfile::tempdir().unwrap();
    let file = local.path().join("during-refresh.txt");
    std::fs::write(&file, b"refresh").unwrap();
    click(handle, "files-refresh", cx);
    handle
        .update(cx, |_, window, cx| {
            window.render_frame(cx);
            let position = window.find("files-list-surface").bounds().center();
            for event in [
                FileDropEvent::Entered {
                    position,
                    paths: ExternalPaths([file].into_iter().collect()),
                },
                FileDropEvent::Submit { position },
            ] {
                window.dispatch_event(PlatformInput::FileDrop(event), cx);
            }
        })
        .unwrap();
    assert!(cx.update(|cx| view.read(cx).busy_operation().is_some()));
    wait_for_directory("/", &view, &runtime, cx);
    assert_eq!(
        server.files.lock().unwrap()["/during-refresh.txt"],
        b"refresh"
    );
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
    runtime.block_on(async {
        tokio::time::timeout(DEADLINE, server.file_open_started.notified())
            .await
            .unwrap();
    });

    handle
        .update(cx, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find(("files-task-pause", 0usize)).is_none());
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
                let metrics = window
                    .find(("files-task-metrics", 0usize))
                    .label()
                    .unwrap()
                    .to_owned();
                metrics.contains(" / 2.0 MiB") && !metrics.starts_with("0 B")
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
    reopened
        .update(cx, |_, window, _| {
            let metrics = window
                .find(("files-task-metrics", 0usize))
                .label()
                .unwrap()
                .to_owned();
            assert!(
                metrics.contains(" / 2.0 MiB") && !metrics.starts_with("0 B"),
                "{metrics}"
            );
        })
        .unwrap();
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
    runtime.block_on(async {
        tokio::time::timeout(DEADLINE, server.file_open_started.notified())
            .await
            .unwrap();
    });
    server.allow_file_open.notify_one();
    wait_for_directory("/", &fresh_view, &runtime, cx);
    assert_eq!(&server.files.lock().unwrap()["/resume.bin"], &contents);
    reopened
        .update(cx, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(
                window.find(("files-task-metrics", 0usize)).label(),
                Some("2.0 MiB / 2.0 MiB (100%)")
            );
            assert!(window.try_find(("files-task-resume", 0usize)).is_none());
        })
        .unwrap();
    drop(session);
}

#[gpui_kit::test]
fn download_resumes_in_the_same_task_and_publishes_the_complete_file(cx: &mut TestAppContext) {
    let runtime = Builder::new_current_thread().enable_all().build().unwrap();
    let (server, _session, handle, view) = open(Behavior::DelayedFileOpen, &runtime, cx);
    let expected: Vec<u8> = (0..512 * 1024).map(|n| (n % 251) as u8).collect();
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
    runtime.block_on(async {
        tokio::time::timeout(DEADLINE, server.file_open_started.notified())
            .await
            .unwrap();
    });
    click(handle, ("files-task-pause", 0usize), cx);
    server.allow_file_open.notify_one();
    runtime.block_on(async { tokio::time::sleep(Duration::from_millis(50)).await });
    let part = std::fs::read_dir(disk.path())
        .unwrap()
        .next()
        .unwrap()
        .unwrap();
    assert_eq!(part.metadata().unwrap().len(), 0);
    assert!(!disk.path().join("hello.bin").exists());
    click(handle, ("files-task-resume", 0usize), cx);
    wait_for_directory("/", &view, &runtime, cx);
    assert_eq!(
        std::fs::read(disk.path().join("hello.bin")).unwrap(),
        expected
    );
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
    runtime.block_on(async {
        tokio::time::timeout(DEADLINE, server.file_open_started.notified())
            .await
            .unwrap();
    });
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
