use super::*;
use gpui_kit::{
    AnyWindowHandle, App, AppContext, ClipboardItem, Entity, MouseButton, TestAppContext,
    WindowOptions,
    test::{TestEventExt, TestWindowExt},
};
use tokio::{runtime::Runtime, sync::mpsc::UnboundedReceiver, task::JoinHandle, time::timeout};

fn open_terminal(
    runtime: &Runtime,
    session: Option<Session>,
    output: &str,
    cx: &mut TestAppContext,
) -> (AnyWindowHandle, Entity<TerminalView>) {
    cx.update(crate::app::init_app);
    let (handle, view) = cx.update(|cx| {
        gpui_kit::open_window(WindowOptions::default(), cx, |_, cx| {
            cx.new(|cx| {
                let mut view = TerminalView::new(runtime.handle().clone(), cx);
                view.connected = session.is_some();
                view.session = session;
                view
            })
        })
        .unwrap()
    });
    handle
        .update(cx, |_, window, cx| window.render_frame(cx))
        .unwrap();
    view.update(cx, |view, cx| {
        view.terminal.lock().feed(output.as_bytes());
        cx.notify();
    });
    (handle, view)
}

#[gpui_kit::test]
fn settings_is_reachable_from_the_bottom_of_the_rail_without_a_connection(cx: &mut TestAppContext) {
    let runtime = Runtime::new().unwrap();
    let (window, terminal) = open_terminal(&runtime, None, "", cx);
    window
        .update(cx, |_, window, cx| {
            window.render_frame(cx);
            let settings = window.try_find("settings-view").expect("Settings gear");
            assert_eq!(settings.label(), Some(tr("settings-title").as_str()));
            let top_inset = window.find("ssh-view").bounds().top();
            assert_eq!(
                window.viewport_size().height - settings.bounds().bottom(),
                top_inset
            );
            window.click("settings-view", cx);
            window.render_frame(cx);
            assert_eq!(window.find("settings-view").checked(), Some(true));
            assert_eq!(window.find("ssh-view").checked(), Some(false));
            assert_eq!(
                window.find("settings-choose-download-directory").focused(),
                Some(true)
            );
            window.click("remote-files", cx);
            window.render_frame(cx);
            assert_eq!(window.find("settings-view").checked(), Some(false));
            assert_eq!(window.find("files-connect").focused(), Some(true));
            window.click("ssh-view", cx);
            window.render_frame(cx);
            assert!(terminal.read(cx).focus.is_focused(window));
            assert!(window.find("new-connection").visible());
        })
        .unwrap();
}

#[gpui_kit::test]
fn remote_files_switches_in_place_and_reuses_its_panel(cx: &mut TestAppContext) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let (session, _observed, _server) = runtime.block_on(crate::session::tests::start());
    let ready = runtime.block_on(session.events.recv()).unwrap();
    let (handle, terminal) = open_terminal(&runtime, Some(session), "", cx);
    handle
        .update(cx, |_, window, cx| {
            terminal.update(cx, |terminal, cx| terminal.event(ready, window, cx));
            window.render_frame(cx);
            window.click("remote-files", cx);
        })
        .unwrap();
    let first = cx.update(|cx| terminal.read(cx).files_panel.clone().unwrap());
    handle
        .update(cx, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(window.find("remote-files").checked(), Some(true));
            assert!(
                window.find("transfer-tasks").bounds().top()
                    >= window.find("remote-files").bounds().bottom()
            );
            window.click("transfer-tasks", cx);
            window.render_frame(cx);
            assert_eq!(window.find("transfer-tasks").checked(), Some(true));
            assert_eq!(terminal.read(cx).files_panel.as_ref(), Some(&first));
            assert!(window.try_find("files-list-surface").is_none());
            window.click("settings-view", cx);
            window.render_frame(cx);
            assert_eq!(
                window.find("settings-choose-download-directory").focused(),
                Some(true)
            );
            window.click("ssh-view", cx);
            window.render_frame(cx);
            assert_eq!(window.find("ssh-view").checked(), Some(true));
            window.click("remote-files", cx);
            assert_eq!(terminal.read(cx).files_panel.as_ref(), Some(&first));
        })
        .unwrap();
    assert_eq!(cx.update(|cx| cx.windows().len()), 1);
    assert!(cx.update(|cx| terminal.read(cx).connected));
}

#[gpui_kit::test]
fn macos_pane_shortcuts_focus_the_visible_view(cx: &mut TestAppContext) {
    assert_pane_shortcuts(
        gpui_kit::OperatingSystem::Mac,
        "cmd-1",
        "cmd-2",
        "cmd-,",
        cx,
    );
}

#[gpui_kit::test]
fn windows_pane_shortcuts_focus_the_visible_view(cx: &mut TestAppContext) {
    assert_pane_shortcuts(
        gpui_kit::OperatingSystem::Windows,
        "alt-t",
        "alt-f",
        "ctrl-,",
        cx,
    );
}

fn assert_pane_shortcuts(
    os: gpui_kit::OperatingSystem,
    terminal_key: &str,
    files_key: &str,
    settings_key: &str,
    cx: &mut TestAppContext,
) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let (session, mut observed, _server) = runtime.block_on(crate::session::tests::start());
    let ready = runtime.block_on(session.events.recv()).unwrap();
    let mut platform = cx.update(|cx| cx.platform_info());
    platform.os = os;
    cx.set_platform_info(platform);
    let (window, terminal) = open_terminal(&runtime, Some(session), "", cx);
    window
        .update(cx, |_, window, _| window.activate_window())
        .unwrap();
    cx.run_until_parked();
    window
        .update(cx, |_, window, cx| {
            terminal.update(cx, |terminal, cx| terminal.event(ready, window, cx));
            terminal.read(cx).focus.clone().focus(window, cx);
            window.render_frame(cx);
            window.press(files_key, cx);
            window.render_frame(cx);
            let panel = terminal.read(cx).files_panel.as_ref().unwrap();
            assert!(panel.focus_handle(cx).is_focused(window));
            window.right_click("files-list-surface", cx);
            window.render_frame(cx);
            assert_eq!(window.find("popup-menu").focused(), Some(true));
        })
        .unwrap();
    window
        .update(cx, |_, window, cx| {
            window.press(settings_key, cx);
            window.render_frame(cx);
            assert_eq!(
                window.find("settings-choose-download-directory").focused(),
                Some(true)
            );
            window.press("left", cx);
            window.press(terminal_key, cx);
            window.render_frame(cx);
            assert!(terminal.read(cx).focus.is_focused(window));
            window.input("!", cx);
            window.press(files_key, cx);
            window.render_frame(cx);
            assert!(window.try_find("popup-menu").is_none());
        })
        .unwrap();
    assert_eq!(runtime.block_on(next_ssh_write(&mut observed)), b"!");
}

fn cell_position(view: &TerminalView, column: f32, row: usize) -> Point<Pixels> {
    view.bounds.origin
        + point(
            px(column * view.metrics.width),
            px((row as f32 + 0.5) * view.metrics.height),
        )
}

fn select_mixed_text(view: &Entity<TerminalView>, window: &mut Window, cx: &mut App) {
    // From the leading edge of 界 to the trailing edge of the 'e' in "next".
    let from = cell_position(view.read(cx), 1.1, 0);
    let to = cell_position(view.read(cx), 1.9, 1);
    window.drag(from, to, cx);
}

fn right_click(position: Point<Pixels>, window: &mut Window, cx: &mut App) {
    window.pointer_move(position, None, cx);
    window.pointer_down(position, MouseButton::Right, cx);
    window.pointer_up(position, MouseButton::Right, cx);
}

fn click_menu_item(handle: AnyWindowHandle, label: &str, cx: &mut TestAppContext) {
    cx.run_until_parked();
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

fn connected_session(runtime: &Runtime) -> (Session, UnboundedReceiver<Vec<u8>>, JoinHandle<()>) {
    runtime.block_on(async {
        let (session, observed, server) = crate::session::tests::start().await;
        assert!(matches!(
            session.events.recv().await.unwrap(),
            SessionEvent::Ready(_)
        ));
        (session, observed, server)
    })
}

async fn next_ssh_write(observed: &mut UnboundedReceiver<Vec<u8>>) -> Vec<u8> {
    timeout(Duration::from_secs(2), async {
        loop {
            let bytes = observed.recv().await.unwrap();
            if !bytes.starts_with(b"resize:") {
                return bytes;
            }
        }
    })
    .await
    .expect("terminal input must reach SSH")
}

fn clipboard(cx: &mut TestAppContext) -> Option<String> {
    cx.update(|cx| cx.read_from_clipboard().and_then(|item| item.text()))
}

const OUTPUT: &str = "x界e\u{301}\r\nnext!";
const SELECTION: &str = "界e\u{301}\nne";

#[gpui_kit::test]
fn canvas_paints_one_background_across_wide_text_and_spaces(cx: &mut TestAppContext) {
    let runtime = Runtime::new().unwrap();
    let (handle, view) = open_terminal(&runtime, None, "\x1b[48;2;10;20;30m界  A\x1b[0m", cx);
    handle
        .update(cx, |_, window, cx| {
            window.render_frame(cx);
            let color: gpui_kit::Background = gpui_kit::rgb(0x0a141e).into();
            let spans: Vec<_> = window
                .painted_quads()
                .into_iter()
                .filter(|quad| quad.background == color)
                .collect();
            assert_eq!(spans.len(), 1);
            let width = spans[0].bounds.size.width.0 / window.scale_factor();
            assert!((width - 5. * view.read(cx).metrics.width).abs() <= 1.);
        })
        .unwrap();
}

#[gpui_kit::test]
fn stationary_click_during_output_does_not_select_scrolled_text(cx: &mut TestAppContext) {
    let runtime = Runtime::new().unwrap();
    let (handle, view) = open_terminal(&runtime, None, "", cx);
    handle
        .update(cx, |_, window, cx| {
            let position = cell_position(view.read(cx), 1.1, 0);
            window.pointer_down(position, MouseButton::Left, cx);
            view.update(cx, |view, _| {
                let lines = usize::from(view.terminal.lock().size().rows) + 1;
                view.terminal
                    .lock()
                    .feed("output\r\n".repeat(lines).as_bytes());
            });
            window.pointer_up(position, MouseButton::Left, cx);
            assert_eq!(view.read(cx).terminal.lock().selected_text(), None);
        })
        .unwrap();
}

#[gpui_kit::test]
fn drag_past_viewport_scrolls_until_the_button_is_released(cx: &mut TestAppContext) {
    let runtime = Runtime::new().unwrap();
    let output = "history\r\n".repeat(120);
    let (handle, view) = open_terminal(&runtime, None, &output, cx);
    handle
        .update(cx, |_, window, _| window.activate_window())
        .unwrap();
    cx.run_until_parked();
    let outside = handle
        .update(cx, |_, window, cx| {
            let start = cell_position(view.read(cx), 2.5, 1);
            let outside = point(start.x, view.read(cx).bounds.top() - px(8.));
            window.pointer_down(start, MouseButton::Left, cx);
            window.pointer_move(outside, Some(MouseButton::Left), cx);
            outside
        })
        .unwrap();
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_millis(80));
    cx.run_until_parked();
    let offset = handle
        .update(cx, |_, window, cx| {
            let offset = view.read(cx).terminal.lock().content().display_offset;
            assert!(
                offset > 0,
                "holding the pointer above the viewport scrolls into history"
            );
            window.pointer_up(outside, MouseButton::Left, cx);
            assert!(
                view.read(cx)
                    .terminal
                    .lock()
                    .selected_text()
                    .is_some_and(|s| s.contains("history"))
            );
            offset
        })
        .unwrap();
    cx.executor().advance_clock(Duration::from_millis(200));
    cx.run_until_parked();
    assert_eq!(
        view.read_with(cx, |view, _| view.terminal.lock().content().display_offset),
        offset
    );
}

#[gpui_kit::test]
fn command_c_copies_dragged_text_and_control_c_reaches_ssh(cx: &mut TestAppContext) {
    let runtime = Runtime::new().unwrap();
    let (session, mut observed, server) = connected_session(&runtime);
    let (handle, view) = open_terminal(&runtime, Some(session), OUTPUT, cx);
    handle
        .update(cx, |_, window, cx| {
            select_mixed_text(&view, window, cx);
            window.press("cmd-c", cx);
            window.press("ctrl-c", cx);
            window.input("!", cx);
        })
        .unwrap();
    assert_eq!(clipboard(cx).as_deref(), Some(SELECTION));
    runtime.block_on(async {
        assert_eq!(next_ssh_write(&mut observed).await, b"\x03");
        assert_eq!(next_ssh_write(&mut observed).await, b"!");
    });
    view.update(cx, |view, cx| view.disconnect(cx));
    runtime.block_on(server).unwrap();
}

#[gpui_kit::test]
fn context_menu_disables_copy_when_only_trailing_empty_cells_are_selected(cx: &mut TestAppContext) {
    let runtime = Runtime::new().unwrap();
    let (handle, view) = open_terminal(&runtime, None, "short", cx);
    handle
        .update(cx, |_, window, cx| {
            let from = cell_position(view.read(cx), 8.1, 0);
            let to = cell_position(view.read(cx), 10.9, 0);
            window.drag(from, to, cx);
            cx.write_to_clipboard(ClipboardItem::new_string("existing".into()));
            right_click(to, window, cx);
        })
        .unwrap();
    click_menu_item(handle, "Copy", cx);
    handle
        .update(cx, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(window.find("popup-menu").focused(), Some(true));
        })
        .unwrap();
    assert_eq!(clipboard(cx).as_deref(), Some("existing"));
}

#[gpui_kit::test]
fn terminal_context_menu_fades_in_with_copy_and_paste_icons(cx: &mut TestAppContext) {
    let runtime = Runtime::new().unwrap();
    let (handle, view) = open_terminal(&runtime, None, OUTPUT, cx);
    let icons = std::rc::Rc::new(std::cell::RefCell::new(std::collections::HashSet::new()));
    cx.update(|cx| {
        cx.set_reduce_motion(false);
        let icons = icons.clone();
        gpui_kit::component::set_icon_resolver(cx, move |path, _| {
            icons.borrow_mut().insert(path.to_owned());
            None
        });
    });
    handle
        .update(cx, |_, window, cx| {
            right_click(cell_position(view.read(cx), 4.5, 3), window, cx);
        })
        .unwrap();
    cx.run_until_parked();
    let opacity = |cx: &mut TestAppContext| {
        handle
            .update(cx, |_, window, cx| {
                window.render_frame(cx);
                let bounds = window
                    .find("popup-menu")
                    .bounds()
                    .scale(window.scale_factor());
                window
                    .painted_quads()
                    .into_iter()
                    .filter(|quad| quad.bounds == bounds)
                    .filter_map(|quad| quad.background.as_solid().map(|color| color.a))
                    .fold(0.0_f32, f32::max)
            })
            .unwrap()
    };
    let start = opacity(cx);
    let duration = cx.update(|cx| cx.theme().motion.duration_normal);
    cx.executor().advance_clock(duration / 2);
    let midway = opacity(cx);
    assert!(start < midway && midway < 1.);
    cx.executor().advance_clock(duration);
    assert_eq!(opacity(cx), 1.);
    let icons = icons.borrow();
    assert!(icons.contains("icons/copy.svg"));
    assert!(icons.contains("icons/clipboard-paste.svg"));
}

#[gpui_kit::test]
fn context_menu_copies_disconnected_output_and_disables_paste(cx: &mut TestAppContext) {
    let runtime = Runtime::new().unwrap();
    let (handle, view) = open_terminal(&runtime, None, OUTPUT, cx);
    handle
        .update(cx, |_, window, cx| {
            select_mixed_text(&view, window, cx);
            cx.write_to_clipboard(ClipboardItem::new_string("existing".into()));
            let outside_selection = cell_position(view.read(cx), 5.5, 3);
            right_click(outside_selection, window, cx);
        })
        .unwrap();
    click_menu_item(handle, "Paste", cx);
    // A disabled Paste leaves the menu open so Copy can still be clicked.
    click_menu_item(handle, "Copy", cx);
    assert_eq!(clipboard(cx).as_deref(), Some(SELECTION));
}

#[gpui_kit::test]
fn context_menu_pastes_bracketed_clipboard_text_to_ssh(cx: &mut TestAppContext) {
    let runtime = Runtime::new().unwrap();
    let (session, mut observed, server) = connected_session(&runtime);
    let (handle, view) = open_terminal(&runtime, Some(session), "\x1b[?2004h", cx);
    handle
        .update(cx, |_, window, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string("line 1\n界".into()));
            let position = cell_position(view.read(cx), 4.5, 3);
            right_click(position, window, cx);
        })
        .unwrap();
    click_menu_item(handle, "Paste", cx);
    assert_eq!(
        runtime.block_on(next_ssh_write(&mut observed)),
        "\x1b[200~line 1\n界\x1b[201~".as_bytes()
    );
    view.update(cx, |view, cx| view.disconnect(cx));
    runtime.block_on(server).unwrap();
}

#[gpui_kit::test]
fn scrollbar_drag_exposes_history_for_copy_and_returns_to_the_live_screen(cx: &mut TestAppContext) {
    let runtime = Runtime::new().unwrap();
    let output = (0..160)
        .map(|row| format!("row-{row:03}"))
        .collect::<Vec<_>>()
        .join("\r\n");
    let (handle, view) = open_terminal(&runtime, None, &output, cx);
    handle
        .update(cx, |_, window, cx| {
            window.render_frame(cx);
            let bounds = view.read(cx).bounds;
            let x = window.viewport_size().width - px(6.);
            let top = point(x, bounds.top() + px(4.));
            let bottom = point(x, bounds.bottom() - px(4.));
            let size = view.read(cx).terminal.lock().size();

            window.drag(bottom, top, cx);
            {
                let terminal = view.read(cx).terminal.lock();
                assert_ne!(terminal.history_size(), 0);
                assert_eq!(terminal.content().display_offset, terminal.history_size());
            }

            let from = cell_position(view.read(cx), 0.1, 0);
            let to = cell_position(view.read(cx), 6.9, 0);
            window.drag(from, to, cx);
            window.press("cmd-c", cx);
            window.drag(top, bottom, cx);
            assert_eq!(view.read(cx).terminal.lock().content().display_offset, 0);
            assert_eq!(view.read(cx).terminal.lock().size(), size);
        })
        .unwrap();
    assert_eq!(clipboard(cx).as_deref(), Some("row-000"));
}
