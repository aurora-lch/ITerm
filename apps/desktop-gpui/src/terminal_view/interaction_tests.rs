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
                let mut view =
                    TerminalView::new_shared(runtime.handle().clone(), SessionManager::new(), cx);
                if session.is_some() {
                    view.state = ShellState::Running;
                }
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
fn terminal_tracks_theme_for_existing_cells_and_color_replies(cx: &mut TestAppContext) {
    use crate::{app::DesktopState, settings::SettingsPage, terminal_output::TerminalOutput};

    let runtime = Runtime::new().unwrap();
    let (handle, view) = open_terminal(&runtime, None, "\x1b[41mA\x1b[0m", cx);
    let model = view.read_with(cx, |view, _| view.terminal.clone());
    let mut output = TerminalOutput::new(model, async_channel::bounded(1).0);
    let directory = tempfile::tempdir().unwrap();
    let (settings, _) = cx.update(|cx| {
        cx.set_global(DesktopState::load(Some(directory.path().to_owned())));
        gpui_kit::open_window(WindowOptions::default(), cx, |_, cx| {
            cx.new(SettingsPage::new)
        })
        .unwrap()
    });
    for (label, background, red, reply) in [
        ("Dark", 0x0c1424, 0xed8796, "0c0c/1414/2424"),
        ("Nord", 0x2e3440, 0xbf616a, "2e2e/3434/4040"),
        ("Dark", 0x0c1424, 0xed8796, "0c0c/1414/2424"),
        ("Light", 0xfcfcff, 0xa52736, "fcfc/fcfc/ffff"),
    ] {
        settings
            .update(cx, |_, window, cx| {
                window.render_frame(cx);
                let mut options = window.within("settings-theme");
                let item = options.find_by_label(label);
                options.click(item.path().last().unwrap().clone(), cx);
            })
            .unwrap();
        assert_eq!(
            output.feed_chunk(b"\x1b]11;?\x07"),
            [format!("\x1b]11;rgb:{reply}\x07").into_bytes()]
        );
        handle
            .update(cx, |_, window, cx| {
                window.render_frame(cx);
                let quads = window.painted_quads();
                for color in [background, red] {
                    assert!(
                        quads.iter().any(|q| q.background == rgb(color).into()),
                        "{label} {color:06x}"
                    );
                }
            })
            .unwrap();
    }
}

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
fn oversized_paste_reports_an_alert_and_preserves_the_shell(cx: &mut TestAppContext) {
    let runtime = Runtime::new().unwrap();
    let (session, mut observed, server) = connected_session(&runtime);
    let (handle, view) = open_terminal(&runtime, Some(session), "", cx);
    handle
        .update(cx, |_, window, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string("x".repeat(1024 * 1024 + 1)));
            view.update(cx, |view, cx| view.paste(&Paste, window, cx));
            window.render_frame(cx);
            assert_eq!(
                window.find("terminal-error").label(),
                Some(tr("session-input-too-large").as_str())
            );
            assert!(view.read(cx).is_connected());
            view.update(cx, |view, cx| view.focus.focus(window, cx));
            window.input("x", cx);
            window.render_frame(cx);
            assert!(window.try_find("terminal-error").is_none());
        })
        .unwrap();
    assert_eq!(runtime.block_on(next_ssh_write(&mut observed)), b"x");
    view.update(cx, |view, cx| view.disconnect(cx));
    runtime.block_on(server).unwrap();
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
            let overlay = window.find("terminal-scrollbar").bounds();
            assert_eq!(bounds.right(), window.viewport_size().width);
            assert_eq!(overlay.right(), bounds.right());
            assert_eq!(overlay.size.height, bounds.size.height);
            let track_bounds = overlay.scale(window.scale_factor());
            assert!(
                window
                    .painted_quads()
                    .iter()
                    .all(|quad| quad.bounds != track_bounds),
                "the overlay must not paint a full-height track"
            );

            // A terminal selection can cross the scrollbar overlay to the edge.
            let cell = cell_position(view.read(cx), 1.1, 0);
            window.pointer_down(cell, MouseButton::Left, cx);
            window.pointer_move(top, Some(MouseButton::Left), cx);
            assert_eq!(view.read(cx).drag_position, Some(top));
            assert_eq!(view.read(cx).terminal.lock().content().display_offset, 0);
            window.pointer_up(top, MouseButton::Left, cx);

            window.blur(cx);
            window.drag(bottom, top, cx);
            assert!(view.focus_handle(cx).is_focused(window));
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

#[gpui_kit::test]
fn divider_holds_displayed_output_across_window_refreshes(cx: &mut TestAppContext) {
    let runtime = Runtime::new().unwrap();
    let (handle, view) = open_terminal(&runtime, None, "\x1b[48;2;10;20;30mA", cx);
    let colors = |cx: &mut TestAppContext| {
        handle
            .update(cx, |_, window, cx| {
                window.render_frame(cx);
                let quads = window.painted_quads();
                [0x0a141e, 0x28405a].map(|rgb| {
                    quads
                        .iter()
                        .any(|q| q.background == gpui_kit::rgb(rgb).into())
                })
            })
            .unwrap()
    };
    assert_eq!(colors(cx), [true, false]);
    view.update(cx, |view, cx| {
        view.pause_redraw();
        view.terminal.lock().feed(b"\r\x1b[48;2;40;64;90mB");
        view.redraw(cx);
    });
    cx.update(|cx| {
        use gpui_kit::component::{Theme, ThemeMode};
        let next = if cx.theme().is_dark() {
            ThemeMode::Light
        } else {
            ThemeMode::Dark
        };
        Theme::change(next, None, cx);
    });
    assert_eq!(colors(cx), [true, false]);
    view.update(cx, |view, cx| view.resume_redraw(cx));
    assert_eq!(colors(cx), [false, true]);
}
