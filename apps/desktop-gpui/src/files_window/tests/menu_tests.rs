use super::*;
use gpui_kit::test::TestQueryExt;
use std::fs;

fn row(handle: AnyWindowHandle, label: &str, cx: &mut TestAppContext) -> ElementId {
    handle
        .update(cx, |_, window, cx| {
            window.render_frame(cx);
            window.find_by_label(label).path().last().unwrap().clone()
        })
        .unwrap()
}

fn right_click(handle: AnyWindowHandle, id: impl Into<ElementId>, cx: &mut TestAppContext) {
    handle
        .update(cx, |_, window, cx| window.right_click(id, cx))
        .unwrap();
    cx.run_until_parked();
}

fn click_item(handle: AnyWindowHandle, label: &str, cx: &mut TestAppContext) {
    handle
        .update(cx, |_, window, cx| {
            window.render_frame(cx);
            let mut menu = window.within("popup-menu");
            let item = menu.find_by_label(label);
            menu.click(item.path().last().unwrap().clone(), cx);
        })
        .unwrap();
    cx.run_until_parked();
}

fn submit_name(handle: AnyWindowHandle, name: &str, cx: &mut TestAppContext) {
    handle
        .update(cx, |_, window, cx| {
            // The dialog focuses the name and selects its initial value.
            window.input(name, cx);
            window.click("file-action-ok", cx);
        })
        .unwrap();
    cx.run_until_parked();
}

fn press(handle: AnyWindowHandle, key: &str, cx: &mut TestAppContext) {
    handle
        .update(cx, |_, window, cx| window.press(key, cx))
        .unwrap();
    cx.run_until_parked();
}

fn check_menu_hints(
    handle: AnyWindowHandle,
    refresh: &str,
    rename: &str,
    delete: &str,
    cx: &mut TestAppContext,
) {
    use gpui_kit::{Keystroke, Role, base::test_support::texts, component::kbd::Kbd};

    handle
        .update(cx, |_, window, cx| {
            window.render_frame(cx);
            let painted = texts(window);
            let menu = window.within("popup-menu");
            for (label, key) in [
                ("Refresh", refresh),
                ("New folder…", "secondary-shift-n"),
                ("Copy", "secondary-c"),
                ("Cut", "secondary-x"),
                ("Paste", "secondary-v"),
                ("Rename…", rename),
                ("Delete…", delete),
            ] {
                let item = menu.find_by_label(label);
                let hint =
                    Kbd::format(&Keystroke::parse_with_os(key, cx.platform_info().os).unwrap());
                assert!(
                    painted.iter().any(|text| text.visible()
                        && text.text() == hint
                        && text.path().starts_with(item.path())),
                    "{label} should display {hint}"
                );
            }

            let items = menu.find_all_by_role(Role::MenuItem);
            let groups: Vec<Vec<_>> = items
                .split(|item| item.label().is_none())
                .map(|group| group.iter().filter_map(|item| item.label()).collect())
                .collect();
            assert_eq!(
                groups,
                [
                    vec!["Refresh", "New folder…"],
                    vec!["Copy", "Cut", "Paste"],
                    vec!["Rename…", "Delete…"],
                ]
            );
        })
        .unwrap();
}

fn exercise_file_shortcuts(
    os: gpui_kit::OperatingSystem,
    refresh: &str,
    rename: &str,
    delete: &str,
    cx: &mut TestAppContext,
) {
    use gpui_kit::{OperatingSystem, PlatformInfo, PlatformTarget};

    cx.set_platform_info(PlatformInfo {
        os,
        target: PlatformTarget::Native,
    });
    let runtime = Builder::new_current_thread().enable_all().build().unwrap();
    let disk = tempfile::tempdir().unwrap();
    let root = disk.path();
    fs::write(root.join("source.bin"), b"contents").unwrap();
    let server = runtime.block_on(TestServer::start_filesystem(root));
    let (_server, _session, handle, view) = open_server(server, &runtime, cx);

    right_click(handle, row(handle, "File source.bin", cx), cx);
    check_menu_hints(handle, refresh, rename, delete, cx);
    press(handle, "escape", cx);
    click(handle, row(handle, "File source.bin", cx), cx);
    press(handle, "secondary-shift-n", cx);
    submit_name(handle, "target", cx);
    wait_for_directory("/", &view, &runtime, cx);
    assert!(root.join("target").is_dir());

    click(handle, row(handle, "File source.bin", cx), cx);
    press(handle, "secondary-c", cx);
    press(handle, "up", cx);
    let open_key = if os == OperatingSystem::Mac {
        "cmd-down"
    } else {
        "enter"
    };
    press(handle, open_key, cx);
    wait_for_directory("/target", &view, &runtime, cx);
    press(handle, "secondary-v", cx);
    wait_for_directory("/target", &view, &runtime, cx);
    assert_eq!(
        fs::read(root.join("target/source.bin")).unwrap(),
        b"contents"
    );
    assert_eq!(fs::read(root.join("source.bin")).unwrap(), b"contents");

    click(handle, row(handle, "File source.bin", cx), cx);
    press(handle, rename, cx);
    handle
        .update(cx, |_, window, cx| {
            window.input("renamed.bin", cx);
            window.press("enter", cx);
        })
        .unwrap();
    wait_for_directory("/target", &view, &runtime, cx);
    assert!(
        root.join("target/renamed.bin").is_file(),
        "Return submits the name"
    );
    let mac = os == OperatingSystem::Mac;
    click(handle, row(handle, "File renamed.bin", cx), cx);
    press(handle, if mac { "cmd-c" } else { "ctrl-x" }, cx);
    press(handle, "up", cx);
    press(handle, open_key, cx);
    wait_for_directory("/", &view, &runtime, cx);
    press(handle, if mac { "alt-cmd-v" } else { "ctrl-v" }, cx);
    wait_for_directory("/", &view, &runtime, cx);
    assert_eq!(fs::read(root.join("renamed.bin")).unwrap(), b"contents");
    assert!(!root.join("target/renamed.bin").exists());

    double_click(handle, row(handle, "Folder target", cx), cx);
    wait_for_directory("/target", &view, &runtime, cx);
    click(handle, "files-parent-row", cx);
    press(handle, delete, cx);
    assert!(!cx.has_pending_prompt());
    fs::write(root.join("target/new.txt"), b"new").unwrap();
    press(handle, refresh, cx);
    wait_for_directory("/target", &view, &runtime, cx);
    click(handle, row(handle, "File new.txt", cx), cx);
    press(handle, delete, cx);
    assert!(cx.pending_prompt().unwrap().0.contains("new.txt"));
    cx.simulate_prompt_answer("Cancel");
    wait_for_directory("/target", &view, &runtime, cx);
    assert_eq!(fs::read(root.join("target/new.txt")).unwrap(), b"new");
}

#[gpui_kit::test]
fn refresh_preserves_row_identity_and_selection_until_the_remote_path_disappears(
    cx: &mut TestAppContext,
) {
    let runtime = Builder::new_current_thread().enable_all().build().unwrap();
    let (server, _session, handle, view) = open(Behavior::Nested, &runtime, cx);
    let original = row(handle, "File hello.bin", cx);
    click(handle, original.clone(), cx);
    server.files.lock().unwrap().insert("/a.txt".into(), vec![]);
    click(handle, "files-refresh", cx);
    wait_for_directory("/", &view, &runtime, cx);
    assert_eq!(row(handle, "File hello.bin", cx), original);
    handle
        .update(cx, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(window.find(original).selected(), Some(true));
            assert_eq!(view.read(cx).selected_file().unwrap().path, "/hello.bin");
        })
        .unwrap();
    server.files.lock().unwrap().remove("/hello.bin");
    click(handle, "files-refresh", cx);
    wait_for_directory("/", &view, &runtime, cx);
    assert!(cx.update(|cx| view.read(cx).selected_file().is_none()));
}

#[gpui_kit::test]
fn arrows_reveal_selected_rows_beyond_the_viewport_and_stop_at_the_edges(cx: &mut TestAppContext) {
    let runtime = Builder::new_current_thread().enable_all().build().unwrap();
    let (server, _session, handle, view) = open(Behavior::Nested, &runtime, cx);
    for index in 0..30 {
        server
            .files
            .lock()
            .unwrap()
            .insert(format!("/nested/file-{index:02}"), vec![]);
    }
    cx.simulate_window_resize(handle, gpui_kit::size(px(640.), px(320.)));
    double_click(handle, row(handle, "Folder nested", cx), cx);
    wait_for_directory("/nested", &view, &runtime, cx);
    handle
        .update(cx, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find_by_label("File inside.bin").is_none());
            window.press("down", cx);
            assert_eq!(window.find("files-parent-row").selected(), Some(true));
            window.press("up", cx);
            assert_eq!(window.find("files-parent-row").selected(), Some(true));
            for _ in 0..32 {
                window.press("down", cx);
            }
            let last = window.find_by_label("File inside.bin");
            assert!(last.visible());
            assert_eq!(last.selected(), Some(true));
            window.press("up", cx);
            assert_eq!(window.find_by_label("File file-29").selected(), Some(true));
        })
        .unwrap();
}

#[gpui_kit::test]
fn opening_the_menu_draws_each_file_action_icon(cx: &mut TestAppContext) {
    use std::{cell::RefCell, collections::BTreeMap, rc::Rc};

    let runtime = Builder::new_current_thread().enable_all().build().unwrap();
    let (_server, _session, handle, _view) = open(Behavior::Nested, &runtime, cx);
    let paths = Rc::new(RefCell::new(BTreeMap::<String, usize>::new()));
    cx.update(|cx| {
        let paths = paths.clone();
        gpui_kit::component::set_icon_resolver(cx, move |path, _| {
            *paths.borrow_mut().entry(path.to_owned()).or_default() += 1;
            None
        });
    });
    let icons_in_frame = |cx: &mut TestAppContext| {
        paths.borrow_mut().clear();
        handle
            .update(cx, |_, window, cx| window.render_frame(cx))
            .unwrap();
        paths.take()
    };
    let closed = icons_in_frame(cx);
    right_click(handle, row(handle, "File hello.bin", cx), cx);
    let open = icons_in_frame(cx);
    for icon in [
        IconName::RefreshCw,
        IconName::FolderPlus,
        IconName::Copy,
        IconName::Scissors,
        IconName::ClipboardPaste,
        IconName::Pencil,
        IconName::Trash,
    ] {
        let path = icon.path();
        assert!(
            open.get(path.as_ref()) > closed.get(path.as_ref()),
            "menu icon: {path}"
        );
    }
}

#[gpui_kit::test]
fn windows_menu_hints_and_shortcuts_match_explorer(cx: &mut TestAppContext) {
    exercise_file_shortcuts(gpui_kit::OperatingSystem::Windows, "f5", "f2", "delete", cx);
}

#[gpui_kit::test]
fn mac_menu_hints_and_shortcuts_match_finder(cx: &mut TestAppContext) {
    exercise_file_shortcuts(
        gpui_kit::OperatingSystem::Mac,
        "cmd-r",
        "enter",
        "cmd-backspace",
        cx,
    );
}

#[gpui_kit::test]
fn path_editor_owns_clipboard_shortcuts_while_a_remote_file_is_selected(cx: &mut TestAppContext) {
    let runtime = Builder::new_current_thread().enable_all().build().unwrap();
    let (_server, _session, handle, view) = open(Behavior::Nested, &runtime, cx);
    click(handle, row(handle, "File hello.bin", cx), cx);
    handle
        .update(cx, |_, window, cx| {
            window.click("files-path", cx);
            window.press("secondary-a", cx);
            window.input("/nested", cx);
            window.press("secondary-a", cx);
            window.press("secondary-c", cx);
            assert_eq!(
                cx.read_from_clipboard()
                    .and_then(|item| item.text())
                    .as_deref(),
                Some("/nested")
            );
            window.press("secondary-x", cx);
            assert!(view.read(cx).path_input.read(cx).value().is_empty());
            window.press("secondary-v", cx);
            assert_eq!(
                view.read(cx).path_input.read(cx).value().as_ref(),
                "/nested"
            );
            assert!(view.read(cx).clipboard.is_none());
            window.press("enter", cx);
        })
        .unwrap();
    wait_for_directory("/nested", &view, &runtime, cx);
    handle
        .update(cx, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("file-action-name").is_none());
        })
        .unwrap();
}

#[gpui_kit::test]
fn background_and_parent_menus_do_not_act_on_a_previous_selection(cx: &mut TestAppContext) {
    let runtime = Builder::new_current_thread().enable_all().build().unwrap();
    let (server, _session, handle, view) = open(Behavior::Nested, &runtime, cx);
    double_click(handle, row(handle, "Folder nested", cx), cx);
    wait_for_directory("/nested", &view, &runtime, cx);

    for target in ["files-list-surface", "files-parent-row"] {
        click(handle, row(handle, "File inside.bin", cx), cx);
        assert!(cx.update(|cx| view.read(cx).selected_file().is_some()));
        right_click(handle, target, cx);
        assert!(cx.update(|cx| view.read(cx).selected_entry().is_none()));
        for label in ["Rename…", "Delete…", "Copy", "Cut", "Paste"] {
            // An enabled menu item dismisses the menu when clicked.
            click_item(handle, label, cx);
            assert!(!cx.has_pending_prompt());
            handle
                .update(cx, |_, window, cx| {
                    window.render_frame(cx);
                    assert!(window.try_find("popup-menu").is_some(), "{target}: {label}");
                    assert!(window.try_find("file-action-name").is_none());
                })
                .unwrap();
        }
        assert!(cx.update(|cx| view.read(cx).clipboard.is_none()));
        let name = format!("{target}.bin");
        server
            .files
            .lock()
            .unwrap()
            .insert(format!("/nested/{name}"), vec![]);
        click_item(handle, "Refresh", cx);
        wait_for_directory("/nested", &view, &runtime, cx);
        assert!(cx.update(|cx| view.read(cx).entries.iter().any(|entry| entry.name == name)));
    }
}

#[gpui_kit::test]
fn a_copied_file_remains_available_and_a_successful_cut_consumes_the_clipboard(
    cx: &mut TestAppContext,
) {
    let runtime = Builder::new_current_thread().enable_all().build().unwrap();
    let disk = tempfile::tempdir().unwrap();
    let root = disk.path();
    fs::create_dir(root.join("nested")).unwrap();
    fs::write(root.join("source.bin"), b"copy\0\xff").unwrap();
    fs::write(root.join("move.bin"), b"move\0\xfe").unwrap();
    let server = runtime.block_on(TestServer::start_filesystem(root));
    let (_server, _session, handle, view) = open_server(server, &runtime, cx);

    for (label, name, bytes) in [
        ("Copy", "source.bin", &b"copy\0\xff"[..]),
        ("Cut", "move.bin", &b"move\0\xfe"[..]),
    ] {
        right_click(handle, row(handle, &format!("File {name}"), cx), cx);
        assert_eq!(
            cx.update(|cx| view.read(cx).selected_file().unwrap().name.clone()),
            name
        );
        click_item(handle, label, cx);
        assert_eq!(fs::read(root.join(name)).unwrap(), bytes);
        double_click(handle, row(handle, "Folder nested", cx), cx);
        wait_for_directory("/nested", &view, &runtime, cx);
        right_click(handle, "files-list-surface", cx);
        click_item(handle, "Paste", cx);
        wait_for_directory("/nested", &view, &runtime, cx);
        assert!(cx.update(|cx| view.read(cx).entries.iter().any(|entry| entry.name == name)));
        assert_eq!(fs::read(root.join("nested").join(name)).unwrap(), bytes);
        if label == "Copy" {
            assert_eq!(fs::read(root.join(name)).unwrap(), bytes);
            assert!(cx.update(|cx| view.read(cx).clipboard.is_some()));
        } else {
            assert!(!root.join(name).exists());
            assert!(cx.update(|cx| view.read(cx).clipboard.is_none()));
        }
        double_click(handle, "files-parent-row", cx);
        wait_for_directory("/", &view, &runtime, cx);
    }
}

#[gpui_kit::test]
fn folder_name_dialogs_and_delete_confirmation_apply_to_the_right_clicked_folder(
    cx: &mut TestAppContext,
) {
    let runtime = Builder::new_current_thread().enable_all().build().unwrap();
    let disk = tempfile::tempdir().unwrap();
    let root = disk.path();
    fs::write(root.join("keep.txt"), b"unchanged").unwrap();
    let server = runtime.block_on(TestServer::start_filesystem(root));
    let (_server, _session, handle, view) = open_server(server, &runtime, cx);

    right_click(handle, "files-list-surface", cx);
    click_item(handle, "New folder…", cx);
    submit_name(handle, "reports", cx);
    wait_for_directory("/", &view, &runtime, cx);
    assert!(root.join("reports").is_dir());

    click(handle, row(handle, "File keep.txt", cx), cx);
    right_click(handle, row(handle, "Folder reports", cx), cx);
    click_item(handle, "Rename…", cx);
    submit_name(handle, "reports 2026", cx);
    wait_for_directory("/", &view, &runtime, cx);
    assert!(root.join("reports 2026").is_dir());
    assert!(!root.join("reports").exists());

    fs::write(root.join("reports 2026/inside.txt"), b"report").unwrap();
    for answer in ["Cancel", "Delete"] {
        right_click(handle, row(handle, "Folder reports 2026", cx), cx);
        click_item(handle, "Delete…", cx);
        assert!(cx.pending_prompt().unwrap().0.contains("reports 2026"));
        cx.simulate_prompt_answer(answer);
        wait_for_directory("/", &view, &runtime, cx);
        if answer == "Cancel" {
            assert_eq!(
                fs::read(root.join("reports 2026/inside.txt")).unwrap(),
                b"report"
            );
        }
    }
    assert!(!root.join("reports 2026").exists());
    assert_eq!(fs::read(root.join("keep.txt")).unwrap(), b"unchanged");
    assert!(cx.update(|cx| {
        !view
            .read(cx)
            .entries
            .iter()
            .any(|entry| entry.name == "reports 2026")
    }));
}
