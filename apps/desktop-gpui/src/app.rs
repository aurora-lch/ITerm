mod divider;
mod sidebar;
mod split;
mod tabs;
#[cfg(test)]
mod tests;
mod window_state;
pub(crate) use window_state::DesktopState;

use std::{cell::Cell, collections::HashMap, time::Duration};

use gpui_kit::{
    App, Context, Entity, KeyBinding, Menu, MenuItem, OperatingSystem, Subscription, Task,
    TitlebarOptions, Window, WindowOptions, actions,
    base::Root,
    component::{ActiveTheme, TitleBar, WindowExt},
    div,
    prelude::*,
    px,
};
use iterm_core::session::SessionManager;
use tokio::runtime::{Builder, Handle};

use split::SplitLayout;
use tabs::{Area, Group, PickerTab, SessionTab, TabView};

use crate::{
    connection::{ConnectRequest, connection_address},
    connection_dialog::{ConnectionDialog, DialogEvent},
    connection_picker::ConnectionPicker,
    files_window::{FilesWindow, InitialDirectory},
    i18n::{component_locale, tr, tr_args},
    saved_connections::{ConnectionStore, SavedConnection},
    session::{FilesSession, FilesSessionEvent, HostKeyConfirmation},
    settings::SettingsPage,
    terminal_view::{
        CopySelection, Notice, Paste, SendBacktab, SendTab, ShowFiles, ShowSettings, ShowTerminal,
        ShowTransfers, TerminalView,
    },
    theme::ThemePreference,
    windows_menu::WindowsMenuBar,
};

actions!(
    desktop,
    [
        Quit,
        CloseWindow,
        NewConnection,
        NewLocalTerminal,
        CheckForUpdates,
        ReportBug
    ]
);

#[derive(Clone, PartialEq, gpui_kit::Action)]
#[action(namespace = desktop, no_json)]
pub(crate) struct EditConnection(pub(crate) uuid::Uuid);

pub(crate) fn init_app(cx: &mut App) {
    let locale = component_locale();
    gpui_kit::component::set_locale(locale);
    gpui_kit::base::LayoutDirection::from_locale(locale).set_global(cx);
    // Root layers paint in registration order, behind the kit's modal surfaces.
    crate::dialog_backdrop::init(cx);
    gpui_kit::init(cx);
    ThemePreference::current(cx).apply(None, cx);
    FilesWindow::bind_keys(cx);
    let (terminal_key, files_key, transfers_key, settings_key) =
        if cx.platform_info().os == OperatingSystem::Mac {
            ("cmd-1", "cmd-2", "cmd-3", "cmd-,")
        } else {
            ("alt-t", "alt-f", "alt-j", "ctrl-,")
        };
    cx.bind_keys([
        KeyBinding::new(terminal_key, ShowTerminal, Some("SshWorkspace")),
        KeyBinding::new(files_key, ShowFiles, Some("SshWorkspace")),
        KeyBinding::new(transfers_key, ShowTransfers, Some("SshWorkspace")),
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
                MenuItem::action(tr("local-terminal-new"), NewLocalTerminal),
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

#[cfg(target_os = "macos")]
fn set_dock_icon() {
    use objc2::{AnyThread, MainThreadMarker};
    use objc2_app_kit::{NSApplication, NSImage};
    use objc2_foundation::NSData;

    let main_thread = MainThreadMarker::new().expect("GPUI starts on the main thread");
    let data = NSData::with_bytes(include_bytes!("../assets/app-icon/ITerm.icns"));
    if let Some(icon) = NSImage::initWithData(NSImage::alloc(), &data) {
        // SAFETY: AppKit receives a non-null image on the main thread.
        unsafe {
            NSApplication::sharedApplication(main_thread).setApplicationIconImage(Some(&icon))
        };
    }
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
            #[cfg(target_os = "macos")]
            set_dock_icon();
            let directory = dirs::home_dir()
                .filter(|home| home.is_absolute())
                .map(|home| home.join(".ITerm"));
            let state = DesktopState::load(directory);
            cx.set_global(state);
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
            let (display_id, bounds) =
                window_state::placement(cx.global::<DesktopState>().window(), cx);
            cx.open_window(
                WindowOptions {
                    display_id,
                    window_bounds: Some(bounds),
                    window_min_size: Some(window_state::MIN_SIZE),
                    titlebar: Some(TitlebarOptions {
                        title: Some(tr_args("terminal-window-title", &[("title", "SSH")]).into()),
                        ..TitleBar::title_bar_options()
                    }),
                    ..TitleBar::window_options()
                },
                |window, cx| {
                    let desktop = cx.new(|cx| {
                        window_state::track(window, cx);
                        Desktop::with_manager(
                            handle.clone(),
                            shared_manager,
                            connections,
                            window,
                            cx,
                        )
                    });
                    cx.new(|cx| Root::new(desktop, window, cx))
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
    fn area(self) -> Area {
        match self {
            Self::Dialog => Area::Terminal,
            Self::Picker(area, _) => area,
        }
    }
}

struct Pending {
    profile_id: Option<uuid::Uuid>,
    endpoint: String,
    origin: Origin,
    name: String,
    setup: Setup,
}

enum Setup {
    Terminal(Entity<TerminalView>, Subscription),
    Files { _task: Task<()> },
}

struct Desktop {
    sidebar_collapsed: bool,
    sidebar_open: bool,
    quick_profiles: Vec<SavedConnection>,
    menu_bar: Option<Entity<WindowsMenuBar>>,
    runtime: Handle,
    manager: SessionManager,
    connections: Result<ConnectionStore, String>,
    groups: [Group; 2],
    dialog_pane: Option<u64>,
    area: Option<Area>,
    showing_transfers: bool,
    transfers_focus: gpui_kit::FocusHandle,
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
        ThemePreference::sync_system(window, cx);
        window
            .observe_window_appearance(ThemePreference::sync_system)
            .detach();
        cx.observe_window_activation(window, |desktop, window, cx| {
            if !window.is_window_active() {
                desktop.cancel_drag(window, cx);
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
            sidebar_collapsed: false,
            sidebar_open: false,
            quick_profiles: Vec::new(),
            menu_bar: (cx.platform_info().os == OperatingSystem::Windows)
                .then(|| WindowsMenuBar::new(cx)),
            runtime,
            manager,
            connections,
            groups: Default::default(),
            dialog_pane: None,
            area: Some(Area::Terminal),
            showing_transfers: false,
            transfers_focus: cx.focus_handle(),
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
        self.open_pane_picker(area, self.groups[area as usize].active_pane, window, cx);
    }

    fn open_pane_picker(
        &mut self,
        area: Area,
        pane: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let group = &mut self.groups[area as usize];
        group.split.end_resize(cx);
        group.active_pane = pane;
        let origin = Origin::Picker(area, pane);
        let can_cancel = group.split.active(pane).is_some();
        if let Some(slot) = group.pickers.get_mut(&pane) {
            slot.view.update(cx, |picker, cx| {
                picker.set_cancellable(can_cancel, cx);
                picker.refresh(window, cx);
            });
            slot.visible = true;
        } else {
            let picker = cx.new(|cx| {
                ConnectionPicker::new(self.connections.clone(), can_cancel, window, cx)
                    .with_local_terminal(area == Area::Terminal)
            });
            let profiles = cx.observe(&picker, |desktop, picker, cx| {
                if let Some(profiles) = picker.read(cx).profiles(cx) {
                    desktop.quick_profiles = profiles.iter().take(6).cloned().collect();
                    cx.notify();
                }
            });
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
                    _profiles: profiles,
                    _subscription: sub,
                    visible: true,
                },
            );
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
        // Several profiles can point to one endpoint. Capture the identity before
        // connecting so completion cannot pick up a later selection.
        let profile_id = match origin {
            Origin::Dialog => self
                .form
                .as_ref()
                .and_then(|form| form.read(cx).profile_id()),
            Origin::Picker(area, pane) => self.groups[area as usize]
                .picker(pane)
                .and_then(|picker| picker.read(cx).profile_id()),
        };
        let endpoint = connection_address(
            &request.config.username,
            &request.config.host,
            request.config.port,
        );
        let name = if name.trim().is_empty() {
            endpoint.clone()
        } else {
            name
        };
        let setup = match origin.area() {
            Area::Terminal => {
                let (term, sub) = self.terminal_setup(id, window, cx);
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
                                    desktop.prompt_key(id, prompt, window, cx)
                                }
                                FilesSessionEvent::Failed(error) => desktop.failed(id, error, cx),
                                FilesSessionEvent::Ready(backend) => {
                                    if let Some(p) = desktop.pending.remove(&id) {
                                        let panel = cx.new(|cx| {
                                            FilesWindow::new(
                                                *backend,
                                                InitialDirectory::Default,
                                                window,
                                                cx,
                                            )
                                            .with_endpoint(p.endpoint)
                                        });
                                        let sub = cx.observe(&panel, |_, _, cx| cx.notify());
                                        desktop.ready(
                                            p.origin,
                                            SessionTab {
                                                id,
                                                profile_id: p.profile_id,
                                                name: p.name,
                                                view: TabView::Files(panel),
                                                _subscription: sub,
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
                profile_id,
                endpoint,
                origin,
                name,
                setup,
            },
        );
    }

    fn terminal_setup(
        &self,
        id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (Entity<TerminalView>, Subscription) {
        let term =
            cx.new(|cx| TerminalView::new_shared(self.runtime.clone(), self.manager.clone(), cx));
        let sub = cx.subscribe_in(&term, window, move |desktop, _, notice, window, cx| {
            match notice {
                Notice::ConfirmHostKey(prompt) => {
                    desktop.prompt_key(id, prompt.clone(), window, cx)
                }
                Notice::Connected => {
                    if let Some(Pending {
                        profile_id,
                        origin,
                        name,
                        setup: Setup::Terminal(term, sub),
                        ..
                    }) = desktop.pending.remove(&id)
                    {
                        desktop.ready(
                            origin,
                            SessionTab {
                                id,
                                name,
                                profile_id,
                                view: TabView::Terminal(term),
                                _subscription: sub,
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
                Notice::GridChanged => {}
                Notice::TitleChanged => desktop.update_title(window, cx),
                Notice::FilesOpened(backend, directory) => {
                    let Some(source) = desktop.groups[Area::Terminal as usize]
                        .tabs
                        .iter()
                        .find(|tab| tab.id == id)
                    else {
                        return;
                    };
                    let name = source.name.clone();
                    let profile_id = source.profile_id;
                    let endpoint = source.view.endpoint(cx).unwrap_or(&backend.host).to_owned();
                    let panel = cx.new(|cx| {
                        FilesWindow::new(
                            backend.as_ref().clone(),
                            InitialDirectory::FromShell(directory.clone()),
                            window,
                            cx,
                        )
                        .with_endpoint(endpoint)
                    });
                    let subscription = cx.observe(&panel, |_, _, cx| cx.notify());
                    let files_id = desktop.next_id;
                    desktop.next_id += 1;
                    let pane = desktop.groups[Area::Files as usize].active_pane;
                    desktop.cancel_drag(window, cx);
                    desktop.area = Some(Area::Files);
                    desktop.showing_transfers = false;
                    desktop.add_tab(
                        Area::Files,
                        pane,
                        SessionTab {
                            id: files_id,
                            profile_id,
                            name,
                            view: TabView::Files(panel),
                            _subscription: subscription,
                        },
                        true,
                        cx,
                    );
                    desktop.focus_active(window, cx);
                    desktop.update_title(window, cx);
                }
            }
            cx.notify();
        });
        (term, sub)
    }

    fn open_local_terminal(&mut self, pane: u64, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_dialog(cx) {
            return;
        }
        self.cancel_drag(window, cx);
        self.area = Some(Area::Terminal);
        self.showing_transfers = false;
        let id = self.next_id;
        self.next_id += 1;
        let (term, sub) = self.terminal_setup(id, window, cx);
        term.update(cx, |term, cx| term.open_local(window, cx));
        let tab = SessionTab {
            id,
            profile_id: None,
            name: tr("local-terminal-title"),
            view: TabView::Terminal(term),
            _subscription: sub,
        };
        self.groups[Area::Terminal as usize].active_pane = pane;
        self.add_tab(Area::Terminal, pane, tab, true, cx);
        self.focus_active(window, cx);
        self.update_title(window, cx);
        cx.notify();
    }

    fn prompt_key(
        &mut self,
        id: u64,
        prompt: HostKeyConfirmation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match self.pending.get(&id).map(|p| p.origin) {
            Some(Origin::Dialog) => {
                if let Some(form) = &self.form {
                    form.update(cx, |form, cx| {
                        form.host_key = Some(prompt);
                        form.reject_focus.focus(window, cx);
                        cx.notify();
                    });
                }
            }
            Some(Origin::Picker(area, pane)) => {
                if let Some(picker) = self.groups[area as usize].picker(pane) {
                    picker.update(cx, |picker, cx| {
                        picker.host_key = Some(prompt);
                        if self.form.is_none()
                            && self.area == Some(area)
                            && !self.showing_transfers
                            && self.groups[area as usize].active_pane == pane
                            && self.groups[area as usize].showing_picker(pane)
                        {
                            picker.reject_focus.focus(window, cx);
                        }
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
        tab: SessionTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let area = origin.area();
        let group = &mut self.groups[area as usize];
        let pane = match origin {
            Origin::Dialog => {
                let pane = self
                    .dialog_pane
                    .filter(|pane| group.split.has_pane(*pane))
                    .unwrap_or(group.active_pane);
                group.active_pane = pane;
                self.dismiss_connection(window, cx);
                self.area = Some(area);
                self.showing_transfers = false;
                self.sync_transfer_views(cx);
                pane
            }
            Origin::Picker(_, pane) => pane,
        };
        self.add_tab(area, pane, tab, origin == Origin::Dialog, cx);
        let is_active_pane = self.groups[area as usize].active_pane == pane;
        if is_active_pane && self.area == Some(area) && origin != Origin::Dialog {
            self.focus_active(window, cx);
        }
        self.update_title(window, cx);
        cx.notify();
    }

    fn add_tab(
        &mut self,
        area: Area,
        pane: u64,
        mut tab: SessionTab,
        preserve_picker: bool,
        cx: &mut Context<Self>,
    ) {
        let group = &mut self.groups[area as usize];
        group.split.end_resize(cx);
        group.split.add(tab.id, pane);
        // A menu connection can complete while the pane's picker is awaiting credentials.
        if preserve_picker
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
        if self.showing_transfers
            && let TabView::Files(panel) = &tab.view
        {
            panel.update(cx, |panel, cx| panel.set_tasks_visible(true, cx));
        }
        group.tabs.push(tab);
    }

    fn cancel(&mut self, origin: Origin, window: &mut Window, cx: &mut Context<Self>) {
        self.pending.retain(|_, pending| pending.origin != origin);
        match origin {
            Origin::Dialog => self.dismiss_connection(window, cx),
            Origin::Picker(area, pane) => {
                let group = &mut self.groups[area as usize];
                if group.split.active(pane).is_none() {
                    if let Some(picker) = group.picker(pane) {
                        picker.update(cx, |picker, cx| picker.dismiss(window, cx));
                    }
                } else {
                    group.pickers.remove(&pane);
                }
                if self.area == Some(area) && pane == group.active_pane {
                    self.focus_active(window, cx);
                    self.update_title(window, cx);
                }
            }
        }
        cx.notify();
    }

    fn open_connection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_profile(None, window, cx)
    }

    fn open_profile(
        &mut self,
        profile: Option<uuid::Uuid>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sidebar_open = false;
        if window.has_active_dialog(cx) {
            return;
        }
        self.cancel_drag(window, cx);
        self.dialog_pane = Some(self.groups[Area::Terminal as usize].active_pane);
        let form = cx
            .new(|cx| ConnectionDialog::new(self.connections.clone(), window, cx).editing(profile));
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
                    if let Some(profiles) = form.read(cx).saved_profiles() {
                        this.quick_profiles = profiles.iter().take(6).cloned().collect();
                    }
                    this.start(Origin::Dialog, name, request, window, cx);
                }
            },
        ));
        self.form = Some(form.clone());
        cx.notify();
        let initial_focus = Cell::new(true);
        let title = tr(if profile.is_some() {
            "connection-edit"
        } else {
            "dialog-connect-title"
        });
        crate::ui::open_dialog(window, cx, title, move |dialog, window, cx| {
            if initial_focus.replace(false) {
                form.update(cx, |form, cx| form.focus(window, cx));
            }
            let confirm_form = form.clone();
            let cancel_form = form.clone();
            dialog
                .centered()
                .width(
                    gpui_kit::rems(34.)
                        .to_pixels(window.rem_size())
                        .min(window.viewport_size().width - window.rem_size() * 2.),
                )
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
