use super::*;

#[gpui_kit::test]
fn spinner_follows_directory_requests_without_hiding_loaded_rows(cx: &mut TestAppContext) {
    use gpui_kit::test::TestQueryExt;
    let runtime = Builder::new_current_thread().enable_all().build().unwrap();
    let server = runtime.block_on(TestServer::start(Behavior::Nested));
    let (_session, backend) = runtime.block_on(start(&server));
    let (handle, view) = mount_panel(backend, cx);
    cx.update(|cx| cx.set_reduce_motion(true));
    let check = |busy: bool, empty: bool, visible_file: Option<&str>, cx: &mut TestAppContext| {
        cx.run_until_parked();
        handle
            .update(cx, |_, window, cx| {
                window.render_frame(cx);
                let progress = window.try_find("files-directory-progress");
                assert_eq!(progress.is_some(), busy);
                if let Some(progress) = progress {
                    assert_eq!(progress.role(), Some(gpui_kit::Role::Status));
                    assert_eq!(
                        progress.label(),
                        Some(tr("files-loading-directory").as_str())
                    );
                }
                assert_eq!(window.try_find("files-empty-row").is_some(), empty);
                if let Some(name) = visible_file {
                    assert!(window.find_by_label(name).visible());
                }
            })
            .unwrap();
    };

    // The SSH task only advances when this single-threaded runtime is polled.
    check(true, false, None, cx);
    wait_for_directory("/", &view, &runtime, cx);
    check(false, false, Some("File hello.bin"), cx);

    server.files.lock().unwrap().remove("/nested/inside.bin");
    handle
        .update(cx, |_, window, cx| {
            view.update(cx, |v, cx| v.list("/nested".into(), None, window, cx));
        })
        .unwrap();
    check(true, false, Some("File hello.bin"), cx);
    wait_for_directory("/nested", &view, &runtime, cx);
    check(false, true, None, cx);

    handle
        .update(cx, |_, window, cx| {
            view.update(cx, |v, cx| v.list("/missing".into(), None, window, cx));
        })
        .unwrap();
    check(true, false, None, cx);
    wait_for_directory("/nested", &view, &runtime, cx);
    check(false, true, None, cx);
    handle
        .update(cx, |_, window, cx| {
            window.render_frame(cx);
            assert!(
                window
                    .find("files-status")
                    .label()
                    .unwrap()
                    .contains("Could not load")
            );
        })
        .unwrap();
}

#[gpui_kit::test]
fn initial_directory_failure_can_be_retried_in_the_same_file_tab(cx: &mut TestAppContext) {
    let runtime = Builder::new_current_thread().enable_all().build().unwrap();
    let disk = tempfile::tempdir().unwrap();
    let home = disk.path().join("remote-home");
    std::fs::create_dir(&home).unwrap();
    let server = runtime.block_on(TestServer::start_filesystem(&home));
    std::fs::remove_dir(&home).unwrap();

    // The SFTP subsystem still succeeds while the user's home directory is missing.
    let (_manager, backend) = runtime.block_on(start(&server));
    let (handle, view) = mount_panel(backend, cx);
    let until = Instant::now() + DEADLINE;
    loop {
        cx.run_until_parked();
        if cx.update(|cx| view.read(cx).status.contains("Could not load")) {
            break;
        }
        assert!(Instant::now() < until, "initial directory error missing");
        runtime.block_on(async { tokio::time::sleep(Duration::from_millis(2)).await });
    }
    std::fs::create_dir(&home).unwrap();
    std::fs::write(home.join("restored.txt"), []).unwrap();
    cx.executor().advance_clock(Duration::from_millis(400));
    cx.run_until_parked();
    click(handle, "retry-listing", cx);
    wait_for_directory("/", &view, &runtime, cx);
    assert!(cx.update(|cx| {
        view.read(cx)
            .entries
            .iter()
            .any(|entry| entry.name == "restored.txt")
    }));
}
