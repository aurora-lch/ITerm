mod pane_connections;
mod pane_tabs;

use super::*;
use crate::{
    connection::ConnectRequest,
    files_backend::server::{Behavior, DEADLINE, TestServer},
};
use gpui_kit::{
    AnyWindowHandle, Focusable, TestAppContext, px, size,
    test::{TestQueryExt, TestWindowExt},
};
use iterm_core::ssh::{Authentication, HostKeyPolicy};
use std::{sync::atomic::Ordering, time::Instant};
use tokio::runtime::Runtime;

struct Fixture {
    runtime: Runtime,
    window: AnyWindowHandle,
    desktop: Entity<Desktop>,
    store: ConnectionStore,
    _directory: tempfile::TempDir,
}

impl Fixture {
    fn new(cx: &mut TestAppContext) -> Self {
        // Drive Tokio on the same thread as GPUI's deterministic executor.
        let runtime = Builder::new_current_thread().enable_all().build().unwrap();
        let directory = tempfile::tempdir().unwrap();
        let store = ConnectionStore::for_test(directory.path().join("profiles"));
        cx.update(init_app);
        let (window, desktop) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| Desktop::new(runtime.handle().clone(), Ok(store.clone()), window, cx))
            })
            .unwrap()
        });
        Self {
            runtime,
            window,
            desktop,
            store,
            _directory: directory,
        }
    }

    fn wait_for(
        &self,
        cx: &mut TestAppContext,
        description: &str,
        condition: impl Fn(&Desktop, &App) -> bool,
    ) {
        let deadline = Instant::now() + DEADLINE;
        loop {
            cx.run_until_parked();
            if cx.update(|cx| condition(self.desktop.read(cx), cx)) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {description}"
            );
            self.runtime
                .block_on(async { tokio::time::sleep(Duration::from_millis(2)).await });
            // Terminal redraw notifications use GPUI's own throttling timer.
            cx.executor().advance_clock(Duration::from_millis(2));
        }
    }

    fn press(&self, key: &str, cx: &mut TestAppContext) {
        self.window
            .update(cx, |_, window, cx| {
                window.activate_window();
                window.render_frame(cx);
                window.press(key, cx);
            })
            .unwrap();
        cx.run_until_parked();
    }

    fn click_when_visible(&self, id: &str, cx: &mut TestAppContext) {
        let deadline = Instant::now() + DEADLINE;
        loop {
            cx.run_until_parked();
            let clicked = self
                .window
                .update(cx, |_, window, cx| {
                    window.render_frame(cx);
                    if window.try_find(id.to_owned()).is_some() {
                        window.click(id.to_owned(), cx);
                        true
                    } else {
                        false
                    }
                })
                .unwrap();
            if clicked {
                break;
            }
            assert!(Instant::now() < deadline, "missing control {id}");
            self.runtime
                .block_on(async { tokio::time::sleep(Duration::from_millis(2)).await });
        }
    }

    fn menu_command(&self, trigger: &str, label: &str, cx: &mut TestAppContext) {
        self.click_when_visible(trigger, cx);
        cx.run_until_parked();
        self.window
            .update(cx, |_, window, cx| {
                window.render_frame(cx);
                let mut menu = window.within("popup-menu");
                let item = menu.find_by_label(label);
                menu.click(item.path().last().unwrap().clone(), cx);
            })
            .unwrap();
        cx.run_until_parked();
    }

    fn save_profile(&self, server: &TestServer, name: &str) -> String {
        let config = server.config();
        let HostKeyPolicy::Sha256Fingerprint(fingerprint) = config.host_key else {
            panic!("expected server fixture to have a pinned key");
        };
        let profile = crate::saved_connections::SavedConnection {
            id: uuid::Uuid::new_v4(),
            name: name.into(),
            host: config.host,
            username: config.username,
            port: config.port,
            fingerprint,
            private_key: None,
            remember_password: true,
        };
        self.store.save(&profile, Some("secret")).unwrap();
        format!("profile-{}", profile.id)
    }

    fn start(&self, origin: Origin, name: &str, request: ConnectRequest, cx: &mut TestAppContext) {
        self.window
            .update(cx, |_, window, cx| {
                self.desktop.update(cx, |this, cx| {
                    this.start(origin, name.into(), request, window, cx)
                });
            })
            .unwrap();
    }

    fn add(&self, area: Area, name: &str, server: &TestServer, cx: &mut TestAppContext) -> u64 {
        let previous = cx.update(|cx| self.desktop.read(cx).groups[area as usize].tabs.len());
        self.window
            .update(cx, |_, window, cx| {
                self.desktop
                    .update(cx, |this, cx| this.show(Some(area), window, cx));
            })
            .unwrap();
        let pane = cx.update(|cx| self.desktop.read(cx).groups[area as usize].active_pane);
        self.start(Origin::Picker(area, pane), name, request(server), cx);
        self.wait_for(cx, "new session tab", |desktop, _| {
            desktop.groups[area as usize].tabs.len() == previous + 1
        });
        cx.update(|cx| {
            self.desktop.read(cx).groups[area as usize]
                .tabs
                .last()
                .unwrap()
                .id
        })
    }

    fn close(&self, area: Area, id: u64, cx: &mut TestAppContext) {
        self.window
            .update(cx, |_, window, cx| {
                self.desktop
                    .update(cx, |this, cx| this.request_tab_close(area, id, window, cx));
            })
            .unwrap();
        cx.run_until_parked();
    }
}

fn request(server: &TestServer) -> ConnectRequest {
    ConnectRequest {
        config: server.config(),
        auth: Authentication::Password("secret".into()),
    }
}

#[gpui_kit::test]
fn picker_opens_and_selects_a_local_terminal(cx: &mut TestAppContext) {
    let app = Fixture::new(cx);
    app.click_when_visible("picker-local", cx);
    app.wait_for(cx, "local shell to start", |desktop, cx| {
        let group = &desktop.groups[Area::Terminal as usize];
        group.tabs.len() == 1 && group.tabs[0].view.online(cx)
    });
    cx.update(|cx| {
        let group = &app.desktop.read(cx).groups[Area::Terminal as usize];
        let tab = &group.tabs[0];
        assert!(tab.view.endpoint(cx).is_none());
        assert_eq!(group.selected(), Some(tab.id));
        assert!(!group.showing_picker(group.active_pane));
    });
}

#[gpui_kit::test]
fn local_tabs_open_without_credentials_and_exit_independently(cx: &mut TestAppContext) {
    let app = Fixture::new(cx);
    for count in 1..=2 {
        app.menu_command("new-tab-options", &tr("local-terminal-title"), cx);
        app.wait_for(cx, "local shell to start", |desktop, cx| {
            let group = &desktop.groups[Area::Terminal as usize];
            group.tabs.len() == count && group.tabs.iter().all(|tab| matches!(&tab.view, TabView::Terminal(view) if view.read(cx).is_connected()))
        });
    }
    let local = cx.update(|cx| {
        app.desktop.read(cx).groups[Area::Terminal as usize]
            .selected()
            .unwrap()
    });
    right_click_terminal(&app, local, cx);
    app.window
        .update(cx, |_, window, cx| {
            window.render_frame(cx);
            let menu = window.within("popup-menu");
            assert!(menu.find("terminal-copy").visible());
            assert!(menu.try_find("terminal-open-files-here").is_none());
            window.press("escape", cx);
        })
        .unwrap();
    app.click_when_visible("ssh-view", cx);
    cx.update(|cx| {
        let desktop = app.desktop.read(cx);
        let tabs = &desktop.groups[Area::Terminal as usize].tabs;
        assert_eq!(tabs[0].name, "Local terminal");
        assert_eq!(tabs[1].name, "Local terminal (2)");
        assert!(desktop.form.is_none());
        cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string("exit".into()));
    });
    app.press("cmd-v", cx);
    app.press("enter", cx);
    app.wait_for(cx, "only the exited local tab to close", |desktop, cx| {
        let group = &desktop.groups[Area::Terminal as usize];
        group.tabs.len() == 1
            && group.selected() == Some(group.tabs[0].id)
            && group.tabs[0].name == "Local terminal"
            && matches!(&group.tabs[0].view, TabView::Terminal(view) if view.read(cx).is_connected())
    });
}

#[gpui_kit::test]
fn transfers_have_no_session_tabs_and_preserve_the_selected_sftp_session(cx: &mut TestAppContext) {
    let app = Fixture::new(cx);
    app.click_when_visible("transfer-tasks", cx);
    app.window
        .update(cx, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.find("files-transfers").visible());
            assert!(window.try_find("connection-picker").is_none());
            assert!(window.try_find("new-tab").is_none());
        })
        .unwrap();
    let server = app.runtime.block_on(TestServer::start(Behavior::Normal));
    let file = app.add(Area::Files, "work", &server, cx);
    for (button, content) in [
        ("transfer-tasks", "files-transfers"),
        ("remote-files", "files-list-surface"),
    ] {
        app.click_when_visible(button, cx);
        app.window
            .update(cx, |_, window, cx| {
                window.render_frame(cx);
                assert_eq!(window.find(button).checked(), Some(true));
                assert!(window.try_find(content).is_some());
                assert_eq!(
                    window.try_find("new-tab").is_some(),
                    button == "remote-files"
                );
                assert_eq!(
                    app.desktop.read(cx).groups[Area::Files as usize].selected(),
                    Some(file)
                );
            })
            .unwrap();
    }
}

#[gpui_kit::test]
fn external_file_drops_upload_to_the_tab_under_the_pointer(cx: &mut TestAppContext) {
    use gpui_kit::{ExternalPaths, FileDropEvent, PlatformInput};

    let app = Fixture::new(cx);
    let target = app.runtime.block_on(TestServer::start(Behavior::Nested));
    let selected = app.runtime.block_on(TestServer::start(Behavior::Normal));
    app.add(Area::Files, "target", &target, cx);
    app.click_when_visible("/nested", cx);
    app.window
        .update(cx, |_, window, cx| window.double_click("/nested", cx))
        .unwrap();
    app.click_when_visible("/nested/inside.bin", cx);
    app.add(Area::Files, "selected", &selected, cx);
    app.click_when_visible("/hello.bin", cx);

    let local = tempfile::tempdir().unwrap();
    let drop_files = |names: &[&str], position, window: &mut Window, cx: &mut App| {
        let paths = names.iter().map(|name| {
            let path = local.path().join(name);
            std::fs::write(&path, name.as_bytes()).unwrap();
            path
        });
        for event in [
            FileDropEvent::Entered {
                position,
                paths: ExternalPaths(paths.collect()),
            },
            FileDropEvent::Submit { position },
        ] {
            window.dispatch_event(PlatformInput::FileDrop(event), cx);
        }
    };
    app.window
        .update(cx, |_, window, cx| {
            window.render_frame(cx);
            let list = window.find("files-list-surface").bounds().center();
            drop_files(&["list.txt"], list, window, cx);
            let tab = window
                .within(("session-tabs", 0usize))
                .find_by_label("target")
                .bounds()
                .center();
            drop_files(&["one.txt", "inside.bin", "two.txt"], tab, window, cx);
        })
        .unwrap();
    app.wait_for(cx, "uploads on both SFTP connections", |desktop, cx| {
        desktop.groups[Area::Files as usize].tabs.iter().all(|tab| matches!(&tab.view, TabView::Files(panel) if panel.read(cx).busy_operation().is_none()))
            && target.files.lock().unwrap().contains_key("/nested/two.txt")
            && selected.files.lock().unwrap().contains_key("/list.txt")
    });
    app.click_when_visible("transfer-tasks", cx);
    app.window
        .update(cx, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.find_by_label("target").visible());
            assert!(window.find_by_label("selected").visible());
            assert!(window.try_find("new-tab").is_none());
            assert!(
                window
                    .find_by_label("Upload · two.txt · Completed")
                    .visible()
            );
            assert!(
                window
                    .find_by_label("Upload · list.txt · Completed")
                    .visible()
            );
        })
        .unwrap();
    let files = target.files.lock().unwrap();
    assert_eq!(files["/nested/one.txt"], b"one.txt");
    assert_eq!(files["/nested/inside.bin"], b"inside");
    assert_eq!(files["/nested/two.txt"], b"two.txt");

    assert!(!files.contains_key("/nested/list.txt"));
    drop(files);
    let files = selected.files.lock().unwrap();
    assert_eq!(files["/list.txt"], b"list.txt");
    assert!(!files.contains_key("/one.txt"));
    assert!(!files.contains_key("/two.txt"));
}

#[gpui_kit::test]
fn remote_file_drag_copies_to_the_directory_open_in_the_target_tab(cx: &mut TestAppContext) {
    use gpui_kit::{MouseButton, point, test::TestEventExt};
    let app = Fixture::new(cx);
    let target = app.runtime.block_on(TestServer::start(Behavior::Nested));
    let source = app.runtime.block_on(TestServer::start(Behavior::Normal));
    app.add(Area::Files, "target", &target, cx);
    app.click_when_visible("/nested", cx);
    app.window
        .update(cx, |_, window, cx| window.double_click("/nested", cx))
        .unwrap();
    app.click_when_visible("/nested/inside.bin", cx);
    app.add(Area::Files, "source", &source, cx);
    app.click_when_visible("/hello.bin", cx);
    app.window
        .update(cx, |_, window, cx| {
            window.render_frame(cx);
            let from = window.find("/hello.bin").bounds().center();
            let to = window
                .within(("session-tabs", 0usize))
                .find_by_label("target")
                .bounds()
                .center();
            window.pointer_move(from, None, cx);
            window.pointer_down(from, MouseButton::Left, cx);
            window.pointer_move(point(from.x + px(8.), from.y), Some(MouseButton::Left), cx);
            window.pointer_move(to, Some(MouseButton::Left), cx);
            window.pointer_up(to, MouseButton::Left, cx);
        })
        .unwrap();
    app.wait_for(cx, "remote file in the target tab", |_, _| {
        target
            .files
            .lock()
            .unwrap()
            .contains_key("/nested/hello.bin")
    });
    assert_eq!(
        target.files.lock().unwrap()["/nested/hello.bin"],
        source.files.lock().unwrap()["/hello.bin"]
    );
}

#[gpui_kit::test]
fn file_and_terminal_tabs_share_only_matching_transports(cx: &mut TestAppContext) {
    let app = Fixture::new(cx);
    let first = app.runtime.block_on(TestServer::start(Behavior::Nested));
    let other = app.runtime.block_on(TestServer::start(Behavior::Normal));
    let first_file = app.add(Area::Files, "work", &first, cx);
    cx.update(|cx| {
        assert!(
            app.desktop.read(cx).groups[Area::Terminal as usize]
                .tabs
                .is_empty()
        )
    });
    let second_file = app.add(Area::Files, "work", &first, cx);
    let terminal = app.add(Area::Terminal, "work", &first, cx);
    app.add(Area::Terminal, "other", &other, cx);
    assert_eq!(first.connections.load(Ordering::SeqCst), 1);
    assert_eq!(other.connections.load(Ordering::SeqCst), 1);
    cx.update(|cx| {
        let files = &app.desktop.read(cx).groups[Area::Files as usize].tabs;
        let (TabView::Files(a), TabView::Files(b)) = (&files[0].view, &files[1].view) else {
            panic!("both requests must create file views");
        };
        assert_ne!(a.entity_id(), b.entity_id());
        assert_eq!(files[0].name, "work");
        assert_ne!(files[0].name, files[1].name);
    });

    // Closing a background tab addresses the original stable id, even with duplicate names.
    app.close(Area::Files, first_file, cx);
    assert!(cx.pending_prompt().is_some());
    cx.simulate_prompt_answer(&tr("tab-keep"));
    cx.run_until_parked();
    cx.update(|cx| {
        assert_eq!(
            app.desktop.read(cx).groups[Area::Files as usize].tabs.len(),
            2
        )
    });
    for (area, id) in [(Area::Files, first_file), (Area::Terminal, terminal)] {
        app.close(area, id, cx);
        assert!(cx.pending_prompt().is_some());
        cx.simulate_prompt_answer(&tr("tab-close"));
        app.wait_for(cx, "confirmed tab removal", |desktop, _| {
            desktop.groups[area as usize]
                .tabs
                .iter()
                .all(|tab| tab.id != id)
        });
    }

    // An idle file tab still owns the transport after the shell has closed.
    app.add(Area::Terminal, "again", &first, cx);
    assert_eq!(first.connections.load(Ordering::SeqCst), 1);
    cx.update(|cx| {
        let tabs = &app.desktop.read(cx).groups[Area::Files as usize].tabs;
        assert_eq!(tabs.len(), 1);
        assert_eq!(tabs[0].id, second_file);
    });
}

#[gpui_kit::test]
fn menu_connection_from_files_owns_its_host_key_prompt(cx: &mut TestAppContext) {
    let app = Fixture::new(cx);
    let server = app.runtime.block_on(TestServer::start(Behavior::Normal));
    let file = app.add(Area::Files, "files", &server, cx);
    app.press("cmd-n", cx);
    let mut connection = request(&server);
    let directory = tempfile::tempdir().unwrap();
    connection.config.host_key =
        HostKeyPolicy::ConfirmUnknown(directory.path().join("known_hosts"));
    app.start(Origin::Dialog, "new shell", connection, cx);
    app.wait_for(
        cx,
        "menu form to receive its host-key prompt",
        |desktop, cx| {
            desktop
                .form
                .as_ref()
                .is_some_and(|form| form.read(cx).host_key.is_some())
        },
    );
    app.window
        .update(cx, |_, window, cx| {
            window.render_frame(cx);
            window.click("accept-once", cx);
        })
        .unwrap();
    app.wait_for(
        cx,
        "terminal created by the application menu",
        |desktop, _| {
            desktop.form.is_none() && desktop.groups[Area::Terminal as usize].tabs.len() == 1
        },
    );
    cx.update(|cx| {
        let desktop = app.desktop.read(cx);
        assert_eq!(desktop.groups[Area::Files as usize].tabs[0].id, file);
        assert_eq!(
            desktop.groups[Area::Terminal as usize].tabs[0].name,
            "new shell"
        );
    });
}

#[gpui_kit::test]
fn menu_form_validates_cancels_and_preserves_window_shortcut(cx: &mut TestAppContext) {
    let app = Fixture::new(cx);
    assert!(cx.update(|cx| app.desktop.read(cx).form.is_none()));
    app.press("cmd-n", cx);
    app.press("enter", cx);
    cx.update(|cx| {
        let form = app.desktop.read(cx).form.as_ref().unwrap().read(cx);
        assert!(form.error.is_some());
        assert!(!form.busy);
    });
    app.press("escape", cx);
    assert!(cx.update(|cx| app.desktop.read(cx).form.is_none()));
    app.press("cmd-n", cx);
    app.press("cmd-w", cx);
    assert!(cx.update(|cx| cx.windows().is_empty()));
}

#[gpui_kit::test]
fn rejected_sftp_stays_in_files_picker_and_menu_shell_can_still_connect(cx: &mut TestAppContext) {
    let app = Fixture::new(cx);
    let server = app.runtime.block_on(TestServer::start(Behavior::Reject));
    app.window
        .update(cx, |_, window, cx| {
            app.desktop.update(cx, |desktop, cx| {
                desktop.show(Some(Area::Files), window, cx)
            });
        })
        .unwrap();
    app.start(
        Origin::Picker(Area::Files, 0),
        "files",
        request(&server),
        cx,
    );
    app.wait_for(
        cx,
        "file picker to report subsystem rejection",
        |desktop, cx| {
            desktop.groups[Area::Files as usize]
                .picker(0)
                .is_some_and(|picker| picker.read(cx).error.is_some())
        },
    );
    cx.update(|cx| {
        let desktop = app.desktop.read(cx);
        let files = &desktop.groups[Area::Files as usize];
        assert!(files.showing_picker(0) && files.tabs.is_empty());
        assert!(desktop.form.is_none());
        assert!(desktop.groups[Area::Terminal as usize].tabs.is_empty());
    });
    app.press("cmd-n", cx);
    app.start(Origin::Dialog, "", request(&server), cx);
    app.wait_for(cx, "shell to connect", |desktop, _| {
        desktop.groups[Area::Terminal as usize].tabs.len() == 1
    });
    let config = server.config();
    let address = connection_address(&config.username, &config.host, config.port);
    cx.update(|cx| {
        assert_eq!(
            app.desktop.read(cx).groups[Area::Terminal as usize].tabs[0].name,
            address
        );
    });
}

#[gpui_kit::test]
fn shell_exit_and_transport_loss_have_independent_tab_lifetimes(cx: &mut TestAppContext) {
    let app = Fixture::new(cx);
    let server = app.runtime.block_on(TestServer::start(Behavior::Normal));
    let file = app.add(Area::Files, "work", &server, cx);
    let shell = app.add(Area::Terminal, "work", &server, cx);
    cx.update(|cx| cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string("exit\r".into())));
    app.press("cmd-v", cx);
    app.wait_for(cx, "shell exit to remove its tab", |desktop, _| {
        let terminals = &desktop.groups[Area::Terminal as usize];
        terminals.tabs.iter().all(|tab| tab.id != shell)
            && terminals.showing_picker(terminals.active_pane)
    });
    assert!(cx.pending_prompt().is_none());
    let shell = app.add(Area::Terminal, "another shell", &server, cx);
    assert_eq!(server.connections.load(Ordering::SeqCst), 1);

    server.break_transport();
    app.wait_for(cx, "both tabs to retain their disconnected session", |desktop, cx| {
        let files = &desktop.groups[Area::Files as usize].tabs;
        let terminals = &desktop.groups[Area::Terminal as usize].tabs;
        matches!(files.first().map(|tab| &tab.view), Some(TabView::Files(view)) if !view.read(cx).connected())
            && matches!(terminals.first().map(|tab| &tab.view), Some(TabView::Terminal(view)) if !view.read(cx).is_connected())
    });
    for (area, id) in [(Area::Terminal, shell), (Area::Files, file)] {
        app.close(area, id, cx);
        assert!(cx.pending_prompt().is_none());
        cx.update(|cx| {
            let desktop = app.desktop.read(cx);
            let group = &desktop.groups[area as usize];
            let pane = group.active_pane;
            assert!(
                group.tabs.is_empty() && group.showing_picker(pane) && group.picker(pane).is_some()
            );
        });
    }
}

#[gpui_kit::test]
fn new_connection_opens_the_dialog_from_either_empty_picker(cx: &mut TestAppContext) {
    let app = Fixture::new(cx);
    for section in ["ssh-view", "remote-files"] {
        app.click_when_visible(section, cx);
        cx.run_until_parked();
        app.window
            .update(cx, |_, window, cx| {
                window.render_frame(cx);
                let picker = window.find("connection-picker").bounds();
                let button = window.find("create-connection").bounds();
                assert!((picker.center().x - button.center().x).abs() <= px(1.));
                assert!(
                    (picker.center().y - button.center().y).abs() <= px(1.),
                    "{section}: {button:?} in {picker:?}"
                );
                if section == "ssh-view" {
                    window.press("enter", cx);
                } else {
                    window.click("create-connection", cx);
                }
            })
            .unwrap();
        app.window
            .update(cx, |_, window, cx| {
                window.render_frame(cx);
                assert!(window.has_active_dialog(cx));
                assert!(window.find("connection-host").visible());
                window.click("cancel-connection", cx);
            })
            .unwrap();
        assert!(cx.update(|cx| app.desktop.read(cx).form.is_none()));
    }
}

#[gpui_kit::test]
fn editing_and_revisiting_a_quick_connection_does_not_open_duplicate_sessions(
    cx: &mut TestAppContext,
) {
    let app = Fixture::new(cx);
    cx.simulate_window_resize(app.window, size(px(1160.), px(752.)));
    let server = app.runtime.block_on(TestServer::start(Behavior::Normal));
    let row = app.save_profile(&server, "Atlas");
    let quick = row.replacen("profile-", "quick-", 1);
    app.click_when_visible("ssh-view", cx);
    app.click_when_visible(&row.replacen("profile-", "edit-", 1), cx);
    app.wait_for(cx, "profile editor", |desktop, cx| {
        desktop
            .form
            .as_ref()
            .is_some_and(|form| form.read(cx).display_name(cx) == "Atlas")
    });
    assert_eq!(server.connections.load(Ordering::SeqCst), 0);
    app.click_when_visible("cancel-connection", cx);
    app.click_when_visible(&quick, cx);
    app.wait_for(cx, "quick connection", |desktop, _| {
        desktop.groups[Area::Terminal as usize].tabs.len() == 1
    });
    app.click_when_visible("all-connections", cx);
    app.click_when_visible(&quick, cx);
    app.wait_for(cx, "original shell", |desktop, _| {
        let group = &desktop.groups[Area::Terminal as usize];
        !group.showing_picker(group.active_pane) && group.tabs.len() == 1
    });
    app.click_when_visible("tab-open-sftp", cx);
    app.wait_for(cx, "SFTP on the shell connection", |desktop, _| {
        desktop.area == Some(Area::Files) && desktop.groups[Area::Files as usize].tabs.len() == 1
    });
    app.click_when_visible("/hello.bin", cx);
    assert_eq!(server.connections.load(Ordering::SeqCst), 1);
}

#[gpui_kit::test]
fn quick_connections_distinguish_profiles_with_the_same_address(cx: &mut TestAppContext) {
    let app = Fixture::new(cx);
    cx.simulate_window_resize(app.window, size(px(1080.), px(720.)));
    let server = app.runtime.block_on(TestServer::start(Behavior::Normal));
    let first = app
        .save_profile(&server, "Build")
        .replacen("profile-", "quick-", 1);
    let second = app
        .save_profile(&server, "Logs")
        .replacen("profile-", "quick-", 1);
    app.click_when_visible("ssh-view", cx);
    for (target, expected, count) in [
        (&first, "Build", 1),
        (&second, "Logs", 2),
        (&first, "Build", 2),
    ] {
        app.click_when_visible(target, cx);
        app.wait_for(cx, expected, |desktop, _| {
            let group = &desktop.groups[Area::Terminal as usize];
            group.tabs.len() == count
                && group
                    .tabs
                    .iter()
                    .any(|tab| group.selected() == Some(tab.id) && tab.name == expected)
        });
    }
    assert_eq!(server.connections.load(Ordering::SeqCst), 1);
}

#[gpui_kit::test]
fn default_picker_and_new_tab_open_saved_profiles_in_the_current_area(cx: &mut TestAppContext) {
    let app = Fixture::new(cx);
    let server = app.runtime.block_on(TestServer::start(Behavior::Normal));
    let row = app.save_profile(&server, "example");
    for (area, control) in [(Area::Files, "remote-files"), (Area::Terminal, "ssh-view")] {
        app.click_when_visible(control, cx);
        app.window
            .update(cx, |_, window, cx| {
                window.render_frame(cx);
                assert!(window.try_find("connection-picker").is_some());
                assert!(window.try_find("files-connect").is_none());
                assert!(app.desktop.read(cx).groups[area as usize].tabs.is_empty());
            })
            .unwrap();
        app.click_when_visible(&row, cx);
        app.wait_for(
            cx,
            "saved connection to open from the default tab",
            |desktop, _| {
                let group = &desktop.groups[area as usize];
                group.tabs.len() == 1 && !group.showing_picker(0) && group.picker(0).is_none()
            },
        );
    }
    app.click_when_visible("new-tab", cx);
    app.click_when_visible(&row, cx);
    app.wait_for(cx, "second shell from tab bar", |desktop, _| {
        desktop.groups[Area::Terminal as usize].tabs.len() == 2
    });
    app.window
        .update(cx, |_, window, cx| {
            window.render_frame(cx);
            let tabs = &app.desktop.read(cx).groups[Area::Terminal as usize].tabs;
            let last = tabs.last().unwrap();
            let close = window.find(("close-session", last.id as usize)).bounds();
            let add = window.find("new-tab").bounds();
            let gap = add.left() - close.right();
            assert!(
                gap >= px(0.) && gap <= px(32.),
                "gap after last tab: {gap:?}"
            );
        })
        .unwrap();
    assert_eq!(server.connections.load(Ordering::SeqCst), 1);
}

#[gpui_kit::test]
fn window_close_checks_background_transfers(cx: &mut TestAppContext) {
    let app = Fixture::new(cx);
    let server = app
        .runtime
        .block_on(TestServer::start(Behavior::SilentRead));
    let directory = tempfile::tempdir().unwrap();
    cx.update(|cx| crate::settings::set_test_download_directory(directory.path(), cx));
    for name in ["left", "right"] {
        app.add(Area::Files, name, &server, cx);
        app.click_when_visible("/hello.bin", cx);
        app.click_when_visible("files-download", cx);
        crate::files_window::wait_for_transfer_signal(&server.read_started, &app.runtime, cx);
    }
    app.click_when_visible("ssh-view", cx);
    app.press("cmd-w", cx);
    let (title, detail) = cx
        .pending_prompt()
        .expect("window close should list both downloads");
    assert_eq!(title, tr("window-stop-operations"));
    assert!(
        detail.contains("left") && detail.contains("right"),
        "{detail}"
    );
    cx.simulate_prompt_answer(&tr("connection-cancel"));
    cx.run_until_parked();
    cx.update(|cx| {
        let tabs = &app.desktop.read(cx).groups[Area::Files as usize].tabs;
        assert_eq!(tabs.len(), 2);
        for tab in tabs {
            assert!(matches!(&tab.view, TabView::Files(view) if view.read(cx).busy_operation().is_some()));
        }
    });
    app.press("cmd-w", cx);
    cx.simulate_prompt_answer(&tr("tab-stop-close"));
    cx.run_until_parked();
    assert!(cx.update(|cx| cx.windows().is_empty()));
}

#[gpui_kit::test]
fn menu_connection_preserves_a_picker_waiting_for_credentials(cx: &mut TestAppContext) {
    let app = Fixture::new(cx);
    let server = app.runtime.block_on(TestServer::start(Behavior::Normal));
    let config = server.config();
    let profile = crate::saved_connections::SavedConnection {
        id: uuid::Uuid::new_v4(),
        name: "awaiting password".into(),
        host: config.host,
        username: config.username,
        port: config.port,
        fingerprint: String::new(),
        private_key: None,
        remember_password: false,
    };
    app.store.save(&profile, None).unwrap();
    app.click_when_visible("new-tab", cx);
    app.click_when_visible(&format!("profile-{}", profile.id), cx);
    app.press("cmd-n", cx);
    app.start(Origin::Dialog, "new shell", request(&server), cx);
    app.wait_for(cx, "menu session", |desktop, _| {
        desktop.groups[Area::Terminal as usize].tabs.len() == 1
    });
    app.click_when_visible("new-tab", cx);
    app.window
        .update(cx, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.find("picker-password").visible());
        })
        .unwrap();
}

#[gpui_kit::test]
fn help_menu_opens_project_pages(cx: &mut TestAppContext) {
    cx.update(init_app);
    let menu = cx.update(|cx| {
        cx.get_menus()
            .unwrap()
            .into_iter()
            .find(|menu| menu.name.as_ref() == "Help")
            .expect("Help menu")
    });
    assert_eq!(menu.items.len(), 2);
    for (item, (label, url)) in menu.items.iter().zip([
        (
            "Check for Updates…",
            "https://github.com/aurora-lch/ITerm/releases",
        ),
        (
            "Report a Bug…",
            "https://github.com/aurora-lch/ITerm/issues/new",
        ),
    ]) {
        let gpui_kit::OwnedMenuItem::Action { name, action, .. } = item else {
            panic!("expected a Help action");
        };
        assert_eq!(name, label);
        cx.update(|cx| cx.dispatch_action(action.as_ref()));
        assert_eq!(cx.opened_url().as_deref(), Some(url));
    }
}

#[gpui_kit::test]
fn windows_help_menu_opens_from_the_workspace(cx: &mut TestAppContext) {
    use gpui_kit::{
        MouseButton, PlatformInfo, PlatformTarget,
        test::{TestEventExt, TestQueryExt},
    };

    cx.set_platform_info(PlatformInfo {
        os: OperatingSystem::Windows,
        target: PlatformTarget::Native,
    });
    cx.update(init_app);
    let runtime = Builder::new_current_thread().enable_all().build().unwrap();
    let (window, _) = cx.update(|cx| {
        gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                Desktop::new(
                    runtime.handle().clone(),
                    Err("No test store.".into()),
                    window,
                    cx,
                )
            })
        })
        .unwrap()
    });
    window
        .update(cx, |_, window, cx| {
            window.render_frame(cx);
            window.press("escape", cx);
        })
        .unwrap();
    let workspace_focus = window
        .update(cx, |_, window, cx| {
            window.render_frame(cx);
            let workspace_focus = window.focused(cx).unwrap();
            let help = window.find_by_label("Help").bounds().center();
            window.pointer_move(help, None, cx);
            window.pointer_down(help, MouseButton::Left, cx);
            window.pointer_up(help, MouseButton::Left, cx);
            let commands = window.find_all_by_role(gpui_kit::Role::MenuItem);
            assert_eq!(commands.len(), 2);
            for (command, label) in commands.iter().zip(["Check for Updates…", "Report a Bug…"])
            {
                // The cursor-bearing content must cover the complete clickable row.
                assert_eq!(window.find_by_label(label).bounds(), command.bounds());
            }
            let view = window.find_by_label("View").bounds().center();
            window.pointer_move(view, None, cx);
            assert!(
                window
                    .within("popup-menu")
                    .find_by_label("Terminal")
                    .visible()
            );
            window.press("right", cx);
            assert!(window.find_by_label("Check for Updates…").visible());
            window.press("escape", cx);
            workspace_focus
        })
        .unwrap();
    window
        .update(cx, |_, window, cx| {
            window.render_frame(cx);
            let help = window.find_by_label("Help").bounds().center();
            assert!(window.try_find("popup-menu").is_none());
            assert_eq!(window.focused(cx), Some(workspace_focus));
            window.pointer_move(help, None, cx);
            window.pointer_down(help, MouseButton::Left, cx);
            window.pointer_up(help, MouseButton::Left, cx);
            let report = window.find_by_label("Report a Bug…").bounds().center();
            window.pointer_down(report, MouseButton::Left, cx);
            window.pointer_up(report, MouseButton::Left, cx);
        })
        .unwrap();
    assert_eq!(
        cx.opened_url().as_deref(),
        Some("https://github.com/aurora-lch/ITerm/issues/new")
    );
}

#[gpui_kit::test]
fn new_tab_scrolls_into_reach_after_overflowing_file_tabs(cx: &mut TestAppContext) {
    use gpui_kit::{ScrollDelta, point};
    let app = Fixture::new(cx);
    cx.simulate_window_resize(app.window, size(px(640.), px(480.)));
    let server = app.runtime.block_on(TestServer::start(Behavior::Normal));
    let mut ids = Vec::new();
    for _ in 0..6 {
        ids.push(app.add(Area::Files, "Saved production connection", &server, cx));
    }
    app.window
        .update(cx, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.find("new-tab").bounds().left() >= window.viewport_size().width);
            window.scroll(
                ("close-session", ids[0] as usize),
                ScrollDelta::Pixels(point(px(-1800.), px(0.))),
                cx,
            );
            window.render_frame(cx);
            let add = window.find("new-tab").bounds();
            let last = window.find(("close-session", ids[5] as usize)).bounds();
            assert!(add.left() >= last.right() && add.right() <= window.viewport_size().width);
            window.click("new-tab", cx);
        })
        .unwrap();
    cx.update(|cx| assert!(app.desktop.read(cx).groups[Area::Files as usize].showing_picker(0)));
}

fn pane_id(tab: u64) -> (&'static str, usize) {
    ("session-pane", tab as usize)
}

impl Fixture {
    fn drag_tab_to_edge(
        &self,
        name: &str,
        target: u64,
        x_fraction: f32,
        y_fraction: f32,
        cx: &mut TestAppContext,
    ) {
        self.drag_tab(name, pane_id(target), x_fraction, y_fraction, cx);
    }

    fn drag_tab(
        &self,
        name: &str,
        target: impl Into<gpui_kit::ElementId>,
        x_fraction: f32,
        y_fraction: f32,
        cx: &mut TestAppContext,
    ) {
        use gpui_kit::{MouseButton, point, test::TestEventExt};
        self.window
            .update(cx, |_, window, cx| {
                window.render_frame(cx);
                let from = window.find_by_label(name).bounds().center();
                let pane = window.find(target).bounds();
                let to = point(
                    pane.left() + pane.size.width * x_fraction,
                    pane.top() + pane.size.height * y_fraction,
                );
                window.pointer_move(from, None, cx);
                window.pointer_down(from, MouseButton::Left, cx);
                // Cross the drag threshold over the tab before entering the pane.
                window.pointer_move(point(from.x + px(8.), from.y), Some(MouseButton::Left), cx);
                window.pointer_move(to, Some(MouseButton::Left), cx);
                window.pointer_up(to, MouseButton::Left, cx);
            })
            .unwrap();
        cx.run_until_parked();
    }

    fn terminal_pane_bounds(
        &self,
        tab: u64,
        cx: &mut TestAppContext,
    ) -> gpui_kit::Bounds<gpui_kit::Pixels> {
        self.window
            .update(cx, |_, window, cx| {
                window.render_frame(cx);
                window.find(pane_id(tab)).bounds()
            })
            .unwrap()
    }
}

#[gpui_kit::test]
fn dragging_an_inactive_terminal_tab_splits_and_resizes_two_existing_shells(
    cx: &mut TestAppContext,
) {
    use gpui_kit::{MouseButton, point, test::TestEventExt};
    let app = Fixture::new(cx);
    cx.simulate_window_resize(app.window, size(px(1024.), px(700.)));
    let server = app.runtime.block_on(TestServer::start(Behavior::Nested));
    let file = app.add(Area::Files, "Files", &server, cx);
    app.click_when_visible("/nested", cx);
    let left = app.add(Area::Terminal, "First", &server, cx);
    let original = app.terminal_pane_bounds(left, cx);
    app.wait_for(cx, "first shell to report its full-width PTY", |_, _| {
        !server.resizes.lock().unwrap().is_empty()
    });
    let (full_columns, _) = *server.resizes.lock().unwrap().values().next().unwrap();
    let right = app.add(Area::Terminal, "Second", &server, cx);
    let entities = |desktop: &Desktop| {
        desktop.groups[Area::Terminal as usize]
            .tabs
            .iter()
            .map(|tab| {
                let TabView::Terminal(view) = &tab.view else {
                    panic!("expected terminal");
                };
                (tab.id, view.entity_id())
            })
            .collect::<Vec<_>>()
    };
    let previous = cx.update(|cx| entities(app.desktop.read(cx)));
    app.drag_tab_to_edge("First", right, 0.08, 0.5, cx);
    let left_bounds = app.terminal_pane_bounds(left, cx);
    let right_bounds = app.terminal_pane_bounds(right, cx);
    assert!(left_bounds.right() <= right_bounds.left());
    assert_eq!(left_bounds.left(), original.left());
    assert_eq!(right_bounds.right(), original.right());
    assert_eq!(cx.update(|cx| entities(app.desktop.read(cx))), previous);
    assert_eq!(server.connections.load(Ordering::SeqCst), 1);

    // Both shells must receive a narrower PTY before the divider moves.
    app.wait_for(cx, "both remote PTYs to fit the split", |_, _| {
        let sizes = server.resizes.lock().unwrap();
        sizes.len() == 2
            && sizes
                .values()
                .all(|(cols, _)| *cols > 2 && *cols < full_columns)
    });
    let before = server.resizes.lock().unwrap().clone();
    let manager = cx.update(|cx| app.desktop.read(cx).manager.clone());
    let probe = app
        .runtime
        .block_on(manager.open_sftp(manager.connections()[0].id))
        .unwrap();
    let divider = point(
        (left_bounds.right() + right_bounds.left()) / 2.,
        left_bounds.center().y,
    );
    app.window
        .update(cx, |_, window, cx| {
            window.pointer_move(divider, None, cx);
            window.pointer_down(divider, MouseButton::Left, cx);
        })
        .unwrap();
    for dx in [32., 64., 96.] {
        app.window
            .update(cx, |_, window, cx| {
                window.pointer_move(
                    point(divider.x + px(dx), divider.y),
                    Some(MouseButton::Left),
                    cx,
                );
                window.render_frame(cx);
                assert_eq!(window.find(pane_id(left)).bounds(), left_bounds);
                assert_eq!(window.find(pane_id(right)).bounds(), right_bounds);
                let guide = window.find("session-resize-guide").bounds();
                assert!((guide.center().x - (divider.x + px(dx))).abs() <= px(1.));
            })
            .unwrap();
        cx.run_until_parked();
        // Round-trip a request on the same transport so any queued PTY updates
        // have time to reach the server while the divider is still held.
        app.runtime.block_on(probe.canonicalize(".")).unwrap();
        assert_eq!(*server.resizes.lock().unwrap(), before);
    }
    app.window
        .update(cx, |_, window, cx| {
            window.pointer_up(point(divider.x + px(96.), divider.y), MouseButton::Left, cx);
            window.render_frame(cx);
        })
        .unwrap();
    assert!(app.terminal_pane_bounds(left, cx).size.width > left_bounds.size.width + px(48.));
    assert!(app.terminal_pane_bounds(right, cx).size.width < right_bounds.size.width - px(48.));
    app.wait_for(cx, "both shells to acknowledge divider resize", |_, _| {
        let resized = server.resizes.lock().unwrap();
        let growing = before
            .iter()
            .any(|(id, (cols, rows))| resized[id].0 > *cols && resized[id].1 == *rows);
        let shrinking = before
            .iter()
            .any(|(id, (cols, rows))| resized[id].0 < *cols && resized[id].1 == *rows);
        growing && shrinking
    });

    app.window
        .update(cx, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("session-resize-guide").is_none());
        })
        .unwrap();

    for (id, title) in [(left, "left shell"), (right, "right shell")] {
        app.window
            .update(cx, |_, window, cx| {
                window.click(pane_id(id), cx);
                let group = &app.desktop.read(cx).groups[Area::Terminal as usize];
                assert_eq!(group.selected(), Some(id));
                let TabView::Terminal(view) =
                    &group.tabs.iter().find(|tab| tab.id == id).unwrap().view
                else {
                    unreachable!()
                };
                assert!(view.focus_handle(cx).is_focused(window));
                // The fixture echoes input, including this terminal-title control sequence.
                cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(format!(
                    "\x1b]2;{title}\x07"
                )));
            })
            .unwrap();
        app.press("cmd-v", cx);
        app.wait_for(cx, "input to reach the selected shell", |desktop, cx| {
            let tab = desktop.groups[Area::Terminal as usize].tabs.iter().find(|tab| tab.id == id).unwrap();
            matches!(&tab.view, TabView::Terminal(view) if view.read(cx).shell_title() == Some(title))
        });
    }

    app.click_when_visible("remote-files", cx);
    app.window
        .update(cx, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find(pane_id(left)).is_none());
            assert_eq!(window.find("/nested").selected(), Some(true));
            assert_eq!(
                app.desktop.read(cx).groups[Area::Files as usize].selected(),
                Some(file)
            );
        })
        .unwrap();
    app.click_when_visible("ssh-view", cx);
    app.window
        .update(cx, |_, window, cx| {
            window.click(("close-session", right as usize), cx)
        })
        .unwrap();
    cx.simulate_prompt_answer(&tr("tab-close"));
    app.wait_for(
        cx,
        "neighbor to remain after closing one pane",
        |desktop, _| {
            let group = &desktop.groups[Area::Terminal as usize];
            group.tabs.len() == 1 && group.selected() == Some(left)
        },
    );
    assert_eq!(app.terminal_pane_bounds(left, cx), original);
    assert_eq!(server.connections.load(Ordering::SeqCst), 1);
}

#[gpui_kit::test]
fn dropping_a_terminal_tab_positions_it_at_the_requested_pane_edge(cx: &mut TestAppContext) {
    let app = Fixture::new(cx);
    let server = app.runtime.block_on(TestServer::start(Behavior::Normal));
    for (name, x, y) in [
        ("Top", 0.5, 0.08),
        ("Bottom", 0.5, 0.92),
        ("Right", 0.92, 0.5),
    ] {
        let dragged = app.add(Area::Terminal, name, &server, cx);
        let target = app.add(Area::Terminal, "Target", &server, cx);
        app.drag_tab_to_edge(name, target, x, y, cx);
        let a = app.terminal_pane_bounds(dragged, cx);
        let b = app.terminal_pane_bounds(target, cx);
        if x > 0.5 {
            assert!(a.left() >= b.right() && a.top() == b.top());
        } else if y < 0.5 {
            assert!(a.bottom() <= b.top() && a.left() == b.left());
        } else {
            assert!(a.top() >= b.bottom() && a.left() == b.left());
        }
        for id in [dragged, target] {
            app.close(Area::Terminal, id, cx);
            cx.simulate_prompt_answer(&tr("tab-close"));
            cx.run_until_parked();
        }
    }
}

#[gpui_kit::test]
fn escape_ends_a_divider_gesture_while_the_mouse_is_still_down(cx: &mut TestAppContext) {
    use gpui_kit::{MouseButton, point, test::TestEventExt};
    let app = Fixture::new(cx);
    let server = app.runtime.block_on(TestServer::start(Behavior::Normal));
    let left = app.add(Area::Terminal, "Left", &server, cx);
    let right = app.add(Area::Terminal, "Right", &server, cx);
    app.drag_tab_to_edge("Left", right, 0.08, 0.5, cx);
    cx.update(|cx| cx.set_reduce_motion(true));

    for moved in [false, true] {
        let a = app.terminal_pane_bounds(left, cx);
        let b = app.terminal_pane_bounds(right, cx);
        let start = point((a.right() + b.left()) / 2., a.center().y);
        app.window
            .update(cx, |_, window, cx| {
                window.pointer_move(start, None, cx);
                window.pointer_down(start, MouseButton::Left, cx);
                if moved {
                    for dx in [10., 40.] {
                        window.pointer_move(
                            start + point(px(dx), px(0.)),
                            Some(MouseButton::Left),
                            cx,
                        );
                    }
                }
            })
            .unwrap();
        app.window
            .update(cx, |_, window, cx| {
                window.render_frame(cx);
                assert!(
                    window.try_find("session-resize-guide").is_some(),
                    "the preview should be present before Escape (moved={moved})"
                );
                window.press("escape", cx);
            })
            .unwrap();
        let stopped = app.terminal_pane_bounds(left, cx);
        assert_eq!(
            stopped, a,
            "Escape discards the uncommitted divider position"
        );
        app.window
            .update(cx, |_, window, cx| {
                window.render_frame(cx);
                assert!(window.try_find("session-resize-guide").is_none());
                let end = start + point(px(90.), px(0.));
                window.pointer_move(end, Some(MouseButton::Left), cx);
                window.pointer_up(end, MouseButton::Left, cx);
            })
            .unwrap();
        assert_eq!(app.terminal_pane_bounds(left, cx), stopped);
    }
}

#[gpui_kit::test]
fn vertical_divider_commits_the_mouse_up_position(cx: &mut TestAppContext) {
    use gpui_kit::{MouseButton, point, test::TestEventExt};

    let app = Fixture::new(cx);
    let server = app.runtime.block_on(TestServer::start(Behavior::Normal));
    let top = app.add(Area::Terminal, "Top", &server, cx);
    let bottom = app.add(Area::Terminal, "Bottom", &server, cx);
    app.drag_tab_to_edge("Top", bottom, 0.5, 0.08, cx);
    let a = app.terminal_pane_bounds(top, cx);
    let b = app.terminal_pane_bounds(bottom, cx);
    let group = cx.update(|cx| {
        app.desktop.read(cx).groups[Area::Terminal as usize]
            .split
            .pane_for(bottom)
            .unwrap()
    });
    let leaf = app
        .window
        .update(cx, |_, w, _| {
            w.find(("session-leaf", group as usize)).bounds()
        })
        .unwrap();
    let at = point(a.center().x, (a.bottom() + leaf.top()) / 2.);
    for delta in [0., 48.] {
        app.window
            .update(cx, |_, w, cx| {
                w.pointer_move(at, None, cx);
                w.pointer_down(at, MouseButton::Left, cx);
                if delta > 0. {
                    w.pointer_move(at + point(px(0.), px(20.)), Some(MouseButton::Left), cx);
                    assert_eq!(w.find(pane_id(top)).bounds(), a);
                    assert_eq!(w.find(pane_id(bottom)).bounds(), b);
                    assert!(
                        (w.find("session-resize-guide").bounds().center().y - at.y - px(20.)).abs()
                            <= px(1.)
                    );
                }
                w.pointer_up(at + point(px(0.), px(delta)), MouseButton::Left, cx);
            })
            .unwrap();
        assert!(
            (app.terminal_pane_bounds(top, cx).bottom() - a.bottom() - px(delta)).abs() <= px(1.)
        );
        assert!((app.terminal_pane_bounds(bottom, cx).top() - b.top() - px(delta)).abs() <= px(1.));
    }
}

#[gpui_kit::test]
fn resizing_the_sidebar_keeps_navigation_labels_accessible(cx: &mut TestAppContext) {
    let app = Fixture::new(cx);
    for (theme, width, scale, expanded) in [
        (ThemePreference::Light, 1080., 16., true),
        (ThemePreference::Dark, 640., 16., false),
        (ThemePreference::Nord, 1080., 22., false),
        (ThemePreference::Nord, 1080., 16., true),
    ] {
        cx.update(|cx| {
            theme.apply(None, cx);
            gpui_kit::component::Theme::update(cx, |theme| theme.font_size = px(scale));
        });

        cx.simulate_window_resize(app.window, size(px(width), px(600.)));
        cx.run_until_parked();
        app.window
            .update(cx, |_, window, cx| {
                window.render_frame(cx);
                let button = window.find("remote-files");
                let label = tr("sidebar-files");
                assert_eq!(button.label(), Some(label.as_str()));
                assert_eq!(
                    button.bounds().size.width > window.rem_size() * 4.,
                    expanded
                );
            })
            .unwrap();
    }
}

#[gpui_kit::test]
fn sidebar_shortcuts_focus_filter_and_dismiss_the_narrow_panel(cx: &mut TestAppContext) {
    use gpui_kit::component::ThemeMode;
    let app = Fixture::new(cx);
    let directory = Some(app._directory.path().to_owned());
    cx.update(|cx| {
        let state = DesktopState::load(directory.clone());
        state.save_theme(ThemePreference::Light).unwrap();
        cx.set_global(state);
        ThemePreference::Light.apply(None, cx);
    });
    cx.simulate_window_resize(app.window, size(px(640.), px(480.)));
    app.click_when_visible("toggle-sidebar", cx);
    assert!(cx.update(|cx| app.desktop.read(cx).sidebar_open));
    app.press("escape", cx);
    assert!(!cx.update(|cx| app.desktop.read(cx).sidebar_open));
    let mac = cx.update(|cx| cx.platform_info().os == OperatingSystem::Mac);
    app.press(if mac { "cmd-k" } else { "ctrl-shift-k" }, cx);
    app.window
        .update(cx, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.find("sidebar-filter").visible());
            assert!(
                app.desktop
                    .read(cx)
                    .filter
                    .focus_handle(cx)
                    .is_focused(window)
            );
            assert!(window.try_find("toggle-theme").is_none());
            window.input("web", cx);
        })
        .unwrap();
    app.press("escape", cx);
    cx.update(|cx| {
        let desktop = app.desktop.read(cx);
        assert!(!desktop.sidebar_open);
        assert!(desktop.filter.read(cx).value().is_empty());
        assert_eq!(cx.theme().mode, ThemeMode::Light);
    });
    assert_eq!(
        DesktopState::load(directory).theme(),
        ThemePreference::Light
    );
}

#[gpui_kit::test]
fn appearance_changes_restore_the_desktop_palette(cx: &mut TestAppContext) {
    use gpui_kit::component::{Theme, ThemeMode};
    let assert_palette = |cx: &App, mode| {
        let (background, primary) = match mode {
            ThemeMode::Light => (0xffffff, 0x5943c4),
            ThemeMode::Dark => (0x15161d, 0xb4a5ff),
        };
        let theme = cx.theme();
        assert_eq!(theme.mode, mode);
        assert_eq!(theme.background, gpui_kit::rgb(background).into());
        assert_eq!(theme.primary, gpui_kit::rgb(primary).into());
        let (rail, bar) = match mode {
            ThemeMode::Light => (0xf2f3f8, 0xf5f6fa),
            ThemeMode::Dark => (0x191a22, 0x1c1d26),
        };
        assert_eq!(
            theme.tokens.sidebar.background.as_solid(),
            Some(gpui_kit::rgb(rail).into())
        );
        assert_eq!(theme.tab_bar, gpui_kit::rgb(bar).into());
    };

    cx.update(init_app);
    cx.update(|cx| {
        assert_palette(cx, cx.window_appearance().into());
        for mode in [ThemeMode::Light, ThemeMode::Dark, ThemeMode::Light] {
            Theme::change(mode, None, cx);
            assert_palette(cx, mode);
        }
    });
}

fn right_click_terminal(app: &Fixture, tab: u64, cx: &mut TestAppContext) {
    use gpui_kit::{MouseButton, test::TestEventExt};
    app.window
        .update(cx, |_, window, cx| {
            window.render_frame(cx);
            let position = window.find(pane_id(tab)).bounds().center();
            window.pointer_move(position, None, cx);
            window.pointer_down(position, MouseButton::Right, cx);
            window.pointer_up(position, MouseButton::Right, cx);
        })
        .unwrap();
    cx.run_until_parked();
}

#[gpui_kit::test]
fn ssh_context_menu_opens_files_on_the_authenticated_transport(cx: &mut TestAppContext) {
    let app = Fixture::new(cx);
    let server = app.runtime.block_on(TestServer::start(Behavior::Nested));
    let tab = app.add(Area::Terminal, "unsaved", &server, cx);
    for (index, (report, title, expected_file)) in [
        ("", "no directory", "/hello.bin"),
        // Debian's default Bash prompt sets the xterm title after cd.
        (
            "",
            "tester@shell-internal-name: /nested",
            "/nested/inside.bin",
        ),
        (
            "",
            "tester@shell-internal-name: ~/nested",
            "/nested/inside.bin",
        ),
        (
            "\r\x1b[2Ktester@host:/nested$ ",
            "plain prompt",
            "/nested/inside.bin",
        ),
        ("\r\x1b[2K", "editor", "/hello.bin"),
        (
            "\x1b]7;file://shell-internal-name/nested\x07",
            "tester@host: /",
            "/nested/inside.bin",
        ),
        ("\x1b]7;file:///missing\x07", "missing", "/hello.bin"),
    ]
    .into_iter()
    .enumerate()
    {
        let count = index + 1;
        app.click_when_visible("ssh-view", cx);
        app.window
            .update(cx, |_, window, cx| {
                window.render_frame(cx);
                // The loopback SSH shell echoes these bytes through the real output parser.
                window.click(pane_id(tab), cx);
                cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(format!(
                    "{report}\x1b]0;{title}\x07"
                )));
            })
            .unwrap();
        app.press("cmd-v", cx);
        app.wait_for(cx, title, |desktop, cx| {
            matches!(&desktop.groups[Area::Terminal as usize].tabs[0].view,
                TabView::Terminal(view) if view.read(cx).shell_title() == Some(title))
        });
        right_click_terminal(&app, tab, cx);
        app.click_when_visible("terminal-open-files-here", cx);
        app.wait_for(cx, "sibling SFTP tab", |desktop, _| {
            desktop.area == Some(Area::Files)
                && desktop.groups[Area::Files as usize].tabs.len() == count
        });
        app.click_when_visible(expected_file, cx);
        if title == "no directory" {
            app.window
                .update(cx, |_, window, cx| {
                    window.render_frame(cx);
                    assert_eq!(
                        window.find("files-status").label(),
                        Some(tr("files-shell-directory-unknown").as_str())
                    );
                })
                .unwrap();
        }
        if title == "missing" {
            app.window
                .update(cx, |_, window, cx| {
                    window.render_frame(cx);
                    assert!(
                        window
                            .find("files-status")
                            .label()
                            .unwrap()
                            .contains("/missing")
                    );
                })
                .unwrap();
        }
    }
    assert_eq!(server.connections.load(Ordering::SeqCst), 1);
    assert_eq!(server.password_attempts.load(Ordering::SeqCst), 1);
}

#[gpui_kit::test]
fn reconnecting_preserves_the_session_name_and_tab_count(cx: &mut TestAppContext) {
    let app = Fixture::new(cx);
    let server = app.runtime.block_on(TestServer::start(Behavior::Normal));
    app.add(Area::Terminal, "Build server", &server, cx);
    app.add(Area::Files, "Artifacts", &server, cx);
    server.break_transport();
    app.wait_for(cx, "both tabs to disconnect", |desktop, cx| {
        desktop
            .groups
            .iter()
            .all(|group| !group.tabs[0].view.online(cx))
    });
    for (area, name, button) in [
        (Area::Files, "Artifacts", "files-reconnect"),
        (Area::Terminal, "Build server", "reconnect-terminal"),
    ] {
        if area == Area::Terminal {
            app.click_when_visible("ssh-view", cx);
        }
        app.click_when_visible(button, cx);
        app.click_when_visible("picker-password", cx);
        app.window
            .update(cx, |_, window, cx| window.input("secret", cx))
            .unwrap();
        app.click_when_visible("connect-profile", cx);
        app.wait_for(cx, "reconnected tab", |desktop, cx| {
            let group = &desktop.groups[area as usize];
            group.tabs.len() == 1
                && group.tabs[0].view.online(cx)
                && !group.showing_picker(group.active_pane)
        });
        cx.update(|cx| {
            assert_eq!(
                app.desktop.read(cx).groups[area as usize].tabs[0].name,
                name
            )
        });
    }
}
