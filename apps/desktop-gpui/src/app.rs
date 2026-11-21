mod divider;
mod split;
mod tabs;
#[cfg(test)]
mod tests;

use std::{cell::Cell, collections::HashMap, time::Duration};

use gpui_kit::{
    App, Context, Entity, Focusable, KeyBinding, Menu, MenuItem, OperatingSystem, PromptButton,
    PromptLevel, Subscription, Task, TitlebarOptions, Window, WindowBounds, WindowOptions, actions,
    component::{ActiveTheme, Theme, WindowExt},
    div,
    prelude::*,
    px, size,
};
use iterm_core::session::SessionManager;
use tokio::runtime::{Builder, Handle};

use split::SplitLayout;
use tabs::{Area, Group, PickerTab, SessionTab, TabView};

use crate::{
    connection::{ConnectRequest, connection_address},
    connection_dialog::{ConnectionDialog, DialogEvent},
    connection_picker::ConnectionPicker,
    files_window::FilesWindow,
    i18n::{component_locale, tr, tr_args},
    saved_connections::ConnectionStore,
    session::{FilesSession, FilesSessionEvent, HostKeyConfirmation},
    settings::SettingsPage,
    terminal_view::{
        CopySelection, Notice, Paste, SendBacktab, SendTab, ShowFiles, ShowSettings, ShowTerminal,
        ShowTransfers, TerminalView,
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
                    if let Ok(root) = root.downcast::<gpui_kit::base::Root>()
                        && let Ok(desktop) = root.read(cx).view().clone().downcast::<Desktop>()
                    {
                        desktop.update(cx, |view, cx| {
                            if view.can_close_window(window, cx) {
                                window.remove_window();
                            }
                        });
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
                MenuItem::action(tr("sidebar-transfers"), ShowTransfers),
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
    let manager = SessionManager::new();
    let shared_manager = manager.clone();
    let connections = ConnectionStore::from_home();
    gpui_kit::application()
        .with_assets(gpui_kit::assets::AllAssets)
        .run(move |cx: &mut App| {
            init_app(cx);
            let shutdown_runtime = handle.clone();
            let shutdown_manager = shared_manager.clone();
            cx.on_app_quit(move |_| {
                let manager = shutdown_manager.clone();
                let shutdown = shutdown_runtime.spawn(async move { manager.shutdown().await });
                async move {
                    let _ = shutdown.await;
                }
            })
            .detach();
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
                |window, cx| {
                    cx.new(|cx| {
                        Desktop::with_manager(
                            handle.clone(),
                            shared_manager,
                            connections,
                            window,
                            cx,
                        )
                    })
                },
            )
            .expect("failed to open ITerm window");
            cx.activate(true);
        });
    // The event loop has returned. Finish shared SSH shutdown before retiring Tokio.
    runtime.block_on(manager.shutdown());
    runtime.shutdown_timeout(Duration::from_secs(2));
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Origin {
    Dialog,
    Picker(Area, u64),
}

impl Origin {
    fn picker(area: Area, pane: u64) -> Self {
        Self::Picker(
            area,
            match area {
                Area::Terminal => pane,
                Area::Files => 0,
            },
        )
    }

    fn area(self) -> Area {
        match self {
            Self::Dialog => Area::Terminal,
            Self::Picker(area, _) => area,
        }
    }
}

struct Pending {
    origin: Origin,
    name: String,
    setup: Setup,
}

enum Setup {
    Terminal(Entity<TerminalView>, Subscription),
    Files { _task: Task<()> },
}

struct Desktop {
    menu_bar: Option<Entity<WindowsMenuBar>>,
    runtime: Handle,
    manager: SessionManager,
    connections: Result<ConnectionStore, String>,
    groups: [Group; 2],
    split: SplitLayout,
    active_terminal_pane: u64,
    dialog_pane: Option<u64>,
    area: Option<Area>,
    showing_transfers: bool,
    settings: Entity<SettingsPage>,
    pending: HashMap<u64, Pending>,
    next_id: u64,
    form: Option<Entity<ConnectionDialog>>,
    _form_subscription: Option<Subscription>,
    confirming_tab: Option<u64>,
    confirming_window: bool,
}

impl Desktop {
    #[cfg(test)]
    fn new(
        runtime: Handle,
        connections: Result<ConnectionStore, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::with_manager(runtime, SessionManager::new(), connections, window, cx)
    }

    fn with_manager(
        runtime: Handle,
        manager: SessionManager,
        connections: Result<ConnectionStore, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Theme::sync_system_appearance(Some(window), cx);
        window
            .observe_window_appearance(|window, cx| Theme::sync_system_appearance(Some(window), cx))
            .detach();
        cx.observe_window_activation(window, |desktop, window, cx| {
            if !window.is_window_active() {
                desktop.split.cancel_drag(window, cx);
                cx.notify();
            }
        })
        .detach();
        let desktop = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            desktop
                .update(cx, |desktop, cx| desktop.can_close_window(window, cx))
                .unwrap_or(true)
        });
        let mut this = Self {
            menu_bar: (cx.platform_info().os == OperatingSystem::Windows)
                .then(|| WindowsMenuBar::new(cx)),
            runtime,
            manager,
            connections,
            groups: Default::default(),
            split: SplitLayout::default(),
            active_terminal_pane: 0,
            dialog_pane: None,
            area: Some(Area::Terminal),
            showing_transfers: false,
            settings: cx.new(SettingsPage::new),
            pending: HashMap::new(),
            next_id: 1,
            form: None,
            _form_subscription: None,
            confirming_tab: None,
            confirming_window: false,
        };
        this.open_picker(Area::Terminal, window, cx);
        this
    }

    fn open_picker(&mut self, area: Area, window: &mut Window, cx: &mut Context<Self>) {
        self.open_pane_picker(area, self.current_pane(area), window, cx);
    }

    fn open_pane_picker(
        &mut self,
        area: Area,
        pane: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.split.end_resize(cx);
        let selected = self.selected_in(area, pane);
        let group = &mut self.groups[area as usize];
        let origin = Origin::picker(area, pane);
        let can_cancel = selected.is_some();
        if let Some(slot) = group.pickers.get_mut(&pane) {
            slot.view.update(cx, |picker, cx| {
                picker.set_cancellable(can_cancel, cx);
                picker.refresh(window, cx);
            });
            slot.visible = true;
        } else {
            let picker = cx
                .new(|cx| ConnectionPicker::new(self.connections.clone(), can_cancel, window, cx));
            let sub = cx.subscribe_in(
                &picker,
                window,
                move |desktop, picker, event, window, cx| match event {
                    DialogEvent::Cancel => desktop.cancel(origin, window, cx),
                    DialogEvent::Submit => {
                        let name = picker.read(cx).display_name(cx);
                        if let Some(request) = picker.update(cx, |picker, _| picker.request.take())
                        {
                            desktop.start(origin, name, request, window, cx);
                        }
                    }
                },
            );
            group.pickers.insert(
                pane,
                PickerTab {
                    view: picker,
                    _subscription: sub,
                    visible: true,
                },
            );
        }
        if area == Area::Terminal {
            self.active_terminal_pane = pane;
            group.selected = selected;
        }
        if self.area == Some(area) {
            self.focus_active(window, cx);
            self.update_title(window, cx);
        }
        cx.notify();
    }

    fn start(
        &mut self,
        origin: Origin,
        name: String,
        request: ConnectRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.pending.values().any(|p| p.origin == origin) {
            return;
        }
        let id = self.next_id;
        self.next_id += 1;
        let name = if name.trim().is_empty() {
            connection_address(
                &request.config.username,
                &request.config.host,
                request.config.port,
            )
        } else {
            name
        };
        let setup = match origin.area() {
            Area::Terminal => {
                let term = cx.new(|cx| {
                    TerminalView::new_shared(self.runtime.clone(), self.manager.clone(), cx)
                });
                let sub = cx.subscribe_in(&term, window, move |desktop, _, notice, window, cx| {
                    match notice {
                        Notice::ConfirmHostKey(prompt) => {
                            desktop.prompt_key(id, prompt.clone(), cx)
                        }
                        Notice::Connected => {
                            if let Some(Pending {
                                origin,
                                name,
                                setup: Setup::Terminal(term, sub),
                            }) = desktop.pending.remove(&id)
                            {
                                let focus = cx.on_focus(
                                    &term.focus_handle(cx),
                                    window,
                                    move |desktop, window, cx| {
                                        if desktop.area == Some(Area::Terminal)
                                            && let Some(pane) = desktop.split.pane_for(id)
                                            && desktop.split.active(pane) == Some(id)
                                            && !desktop.groups[Area::Terminal as usize]
                                                .showing_picker(pane)
                                        {
                                            desktop.remember_terminal_pane(pane, window, cx);
                                        }
                                    },
                                );
                                desktop.ready(
                                    origin,
                                    SessionTab {
                                        id,
                                        name,
                                        view: TabView::Terminal(term),
                                        _subscriptions: vec![sub, focus],
                                    },
                                    window,
                                    cx,
                                );
                            }
                        }
                        Notice::Failed(error) => desktop.failed(id, error.clone(), cx),
                        Notice::Ended => {
                            desktop.failed(id, tr("session-ended"), cx);
                            cx.notify();
                        }
                        Notice::ShellExited => desktop.remove(Area::Terminal, id, window, cx),
                        Notice::TitleChanged => desktop.update_title(window, cx),
                    }
                    cx.notify();
                });
                term.update(cx, |term, cx| term.connect(request, window, cx));
                Setup::Terminal(term, sub)
            }
            Area::Files => {
                let session = FilesSession::start(&self.runtime, self.manager.clone(), request);
                let task = cx.spawn_in(window, async move |desktop, cx| {
                    while let Ok(event) = session.events.recv().await {
                        let finished = !matches!(&event, FilesSessionEvent::ConfirmHostKey(_));
                        let result = cx.update(|window, cx| {
                            desktop.update(cx, |desktop, cx| match event {
                                FilesSessionEvent::ConfirmHostKey(prompt) => {
                                    desktop.prompt_key(id, prompt, cx)
                                }
                                FilesSessionEvent::Failed(error) => desktop.failed(id, error, cx),
                                FilesSessionEvent::Ready(backend) => {
                                    if let Some(p) = desktop.pending.remove(&id) {
                                        let panel =
                                            cx.new(|cx| FilesWindow::new(backend, window, cx));
                                        let sub = cx.observe(&panel, |_, _, cx| cx.notify());
                                        desktop.ready(
                                            p.origin,
                                            SessionTab {
                                                id,
                                                name: p.name,
                                                view: TabView::Files(panel),
                                                _subscriptions: vec![sub],
                                            },
                                            window,
                                            cx,
                                        );
                                    }
                                }
                            })
                        });
                        if finished || result.is_err() {
                            break;
                        }
                    }
                    drop(session);
                });
                Setup::Files { _task: task }
            }
        };
        self.pending.insert(
            id,
            Pending {
                origin,
                name,
                setup,
            },
        );
    }

    fn prompt_key(&mut self, id: u64, prompt: HostKeyConfirmation, cx: &mut Context<Self>) {
        match self.pending.get(&id).map(|p| p.origin) {
            Some(Origin::Dialog) => {
                if let Some(form) = &self.form {
                    form.update(cx, |form, cx| {
                        form.host_key = Some(prompt);
                        cx.notify();
                    });
                }
            }
            Some(Origin::Picker(area, pane)) => {
                if let Some(picker) = self.groups[area as usize].picker(pane) {
                    picker.update(cx, |picker, cx| {
                        picker.host_key = Some(prompt);
                        cx.notify();
                    });
                }
            }
            None => {}
        }
    }

    fn failed(&mut self, id: u64, error: String, cx: &mut Context<Self>) {
        let Some(p) = self.pending.remove(&id) else {
            return;
        };
        match p.origin {
            Origin::Dialog => {
                if let Some(form) = &self.form {
                    form.update(cx, |form, cx| {
                        form.host_key = None;
                        form.busy = false;
                        form.error = Some(error);
                        cx.notify();
                    });
                }
            }
            Origin::Picker(area, pane) => {
                if let Some(picker) = self.groups[area as usize].picker(pane) {
                    picker.update(cx, |picker, cx| {
                        picker.host_key = None;
                        picker.busy = false;
                        picker.error = Some(error);
                        cx.notify();
                    });
                }
            }
        }
        cx.notify();
    }

    fn ready(
        &mut self,
        origin: Origin,
        mut tab: SessionTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.split.end_resize(cx);
        let area = origin.area();
        let pane = match origin {
            Origin::Dialog => {
                let pane = self.dialog_pane.unwrap_or(self.active_terminal_pane);
                let pane = if self.split.has_pane(pane) {
                    pane
                } else {
                    self.active_terminal_pane
                };
                self.active_terminal_pane = pane;
                self.dismiss_connection(window, cx);
                self.area = Some(area);
                self.showing_transfers = false;
                self.sync_transfer_views(cx);
                pane
            }
            Origin::Picker(_, pane) => pane,
        };
        if area == Area::Terminal {
            self.split.add(tab.id, pane);
        }
        let is_active_pane = pane == self.current_pane(area);
        let group = &mut self.groups[area as usize];
        // A menu connection can complete while the pane's picker is awaiting credentials.
        if origin == Origin::Dialog
            && let Some(slot) = group.pickers.get_mut(&pane)
            && slot.view.read(cx).has_selection()
        {
            slot.visible = false;
            slot.view
                .update(cx, |picker, cx| picker.set_cancellable(true, cx));
        } else {
            group.pickers.remove(&pane);
        }
        tab.name = group.unique_name(tab.name);
        if is_active_pane {
            group.selected = Some(tab.id);
        }
        group.tabs.push(tab);
        if is_active_pane && self.area == Some(area) && origin != Origin::Dialog {
            self.focus_active(window, cx);
        }
        self.update_title(window, cx);
        cx.notify();
    }

    fn cancel(&mut self, origin: Origin, window: &mut Window, cx: &mut Context<Self>) {
        self.pending.retain(|_, pending| pending.origin != origin);
        match origin {
            Origin::Dialog => self.dismiss_connection(window, cx),
            Origin::Picker(area, pane) => {
                let empty = self.selected_in(area, pane).is_none();
                let group = &mut self.groups[area as usize];
                if empty {
                    if let Some(picker) = group.picker(pane) {
                        picker.update(cx, |picker, cx| picker.dismiss(window, cx));
                    }
                } else {
                    group.pickers.remove(&pane);
                }
                if self.area == Some(area) && pane == self.current_pane(area) {
                    self.focus_active(window, cx);
                    self.update_title(window, cx);
                }
            }
        }
        cx.notify();
    }

    fn open_connection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_dialog(cx) {
            return;
        }
        self.split.end_resize(cx);
        self.dialog_pane = Some(self.active_terminal_pane);
        let form = cx.new(|cx| ConnectionDialog::new(self.connections.clone(), window, cx));
        self._form_subscription = Some(cx.subscribe_in(
            &form,
            window,
            |this, form, event: &DialogEvent, window, cx| {
                if matches!(event, DialogEvent::Cancel) {
                    this.cancel(Origin::Dialog, window, cx);
                    return;
                }
                let request = form.update(cx, |form, _| form.request.take());
                if let Some(request) = request {
                    let name = form.read(cx).display_name(cx);
                    this.start(Origin::Dialog, name, request, window, cx);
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
            cx.defer_in(window, |this, window, cx| {
                window.close_dialog(cx);
                this.focus_active(window, cx);
            });
        }
        self._form_subscription = None;
        self.dialog_pane = None;
    }
}
