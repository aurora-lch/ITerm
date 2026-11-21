use std::{cell::Cell, time::Duration};

use gpui_kit::{
    App, Context, Entity, Focusable, KeyBinding, Menu, MenuItem, OperatingSystem, Subscription,
    TitlebarOptions, Window, WindowBounds, WindowOptions, actions,
    component::{ActiveTheme, Theme, WindowExt},
    div,
    prelude::*,
    px, size,
};
use tokio::runtime::{Builder, Handle};

use crate::{
    connection::connection_address,
    connection_dialog::{ConnectionDialog, DialogEvent},
    files_window::FilesWindow,
    i18n::{component_locale, tr, tr_args},
    saved_connections::ConnectionStore,
    terminal_view::{
        CopySelection, Notice, Paste, SendBacktab, SendTab, ShowFiles, ShowSettings, ShowTerminal,
        TerminalView,
    },
    windows_menu::WindowsMenuBar,
};

actions!(
    desktop,
    [Quit, CloseWindow, NewConnection, CheckForUpdates, ReportBug]
);

pub(crate) fn init_app(cx: &mut App) {
    let locale = component_locale();
    gpui_kit::component::set_locale(locale);
    gpui_kit::base::LayoutDirection::from_locale(locale).set_global(cx);
    // Root layers paint in registration order, behind the kit's modal surfaces.
    crate::dialog_backdrop::init(cx);
    gpui_kit::init(cx);
    FilesWindow::bind_keys(cx);
    let (terminal_key, files_key, settings_key) = if cx.platform_info().os == OperatingSystem::Mac {
        ("cmd-1", "cmd-2", "cmd-,")
    } else {
        ("alt-t", "alt-f", "ctrl-,")
    };
    cx.bind_keys([
        KeyBinding::new(terminal_key, ShowTerminal, Some("SshWorkspace")),
        KeyBinding::new(files_key, ShowFiles, Some("SshWorkspace")),
        KeyBinding::new(settings_key, ShowSettings, Some("SshWorkspace")),
        KeyBinding::new("cmd-q", Quit, None),
        KeyBinding::new("cmd-w", CloseWindow, None),
        KeyBinding::new("cmd-n", NewConnection, None),
        KeyBinding::new("cmd-c", CopySelection, Some("Terminal")),
        KeyBinding::new("cmd-v", Paste, Some("Terminal")),
        KeyBinding::new("tab", SendTab, Some("Terminal && connected")),
        KeyBinding::new("shift-tab", SendBacktab, Some("Terminal && connected")),
    ]);
    cx.on_action(|_: &Quit, cx| cx.quit());
    cx.on_action(|_: &CloseWindow, cx| {
        if let Some(window) = cx.active_window() {
            cx.defer(move |cx| {
                let _ = window.update(cx, |root, window, cx| {
                    let panel = root
                        .downcast::<gpui_kit::base::Root>()
                        .ok()
                        .and_then(|root| {
                            let view = root.read(cx).view().clone();
                            if let Ok(desktop) = view.clone().downcast::<Desktop>() {
                                desktop.read(cx).terminal.read(cx).files_panel.clone()
                            } else {
                                view.downcast::<FilesWindow>().ok()
                            }
                        });
                    if let Some(panel) = panel {
                        panel.update(cx, |files, cx| files.request_close(window, cx));
                    } else {
                        window.remove_window();
                    }
                });
            });
        }
    });
    cx.on_action(|_: &CheckForUpdates, cx| {
        cx.open_url("https://github.com/aurora-lch/ITerm/releases")
    });
    cx.on_action(|_: &ReportBug, cx| cx.open_url("https://github.com/aurora-lch/ITerm/issues/new"));
    cx.set_menus(vec![
        Menu {
            name: "ITerm".into(),
            disabled: false,
            items: vec![
                MenuItem::action(tr("menu-new"), NewConnection),
                MenuItem::action(tr("menu-close"), CloseWindow),
                MenuItem::separator(),
                MenuItem::action(tr("menu-quit"), Quit),
            ],
        },
        Menu {
            name: tr("menu-view").into(),
            disabled: false,
            items: vec![
                MenuItem::action(tr("sidebar-terminal"), ShowTerminal),
                MenuItem::action(tr("sidebar-files"), ShowFiles),
                MenuItem::action(tr("settings-title"), ShowSettings),
            ],
        },
        Menu::new(tr("menu-help")).items([
            MenuItem::action(tr("menu-check-updates"), CheckForUpdates),
            MenuItem::action(tr("menu-report-bug"), ReportBug),
        ]),
    ]);
}

pub fn run() {
    let runtime = Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("failed to start SSH runtime");
    let handle = runtime.handle().clone();
    let connections = ConnectionStore::from_home();
    gpui_kit::application()
        .with_assets(gpui_kit::assets::AllAssets)
        .run(move |cx: &mut App| {
            init_app(cx);
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::centered(size(px(1080.), px(720.)), cx)),
                    window_min_size: Some(size(px(640.), px(480.))),
                    titlebar: Some(TitlebarOptions {
                        title: Some(tr_args("terminal-window-title", &[("title", "SSH")]).into()),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                cx,
                |window, cx| cx.new(|cx| Desktop::new(handle.clone(), connections, window, cx)),
            )
            .expect("failed to open ITerm window");
            cx.activate(true);
        });
    // Window release cancels its bridge; let managed shutdown finish before
    // retiring Tokio. Never block the UI thread on network operations.
    runtime.shutdown_timeout(Duration::from_secs(2));
}

struct Desktop {
    menu_bar: Option<Entity<WindowsMenuBar>>,
    terminal: Entity<TerminalView>,
    connections: Result<ConnectionStore, String>,
    form: Option<Entity<ConnectionDialog>>,
    _terminal_subscription: Subscription,
    _form_subscription: Option<Subscription>,
}

impl Desktop {
    fn new(
        runtime: Handle,
        connections: Result<ConnectionStore, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Theme::sync_system_appearance(Some(window), cx);
        window
            .observe_window_appearance(|window, cx| {
                Theme::sync_system_appearance(Some(window), cx);
            })
            .detach();
        let terminal = cx.new(|cx| TerminalView::new(runtime, cx));
        cx.focus_view(&terminal, window);
        let subscription = cx.subscribe_in(
            &terminal,
            window,
            |this, terminal, notice, window, cx| match notice {
                Notice::ConfirmHostKey(prompt) => {
                    if let Some(form) = &this.form {
                        form.update(cx, |form, cx| {
                            form.host_key = Some(prompt.clone());
                            cx.notify();
                        });
                    }
                }
                Notice::Connected => {
                    if this.form.is_some() {
                        let focus = terminal.focus_handle(cx);
                        this.dismiss_connection(window, cx);
                        window.defer(cx, move |window, cx| {
                            focus.focus(window, cx);
                        });
                    }
                }
                Notice::Failed(error) => {
                    if let Some(form) = &this.form {
                        form.update(cx, |form, cx| {
                            form.host_key = None;
                            form.busy = false;
                            form.error = Some(error.clone());
                            cx.notify();
                        });
                    }
                }
                Notice::Ended => {
                    if let Some(form) = &this.form {
                        form.update(cx, |form, cx| {
                            form.host_key = None;
                            form.busy = false;
                            cx.notify();
                        });
                    }
                }
            },
        );
        cx.defer_in(window, |this, window, cx| this.open_connection(window, cx));
        Self {
            menu_bar: (cx.platform_info().os == OperatingSystem::Windows)
                .then(|| WindowsMenuBar::new(cx)),
            terminal,
            connections,
            form: None,
            _terminal_subscription: subscription,
            _form_subscription: None,
        }
    }

    fn open_connection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_dialog(cx) {
            return;
        }
        let form = cx.new(|cx| ConnectionDialog::new(self.connections.clone(), window, cx));
        self._form_subscription = Some(cx.subscribe_in(
            &form,
            window,
            |this, form, event: &DialogEvent, window, cx| {
                if matches!(event, DialogEvent::Cancel) {
                    this.dismiss_connection(window, cx);
                    return;
                }
                let request = form.update(cx, |form, _| form.request.take());
                if let Some(request) = request {
                    let config = &request.config;
                    let address = connection_address(&config.username, &config.host, config.port);
                    window.set_window_title(&tr_args(
                        "terminal-window-title",
                        &[("title", &address)],
                    ));
                    this.terminal
                        .update(cx, |terminal, cx| terminal.connect(request, window, cx));
                }
            },
        ));
        self.form = Some(form.clone());
        let initial_focus = Cell::new(true);
        let title = tr("dialog-connect-title");
        crate::ui::open_dialog(window, cx, title, move |dialog, window, cx| {
            if initial_focus.replace(false) {
                form.update(cx, |form, cx| form.focus(window, cx));
            }
            let confirm_form = form.clone();
            let cancel_form = form.clone();
            dialog
                .centered()
                .width(px(480.))
                .overlay_closable(false)
                .child(form.clone())
                .footer(ConnectionDialog::footer(&form, cx))
                .on_ok(move |_, window, cx| {
                    confirm_form.update(cx, |form, cx| form.submit(window, cx));
                    false
                })
                .on_cancel(move |_, _, cx| {
                    cancel_form.update(cx, |_, cx| cx.emit(DialogEvent::Cancel));
                    false
                })
        });
    }

    fn dismiss_connection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(form) = self.form.take() {
            form.update(cx, |form, cx| form.dismiss(window, cx));
        }
        self._form_subscription = None;
        self.terminal.update(cx, |terminal, cx| {
            if terminal.connecting {
                terminal.disconnect(cx);
            }
        });
        window.defer(cx, |window, cx| window.close_dialog(cx));
    }
}

impl Render for Desktop {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .font_family(cx.theme().font_family.clone())
            .on_action(
                cx.listener(|this, _: &NewConnection, window, cx| this.open_connection(window, cx)),
            )
            .flex()
            .flex_col()
            .children(self.menu_bar.iter().map(|bar| {
                div()
                    .h_8()
                    .flex_shrink_0()
                    .bg(cx.theme().background)
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(bar.clone())
            }))
            .child(div().flex_1().min_h_0().child(self.terminal.clone()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{TestAppContext, test::TestWindowExt};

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
                        .find_by_label("SSH Terminal")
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
    fn reconnecting_from_files_restores_keyboard_focus_to_the_new_file_list(
        cx: &mut TestAppContext,
    ) {
        use crate::{
            connection::ConnectRequest,
            files_backend::server::{Behavior, DEADLINE, TestServer},
        };
        use iterm_core::ssh::Authentication;
        let runtime = Builder::new_current_thread().enable_all().build().unwrap();
        let server = runtime.block_on(TestServer::start(Behavior::Nested));
        cx.update(init_app);
        let (window, desktop) = cx.update(|cx| {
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
        let terminal = cx.update(|cx| desktop.read(cx).terminal.clone());
        window
            .update(cx, |_, window, cx| {
                window.render_frame(cx);
                window.press("escape", cx);
            })
            .unwrap();
        window
            .update(cx, |_, window, cx| {
                window.render_frame(cx);
                window.click("remote-files", cx);
                window.render_frame(cx);
                assert_eq!(window.find("files-connect").focused(), Some(true));
                window.press("enter", cx);
            })
            .unwrap();
        window
            .update(cx, |_, window, cx| {
                window.render_frame(cx);
                assert!(window.has_active_dialog(cx));
                terminal.update(cx, |this, cx| {
                    this.connect(
                        ConnectRequest {
                            config: server.config(),
                            auth: Authentication::Password("secret".into()),
                        },
                        window,
                        cx,
                    )
                });
            })
            .unwrap();
        let deadline = std::time::Instant::now() + DEADLINE;
        while cx.update(|cx| desktop.read(cx).form.is_some()) {
            assert!(
                std::time::Instant::now() < deadline,
                "SSH connection did not complete"
            );
            cx.run_until_parked();
            runtime.block_on(async { tokio::time::sleep(Duration::from_millis(2)).await });
        }
        window
            .update(cx, |_, window, cx| {
                window.render_frame(cx);
                let panel = terminal.read(cx).files_panel.as_ref().unwrap();
                assert!(panel.focus_handle(cx).is_focused(window));
            })
            .unwrap();
    }

    #[gpui_kit::test]
    fn command_w_closes_the_window_while_a_dialog_is_focused(cx: &mut TestAppContext) {
        let runtime = Builder::new_multi_thread().enable_all().build().unwrap();
        cx.update(init_app);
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
                window.activate_window();
                window.render_frame(cx);
                window.press("cmd-w", cx);
            })
            .unwrap();
        assert!(cx.update(|cx| cx.windows().is_empty()));
    }

    #[gpui_kit::test]
    fn cancel_button_dismisses_dialog_and_cancels_pending_connection(cx: &mut TestAppContext) {
        let runtime = Builder::new_multi_thread().enable_all().build().unwrap();
        cx.update(gpui_kit::init);
        let (window, desktop) = cx.update(|cx| {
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
                assert!(window.has_active_dialog(cx));
                // The cancel path must also tear down a pending attempt, even if
                // the window's programmatic close API does not invoke on_close.
                desktop
                    .read(cx)
                    .terminal
                    .clone()
                    .update(cx, |terminal, _| terminal.connecting = true);
                window.click("cancel-connection", cx);
            })
            .unwrap();
        // Emitted application events flush when the window update completes.
        window
            .update(cx, |_, window, cx| {
                assert!(!window.has_active_dialog(cx));
                assert!(!desktop.read(cx).terminal.read(cx).connecting);
                assert!(desktop.read(cx).form.is_none());
            })
            .unwrap();
    }

    #[gpui_kit::test]
    fn enter_validates_form_and_escape_dismisses_it(cx: &mut TestAppContext) {
        let runtime = Builder::new_multi_thread().enable_all().build().unwrap();
        cx.update(gpui_kit::init);
        let (window, desktop) = cx.update(|cx| {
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
                window.press("enter", cx);
            })
            .unwrap();
        window
            .update(cx, |_, window, cx| {
                assert!(window.has_active_dialog(cx));
                let form = desktop.read(cx).form.as_ref().unwrap().read(cx);
                assert!(form.error.is_some());
                assert!(!form.busy);
                window.press("escape", cx);
            })
            .unwrap();
        window
            .update(cx, |_, window, cx| {
                assert!(!window.has_active_dialog(cx));
                assert!(desktop.read(cx).form.is_none());
            })
            .unwrap();
    }
}
