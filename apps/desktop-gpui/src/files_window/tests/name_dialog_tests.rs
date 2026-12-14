use super::*;
use gpui_kit::test::TestQueryExt;

#[gpui_kit::test]
fn folder_name_validation_keeps_the_input_editable_and_preserves_spaces(cx: &mut TestAppContext) {
    let runtime = Builder::new_current_thread().enable_all().build().unwrap();
    let disk = tempfile::tempdir().unwrap();
    let server = runtime.block_on(TestServer::start_filesystem(disk.path()));
    let (_server, _session, handle, view) = open_server(server, &runtime, cx);
    click(handle, "files-list-surface", cx);
    handle
        .update(cx, |_, window, cx| {
            window.press("secondary-shift-n", cx);
            window.render_frame(cx);
            let surface = window.find("surface").bounds();
            let cancel = window.find_by_label(&tr("files-action-cancel")).bounds();
            let create = window.find("file-action-ok").bounds();
            assert!(cancel.left() > surface.center().x);
            assert!(create.left() > cancel.right());
            assert!(create.right() <= surface.right());
            assert_eq!(window.find("file-action-ok").disabled(), Some(true));
            window.press("enter", cx);
            window.render_frame(cx);
            assert!(window.try_find("file-action-name").is_some());
            window.input("one/two", cx);
            window.render_frame(cx);
            assert_eq!(window.find("file-action-ok").disabled(), Some(true));
            assert_eq!(
                window.find("file-action-name-error").label(),
                Some(tr("files-invalid-name").as_str())
            );
            window.click("file-action-ok", cx);
            window.render_frame(cx);
            assert!(window.try_find("file-action-name").is_some());
            window.press("enter", cx);
            window.render_frame(cx);
            assert!(window.try_find("file-action-name").is_some());
            window.press("secondary-a", cx);
            window.input(" reports 2026 ", cx);
            window.render_frame(cx);
            assert_ne!(window.find("file-action-ok").disabled(), Some(true));
            assert!(window.try_find("file-action-name-error").is_none());
            window.press("enter", cx);
        })
        .unwrap();
    wait_for_directory("/", &view, &runtime, cx);
    assert!(disk.path().join(" reports 2026 ").is_dir());
    assert_eq!(std::fs::read_dir(disk.path()).unwrap().count(), 1);
}

#[gpui_kit::test]
fn escape_cancels_a_rename_after_an_invalid_edit(cx: &mut TestAppContext) {
    let runtime = Builder::new_current_thread().enable_all().build().unwrap();
    let disk = tempfile::tempdir().unwrap();
    std::fs::write(disk.path().join("notes"), b"keep").unwrap();
    let server = runtime.block_on(TestServer::start_filesystem(disk.path()));
    let (_server, _session, handle, view) = open_server(server, &runtime, cx);
    handle
        .update(cx, |_, window, cx| {
            window.render_frame(cx);
            let row = window
                .find_by_label("File notes")
                .path()
                .last()
                .unwrap()
                .clone();
            window.click(row, cx);
            let rename = if cx.platform_info().os == gpui_kit::OperatingSystem::Mac {
                "enter"
            } else {
                "f2"
            };
            window.press(rename, cx);
            window.input("..", cx);
            window.render_frame(cx);
            assert_eq!(window.find("file-action-ok").disabled(), Some(true));
            window.press("escape", cx);
            window.render_frame(cx);
            assert!(window.try_find("file-action-name").is_none());
        })
        .unwrap();
    cx.run_until_parked();
    handle
        .update(cx, |_, window, cx| {
            assert!(view.read(cx).list_focus.is_focused(window));
        })
        .unwrap();
    assert_eq!(std::fs::read(disk.path().join("notes")).unwrap(), b"keep");
}
