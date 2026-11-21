#[cfg(test)]
mod interaction_tests;
mod pointer;

use std::time::Duration;

use gpui_kit::{
    Action, App, Bounds, ClipboardItem, Context, ElementInputHandler, Entity, EntityInputHandler,
    EventEmitter, FocusHandle, Focusable, KeyDownEvent, MouseButton, MouseDownEvent, Pixels, Point,
    ScrollDelta, Task, UTF16Selection, Window,
    assets::IconName,
    component::{
        ActiveTheme, Icon, Placement, Selectable, button::ButtonVariants, menu::PopupMenu,
    },
    div, point,
    prelude::*,
    px, rems, rgb, size,
};
use iterm_core::ssh::{TerminalEvent, TerminalSize as RemoteSize};
use terminal_alacritty::{Scroll, TermMode, TerminalSize};
use tokio::runtime::Handle;

use crate::{
    app::NewConnection,
    connection::ConnectRequest,
    files_backend::FilesBackend,
    files_window::FilesWindow,
    i18n::{tr, tr_args},
    input,
    session::{Command, HostKeyConfirmation, InputError, Session, SessionEvent},
    settings::SettingsPage,
    terminal_output::{SharedTerminal, new_terminal},
    terminal_preview::{self, CellMetrics},
    terminal_scrollbar,
    ui::{ContextPopup, menu_long_press},
};

pub enum Notice {
    ConfirmHostKey(HostKeyConfirmation),
    Connected,
    Failed(String),
    Ended,
}

const SIDEBAR_WIDTH_REMS: f32 = 3.25;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Pane {
    Terminal,
    Files,
    Transfers,
    Settings,
}

pub struct TerminalView {
    runtime: Handle,
    focus: FocusHandle,
    files_connect_focus: FocusHandle,
    terminal: SharedTerminal,
    session: Option<Session>,
    files: Option<FilesBackend>,
    pub(crate) files_panel: Option<Entity<FilesWindow>>,
    settings: Entity<SettingsPage>,
    pane: Pane,
    _reader: Option<Task<()>>,
    _redraw_reader: Option<Task<()>>,
    pub connecting: bool,
    connected: bool,
    status: String,
    exit: Option<String>,
    metrics: CellMetrics,
    bounds: Bounds<Pixels>,
    composition: String,
    composition_selection: std::ops::Range<usize>,
    scroll_pixels: f32,
    drag_position: Option<Point<Pixels>>,
    edge_scroll: Option<Task<()>>,
    context_menu: Option<ContextPopup>,
}

impl EventEmitter<Notice> for TerminalView {}

impl Focusable for TerminalView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        match self.pane {
            Pane::Terminal => self.focus.clone(),
            Pane::Files | Pane::Transfers => self
                .files_panel
                .as_ref()
                .map(|panel| panel.focus_handle(cx))
                .unwrap_or_else(|| self.files_connect_focus.clone()),
            Pane::Settings => self.settings.focus_handle(cx),
        }
    }
}

impl TerminalView {
    pub fn new(runtime: Handle, cx: &mut Context<Self>) -> Self {
        Self {
            runtime,
            focus: cx.focus_handle(),
            files_connect_focus: cx.focus_handle().tab_stop(true),
            terminal: new_terminal(TerminalSize {
                columns: 80,
                rows: 24,
            }),
            session: None,
            files: None,
            files_panel: None,
            settings: cx.new(SettingsPage::new),
            pane: Pane::Terminal,
            _reader: None,
            _redraw_reader: None,
            connecting: false,
            connected: false,
            status: tr("terminal-welcome"),
            exit: None,
            metrics: CellMetrics {
                width: 8.4,
                height: 20.,
            },
            bounds: Bounds::default(),
            composition: String::new(),
            composition_selection: 0..0,
            scroll_pixels: 0.,
            drag_position: None,
            edge_scroll: None,
            context_menu: None,
        }
    }

    pub fn connect(
        &mut self,
        request: ConnectRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.disconnect(cx);
        self.scroll_pixels = 0.;
        let size = self.terminal.lock().size();
        self.terminal = new_terminal(size);
        {
            let mut terminal = self.terminal.lock();
            terminal.cell_width = self.metrics.width as u16;
            terminal.cell_height = self.metrics.height as u16;
        }
        self.connecting = true;
        self.status = tr("connection-connecting");
        self.exit = None;
        self.composition.clear();
        self.composition_selection = 0..0;
        let session = Session::start(
            &self.runtime,
            request,
            self.remote_size(),
            self.terminal.clone(),
        );
        let events = session.events.clone();
        let redraws = session.redraws.clone();
        self.session = Some(session);
        self._reader = Some(cx.spawn_in(window, async move |this, cx| {
            while let Ok(event) = events.recv().await {
                if cx
                    .update(|window, cx| {
                        this.update(cx, |this, cx| {
                            this.event(event, window, cx);
                            cx.notify();
                        })
                    })
                    .is_err()
                {
                    break;
                }
            }
        }));
        self._redraw_reader = Some(cx.spawn_in(window, async move |this, cx| {
            while redraws.recv().await.is_ok() {
                if cx
                    .update(|window, cx| this.update(cx, |this, cx| this.redraw(window, cx)))
                    .is_err()
                {
                    break;
                }
                // Only repaint notifications are throttled. The background
                // parser keeps draining SSH, with one pending invalidation.
                cx.background_executor()
                    .timer(Duration::from_millis(4))
                    .await;
            }
        }));
        cx.notify();
    }

    pub fn disconnect(&mut self, cx: &mut Context<Self>) {
        self.finish_drag();
        self.files = None;
        self.files_panel = None;
        self._reader = None;
        self._redraw_reader = None;
        self.session = None;
        self.connected = false;
        self.connecting = false;
        self.composition.clear();
        self.composition_selection = 0..0;
        self.status = tr("session-disconnected");
        cx.notify();
    }

    fn remote_size(&self) -> RemoteSize {
        let size = self.terminal.lock().size();
        RemoteSize {
            columns: u32::from(size.columns),
            rows: u32::from(size.rows),
            pixel_width: (f32::from(size.columns) * self.metrics.width) as u32,
            pixel_height: (f32::from(size.rows) * self.metrics.height) as u32,
        }
    }

    fn event(&mut self, event: SessionEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            SessionEvent::ConfirmHostKey(prompt) => cx.emit(Notice::ConfirmHostKey(prompt)),
            SessionEvent::Ready(files) => {
                self.files = Some(files);
                if matches!(self.pane, Pane::Files | Pane::Transfers) {
                    self.show_pane(self.pane, window, cx);
                }
                self.connecting = false;
                self.connected = true;
                // A resize may have occurred while SSH was authenticating.
                self.send(Command::Resize(self.remote_size()), cx);
                cx.emit(Notice::Connected);
            }
            SessionEvent::Terminal(TerminalEvent::ExitStatus(code)) => {
                self.exit = Some(tr_args(
                    "terminal-exit-status",
                    &[("code", &code.to_string())],
                ))
            }
            SessionEvent::Terminal(TerminalEvent::ExitSignal { signal, .. }) => {
                self.exit = Some(tr_args(
                    "terminal-exit-signal",
                    &[("signal", &signal.to_string())],
                ))
            }
            SessionEvent::Failed(error) => {
                self.files = None;
                self.exit = None;
                self.connected = false;
                self.connecting = false;
                self.status = error.clone();
                cx.emit(Notice::Failed(error));
            }
            SessionEvent::Ended => {
                let was_active = self.connected || self.connecting;
                self.files = None;
                self.connected = false;
                self.connecting = false;
                if let Some(exit) = self.exit.take() {
                    self.status = exit;
                } else if was_active {
                    self.status = tr("session-ended");
                }
                self.session = None;
                self.redraw(window, cx);
                cx.emit(Notice::Ended);
            }
            _ => {}
        }
    }

    fn send(&mut self, command: Command, cx: &mut Context<Self>) {
        if let Some(session) = &self.session
            && let Err(error) = session.send(command)
        {
            // Ready and final output can still be queued after the worker has
            // ended. Let its ordered lifecycle events finish instead of
            // inventing an input failure or cancelling their delivery.
            if error == InputError::Closed {
                return;
            }
            self.session = None;
            self.files = None;
            self.connected = false;
            self.connecting = false;
            self.status = error.message();
            self.exit = None;
            cx.emit(Notice::Failed(self.status.clone()));
            cx.notify();
        }
    }

    fn write_text(&mut self, text: &str, cx: &mut Context<Self>) {
        if self.connected && !text.is_empty() {
            self.write_input(text.as_bytes().to_vec(), cx);
        }
    }

    fn write_input(&mut self, bytes: Vec<u8>, cx: &mut Context<Self>) {
        self.finish_drag();
        {
            let mut terminal = self.terminal.lock();
            terminal.clear_selection();
            terminal.scroll_display(Scroll::Bottom);
        }
        self.send(Command::Write(bytes), cx);
        cx.notify();
    }

    fn copyable_text(&self) -> Option<String> {
        self.terminal
            .lock()
            .selected_text()
            .filter(|text| !text.is_empty())
    }

    fn copy(&mut self, _: &CopySelection, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = self.copyable_text() {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    fn paste(&mut self, _: &Paste, _: &mut Window, cx: &mut Context<Self>) {
        if self.connected
            && let Some(text) = cx.read_from_clipboard().and_then(|item| item.text())
            && !text.is_empty()
        {
            let mode = self.terminal.lock().content().mode;
            self.write_input(input::paste(&text, mode), cx);
        }
    }

    fn set_display_offset(&mut self, offset: usize, cx: &mut Context<Self>) {
        let changed = {
            let mut terminal = self.terminal.lock();
            let current = terminal.content().display_offset;
            let target = offset.min(terminal.history_size());
            if current != target {
                terminal.scroll_display(Scroll::Delta(target as i32 - current as i32));
            }
            current != target
        };
        if changed {
            cx.notify();
        }
    }

    fn update_composition(
        &mut self,
        range: Option<std::ops::Range<usize>>,
        text: &str,
        selected: Option<std::ops::Range<usize>>,
    ) {
        let length = self.composition.encode_utf16().count();
        let (bytes, actual) = utf16_range(&self.composition, range.unwrap_or(0..length));
        self.composition.replace_range(bytes, text);
        let inserted = text.encode_utf16().count();
        let selection = selected
            .map(|range| utf16_range(text, range).1)
            .unwrap_or(inserted..inserted);
        self.composition_selection = actual.start + selection.start..actual.start + selection.end;
    }

    fn commit_composition(&mut self, cx: &mut Context<Self>) {
        let text = std::mem::take(&mut self.composition);
        self.composition_selection = 0..0;
        self.write_text(&text, cx);
    }

    fn redraw(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let title = self.terminal.lock().title.take();
        if let Some(title) = title {
            window.set_window_title(&tr_args("terminal-window-title", &[("title", &title)]));
        }
        cx.notify();
    }

    fn resize(
        &mut self,
        bounds: Bounds<Pixels>,
        metrics: CellMetrics,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.bounds = bounds;
        self.metrics = metrics;
        {
            let mut terminal = self.terminal.lock();
            terminal.cell_width = metrics.width as u16;
            terminal.cell_height = metrics.height as u16;
        }
        let size = input::grid_size(
            f32::from(bounds.size.width),
            f32::from(bounds.size.height),
            metrics.width,
            metrics.height,
        );
        if size != self.terminal.lock().size() {
            self.terminal
                .lock()
                .resize(size)
                .expect("grid_size returns valid dimensions");
            if self.connected {
                self.send(Command::Resize(self.remote_size()), cx);
            }
            cx.notify();
        }
    }

    fn scroll_wheel(
        &mut self,
        event: &gpui_kit::ScrollEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pixels = match event.delta {
            ScrollDelta::Pixels(delta) => f32::from(delta.y),
            ScrollDelta::Lines(delta) => delta.y * self.metrics.height,
        };
        self.scroll_pixels += pixels;
        let lines = (self.scroll_pixels / self.metrics.height) as i32;
        if lines != 0 {
            self.scroll_pixels -= lines as f32 * self.metrics.height;
            let mode = self.terminal.lock().content().mode;
            if mode.contains(TermMode::ALT_SCREEN) {
                if !mode.contains(TermMode::ALTERNATE_SCROLL) {
                    cx.stop_propagation();
                    return;
                }
                let key = if lines > 0 { "up" } else { "down" };
                let stroke = gpui_kit::Keystroke {
                    key: key.into(),
                    ..Default::default()
                };
                if let Some(bytes) = input::encode_key(&stroke, mode) {
                    self.send(
                        Command::Write(bytes.repeat(lines.unsigned_abs().min(64) as usize)),
                        cx,
                    );
                }
            } else {
                self.terminal.lock().scroll_display(Scroll::Delta(lines));
                self.extend_drag();
            }
            cx.notify();
        }
        cx.stop_propagation();
    }

    fn key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if !self.connected || !self.composition.is_empty() {
            return;
        }
        let mode = self.terminal.lock().content().mode;
        if let Some(bytes) = input::encode_key(&event.keystroke, mode) {
            self.write_input(bytes, cx);
            cx.stop_propagation();
        }
    }
}

impl TerminalView {
    fn show_pane(&mut self, pane: Pane, window: &mut Window, cx: &mut Context<Self>) {
        self.finish_drag();
        self.pane = pane;
        if matches!(pane, Pane::Files | Pane::Transfers)
            && self.files_panel.is_none()
            && let Some(backend) = self.files.clone()
        {
            self.files_panel = Some(cx.new(|cx| FilesWindow::new(backend, window, cx)));
        }
        if let Some(panel) = &self.files_panel {
            panel.update(cx, |panel, cx| {
                panel.set_tasks_visible(pane == Pane::Transfers, cx)
            });
        }
        self.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    fn open_context_menu(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let popup = PopupMenu::build(window, cx, |menu, _, _| {
            menu.action_context(self.focus.clone())
                .item(crate::ui::menu_action(
                    "terminal-copy",
                    CopySelection,
                    &self.focus,
                    IconName::Copy,
                    self.copyable_text().is_some(),
                    false,
                ))
                .item(crate::ui::menu_action(
                    "terminal-paste",
                    Paste,
                    &self.focus,
                    IconName::ClipboardPaste,
                    self.connected,
                    false,
                ))
        });
        self.context_menu = Some(ContextPopup::open(popup, position, window, cx, |this| {
            this.context_menu = None;
        }));
    }

    fn render_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let family = cx.theme().mono_font_family.clone();
        let font_id = window
            .text_system()
            .resolve_font(&gpui_kit::font(family.clone()));
        let metrics = CellMetrics {
            width: window
                .text_system()
                .advance(font_id, px(14.), 'm')
                .map(|advance| f32::from(advance.width))
                .unwrap_or(8.4)
                .max(1.),
            height: 20.,
        };
        let view = cx.entity();
        let paint_view = view.clone();
        let focus = self.focus.clone();
        // Build owned paint data and scalar metadata under a single short lock.
        // Text shaping and GPU painting happen after the guard is released.
        let (cursor, grid, history, offset, rows) = {
            let terminal = self.terminal.lock();
            (
                terminal.content().cursor,
                terminal_preview::render_grid(&terminal, metrics, cx),
                terminal.history_size(),
                terminal.content().display_offset,
                usize::from(terminal.size().rows),
            )
        };
        let terminal_area = div()
            .id("ssh-terminal")
            .key_context(if self.connected {
                "Terminal connected"
            } else {
                "Terminal"
            })
            .track_focus(&self.focus)
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_hidden()
            .cursor_text()
            .bg(rgb(terminal_preview::BACKGROUND))
            .text_color(rgb(terminal_preview::FOREGROUND))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::begin_selection))
            .on_key_down(cx.listener(Self::key_down))
            .on_action(cx.listener(|this, _: &SendTab, window, cx| {
                this.key_down(
                    &KeyDownEvent {
                        keystroke: gpui_kit::Keystroke::parse("tab").expect("valid key"),
                        is_held: false,
                        prefer_character_input: false,
                    },
                    window,
                    cx,
                );
            }))
            .on_action(cx.listener(|this, _: &SendBacktab, window, cx| {
                this.key_down(
                    &KeyDownEvent {
                        keystroke: gpui_kit::Keystroke::parse("shift-tab").expect("valid key"),
                        is_held: false,
                        prefer_character_input: false,
                    },
                    window,
                    cx,
                );
            }))
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::paste))
            .child(grid)
            .child(
                gpui_kit::canvas(
                    move |bounds, window, cx| {
                        // Mutate only after layout/paint has released entity borrows.
                        let next = view.clone();
                        window.defer(cx, move |window, cx| {
                            next.update(cx, |this, cx| this.resize(bounds, metrics, window, cx))
                        });
                    },
                    move |bounds, _, window, cx| {
                        Self::track_drag(&paint_view, window);
                        window.handle_input(
                            &focus,
                            ElementInputHandler::new(bounds, paint_view),
                            cx,
                        );
                    },
                )
                .absolute()
                .size_full(),
            )
            .when(!self.composition.is_empty(), |view| {
                view.child(
                    div()
                        .absolute()
                        .left(px(f32::from(cursor.point.column.0 as u16) * metrics.width))
                        .top(px((cursor.point.line.0.max(0) as f32) * metrics.height))
                        .bg(rgb(terminal_preview::COMPOSITION_BACKGROUND))
                        .font_family(family)
                        .text_size(px(14.))
                        .underline()
                        .child(self.composition.clone()),
                )
            })
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.open_context_menu(event.position, window, cx);
                }),
            )
            .child(menu_long_press(cx.listener(
                |this, position, window, cx| {
                    this.open_context_menu(*position, window, cx);
                },
            )));
        let scrollbar_view = cx.entity();
        let scrollbar = terminal_scrollbar::render(history, offset, rows, move |offset, _, cx| {
            scrollbar_view.update(cx, |view, cx| view.set_display_offset(offset, cx))
        });
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .w_full()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .on_scroll(cx.listener(Self::scroll_wheel))
                    .child(terminal_area)
                    .child(scrollbar),
            )
            .children(ContextPopup::overlay(&mut self.context_menu, window, cx))
            .when(!self.connected && !self.connecting, |view| {
                view.child(
                    div()
                        .flex_shrink_0()
                        .p_3()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .bg(cx.theme().background)
                        .text_color(cx.theme().foreground)
                        .border_t_1()
                        .border_color(cx.theme().border)
                        .text_sm()
                        .child(self.status.clone())
                        .child(
                            crate::ui::button("new-connection", true)
                                .label(tr_args(
                                    "terminal-connect-shortcut",
                                    &[("shortcut", &window.keystroke_text_for(&NewConnection, cx))],
                                ))
                                .ghost()
                                .on_click(|_, window, cx| {
                                    window.dispatch_action(Box::new(NewConnection), cx)
                                }),
                        ),
                )
            })
    }
}

impl Render for TerminalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let button =
            |id: &'static str, label: String, icon: Icon, pane: Pane, action: &dyn Action| {
                let selected = self.pane == pane;
                crate::ui::button(id, true)
                    .ghost()
                    .icon(icon)
                    .selected(selected)
                    .toggled(selected)
                    .accessibility_label(label.clone())
                    .tooltip_with_action(label, action, Some("SshWorkspace"))
                    .tooltip_placement(Placement::Right)
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.show_pane(pane, window, cx)),
                    )
            };
        let sidebar = div()
            .w(rems(SIDEBAR_WIDTH_REMS))
            .h_full()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .items_center()
            .py_2()
            .gap_1()
            .bg(cx.theme().sidebar)
            .border_r_1()
            .border_color(cx.theme().sidebar_border)
            .child(button(
                "ssh-view",
                tr("sidebar-terminal"),
                Icon::default().data(include_bytes!("../assets/icons/ssh.svg")),
                Pane::Terminal,
                &ShowTerminal,
            ))
            .child(button(
                "remote-files",
                tr("sidebar-files"),
                Icon::default().data(include_bytes!("../assets/icons/sftp.svg")),
                Pane::Files,
                &ShowFiles,
            ))
            .child(button(
                "transfer-tasks",
                tr("sidebar-transfers"),
                Icon::new(IconName::ArrowUpDown),
                Pane::Transfers,
                &ShowTransfers,
            ))
            .child(div().flex_1())
            .child(button(
                "settings-view",
                tr("settings-title"),
                Icon::new(IconName::Settings),
                Pane::Settings,
                &ShowSettings,
            ));
        let content = match self.pane {
            Pane::Terminal => self.render_terminal(window, cx).into_any_element(),
            Pane::Settings => self.settings.clone().into_any_element(),
            Pane::Files | Pane::Transfers => match &self.files_panel {
                Some(panel) => panel.clone().into_any_element(),
                None => div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap_3()
                    .text_color(cx.theme().muted_foreground)
                    .child(tr(if self.pane == Pane::Transfers {
                        "sidebar-transfers-connect-hint"
                    } else {
                        "sidebar-files-connect-hint"
                    }))
                    .child(
                        crate::ui::button("files-connect", true)
                            .track_focus(&self.files_connect_focus)
                            .label(tr("dialog-connect-title"))
                            .on_click(|_, window, cx| {
                                window.dispatch_action(Box::new(NewConnection), cx);
                            }),
                    )
                    .into_any_element(),
            },
        };
        div()
            .size_full()
            .flex()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .key_context("SshWorkspace")
            .on_action(cx.listener(|this, _: &ShowTerminal, window, cx| {
                this.show_pane(Pane::Terminal, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ShowFiles, window, cx| {
                this.show_pane(Pane::Files, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ShowTransfers, window, cx| {
                this.show_pane(Pane::Transfers, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ShowSettings, window, cx| {
                this.show_pane(Pane::Settings, window, cx)
            }))
            .child(sidebar)
            .child(div().flex_1().min_w_0().h_full().child(content))
    }
}

gpui_kit::actions!(
    terminal,
    [
        CopySelection,
        Paste,
        SendTab,
        SendBacktab,
        ShowFiles,
        ShowTransfers,
        ShowSettings,
        ShowTerminal
    ]
);

/// Convert native UTF-16 ranges to UTF-8 boundaries without splitting a scalar.
/// Native text services may ask for a subrange inside a surrogate pair.
fn utf16_range(
    text: &str,
    range: std::ops::Range<usize>,
) -> (std::ops::Range<usize>, std::ops::Range<usize>) {
    let total = text.encode_utf16().count();
    let start = range.start.min(total);
    let end = range.end.clamp(start, total);
    let boundary = |offset, round_up| {
        let mut units = 0;
        for (byte, ch) in text.char_indices() {
            if offset == units {
                return (byte, units);
            }
            let next = units + ch.len_utf16();
            if offset < next {
                return if round_up {
                    (byte + ch.len_utf8(), next)
                } else {
                    (byte, units)
                };
            }
            units = next;
        }
        (text.len(), total)
    };
    let (byte_start, utf16_start) = boundary(start, false);
    let (byte_end, utf16_end) = boundary(end, end != start);
    (byte_start..byte_end, utf16_start..utf16_end)
}

impl EntityInputHandler for TerminalView {
    fn text_for_range(
        &mut self,
        range: std::ops::Range<usize>,
        adjusted: &mut Option<std::ops::Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let (bytes, actual) = utf16_range(&self.composition, range);
        *adjusted = Some(actual);
        Some(self.composition[bytes].to_string())
    }
    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.composition_selection.clone(),
            reversed: false,
        })
    }
    fn marked_text_range(
        &self,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<std::ops::Range<usize>> {
        (!self.composition.is_empty()).then(|| 0..self.composition.encode_utf16().count())
    }
    fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.commit_composition(cx);
        window.notify_text_input_changed(&self.focus);
        cx.notify();
    }
    fn replace_text_in_range(
        &mut self,
        range: Option<std::ops::Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.update_composition(range, text, None);
        self.commit_composition(cx);
        window.notify_text_input_changed(&self.focus);
    }
    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<std::ops::Range<usize>>,
        text: &str,
        selection: Option<std::ops::Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.update_composition(range, text, selection);
        window.notify_text_input_changed(&self.focus);
        cx.notify();
    }
    fn bounds_for_range(
        &mut self,
        _: std::ops::Range<usize>,
        element: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let cursor = self.terminal.lock().content().cursor.point;
        Some(Bounds::new(
            point(
                element.left() + px(cursor.column.0 as f32 * self.metrics.width),
                element.top() + px(cursor.line.0.max(0) as f32 * self.metrics.height),
            ),
            size(px(self.metrics.width), px(self.metrics.height)),
        ))
    }
    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        Some(0)
    }
    fn accepts_text_input(&self, _: &mut Window, _: &mut Context<Self>) -> bool {
        self.connected
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{AppContext, TestAppContext, WindowOptions, test::TestWindowExt};

    #[gpui_kit::test]
    fn reconnect_preserves_measured_cell_size_before_layout(cx: &mut TestAppContext) {
        use iterm_core::ssh::{Authentication, HostKeyPolicy, SshConfig};
        let runtime = tokio::runtime::Runtime::new().unwrap();
        cx.update(crate::app::init_app);
        let (window, view) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |_, cx| {
                cx.new(|cx| TerminalView::new(runtime.handle().clone(), cx))
            })
            .unwrap()
        });
        window
            .update(cx, |_, window, cx| {
                view.update(cx, |view, cx| {
                    view.metrics = CellMetrics {
                        width: 13.,
                        height: 25.,
                    };
                    view.connect(
                        ConnectRequest {
                            config: SshConfig::new(
                                "127.0.0.1",
                                "test",
                                HostKeyPolicy::KnownHosts("/unused".into()),
                            ),
                            auth: Authentication::Password("test".into()),
                        },
                        window,
                        cx,
                    );
                    let dimensions = {
                        let terminal = view.terminal.lock();
                        (terminal.cell_width, terminal.cell_height)
                    };
                    view.disconnect(cx);
                    assert_eq!(dimensions, (13, 25));
                });
            })
            .unwrap();
    }

    #[gpui_kit::test]
    fn replaying_a_completed_session_does_not_report_a_queue_failure(cx: &mut TestAppContext) {
        use std::{cell::RefCell, rc::Rc};
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let (session, _observed, server) = runtime.block_on(crate::session::tests::start());
        let batch = runtime.block_on(async {
            let mut batch = vec![session.events.recv().await.unwrap()];
            session.send(Command::Write(b"exit\r".to_vec())).unwrap();
            loop {
                let event = session.events.recv().await.unwrap();
                let done = matches!(event, SessionEvent::Ended);
                batch.push(event);
                if done {
                    break;
                }
            }
            server.await.unwrap();
            batch
        });
        cx.update(crate::app::init_app);
        let (window, view) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |_, cx| {
                cx.new(|cx| TerminalView::new(runtime.handle().clone(), cx))
            })
            .unwrap()
        });
        let failures = Rc::new(RefCell::new(Vec::new()));
        let observed = failures.clone();
        let _subscription = cx.update(|cx| {
            cx.subscribe(&view, move |_, event, _| {
                if let Notice::Failed(error) = event {
                    observed.borrow_mut().push(error.clone());
                }
            })
        });
        window
            .update(cx, |_, window, cx| {
                view.update(cx, |view, cx| {
                    view.session = Some(session);
                    for event in batch {
                        view.event(event, window, cx);
                    }
                    assert_eq!(view.status, "Remote shell exited with status 7");
                })
            })
            .unwrap();
        assert!(failures.borrow().is_empty(), "{:?}", failures.borrow());
    }

    #[gpui_kit::test]
    fn tab_bindings_and_native_text_reach_the_remote_shell(cx: &mut TestAppContext) {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let (session, mut observed, server) = runtime.block_on(crate::session::tests::start());
        runtime.block_on(async {
            assert!(matches!(
                session.events.recv().await.unwrap(),
                SessionEvent::Ready(_)
            ));
        });
        cx.update(crate::app::init_app);
        let (window, view) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |_, cx| {
                cx.new(|cx| TerminalView::new(runtime.handle().clone(), cx))
            })
            .unwrap()
        });
        window
            .update(cx, |_, window, cx| {
                view.update(cx, |view, cx| {
                    view.session = Some(session);
                    view.connected = true;
                    view.focus.focus(window, cx);
                });
                window.render_frame(cx);
            })
            .unwrap();
        window
            .update(cx, |_, window, cx| {
                window.press("tab", cx);
                window.press("shift-tab", cx);
                window.press("ctrl-shift-2", cx);
                window.input("界", cx);
            })
            .unwrap();
        runtime.block_on(async {
            for expected in [b"\t".as_slice(), b"\x1b[Z", b"\0", "界".as_bytes()] {
                tokio::time::timeout(Duration::from_secs(2), async {
                    loop {
                        let actual = observed.recv().await.unwrap();
                        if actual.starts_with(b"resize:") {
                            continue;
                        }
                        assert_eq!(actual, expected);
                        break;
                    }
                })
                .await
                .expect("terminal key did not reach SSH");
            }
        });
        window
            .update(cx, |_, window, cx| {
                view.update(cx, |view, cx| {
                    view.terminal.lock().feed(b"\x1b[?1049h\x1b[?1007l");
                    cx.notify();
                });
                window.render_frame(cx);
                window.dispatch_event(
                    gpui_kit::PlatformInput::Scroll(gpui_kit::ScrollEvent {
                        position: view.read(cx).bounds.origin + point(px(10.), px(10.)),
                        delta: ScrollDelta::Lines(point(0., 2.)),
                        ..Default::default()
                    }),
                    cx,
                );
                window.input("!", cx);
            })
            .unwrap();
        runtime.block_on(async {
            assert_eq!(tokio::time::timeout(Duration::from_secs(2), observed.recv()).await.unwrap().unwrap(), b"!",
                "a remote application disabling alternate scroll must not receive wheel-generated arrows");
        });
        window
            .update(cx, |_, _, cx| {
                view.update(cx, |view, cx| view.disconnect(cx))
            })
            .unwrap();
        runtime.block_on(async {
            tokio::time::timeout(Duration::from_secs(2), server)
                .await
                .unwrap()
                .unwrap();
        });
    }

    #[gpui_kit::test]
    fn native_composition_preserves_partial_updates_and_commits_on_unmark(cx: &mut TestAppContext) {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let (session, mut observed, server) = runtime.block_on(crate::session::tests::start());
        runtime.block_on(async {
            assert!(matches!(
                session.events.recv().await.unwrap(),
                SessionEvent::Ready(_)
            ));
        });
        cx.update(crate::app::init_app);
        let (window, view) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |_, cx| {
                cx.new(|cx| TerminalView::new(runtime.handle().clone(), cx))
            })
            .unwrap()
        });
        window
            .update(cx, |_, window, cx| {
                view.update(cx, |view, cx| {
                    view.session = Some(session);
                    view.connected = true;
                    view.replace_and_mark_text_in_range(None, "a😀", Some(1..3), window, cx);
                    view.replace_and_mark_text_in_range(Some(1..3), "文", Some(0..1), window, cx);
                    let mut range = None;
                    assert_eq!(
                        view.text_for_range(0..2, &mut range, window, cx).unwrap(),
                        "a文"
                    );
                    assert_eq!(
                        view.selected_text_range(false, window, cx).unwrap().range,
                        1..2
                    );
                    view.unmark_text(window, cx);
                    view.unmark_text(window, cx);
                    view.replace_and_mark_text_in_range(None, "ni", Some(2..2), window, cx);
                    view.replace_text_in_range(None, "你", window, cx);
                    view.unmark_text(window, cx);
                    view.replace_text_in_range(None, "end", window, cx);
                })
            })
            .unwrap();
        runtime.block_on(async {
            for expected in ["a文", "你", "end"] {
                assert_eq!(
                    tokio::time::timeout(Duration::from_secs(2), observed.recv())
                        .await
                        .unwrap()
                        .unwrap(),
                    expected.as_bytes()
                );
            }
        });
        window
            .update(cx, |_, _, cx| {
                view.update(cx, |view, cx| view.disconnect(cx))
            })
            .unwrap();
        runtime.block_on(async {
            tokio::time::timeout(Duration::from_secs(2), server)
                .await
                .unwrap()
                .unwrap();
        });
    }

    #[gpui_kit::test]
    fn disconnected_status_does_not_cover_the_last_terminal_row(cx: &mut TestAppContext) {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        cx.update(gpui_kit::init);
        let (window, view) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |_, cx| {
                cx.new(|cx| TerminalView::new(runtime.handle().clone(), cx))
            })
            .unwrap()
        });
        window
            .update(cx, |_, window, cx| window.render_frame(cx))
            .unwrap();
        window
            .update(cx, |_, window, cx| {
                window.render_frame(cx);
                assert!(
                    view.read(cx).bounds.size.height < window.viewport_size().height,
                    "disconnected status must reserve space outside the terminal viewport"
                );
            })
            .unwrap();
    }

    #[gpui_kit::test]
    fn transport_failure_is_not_hidden_by_an_earlier_exit_status(cx: &mut TestAppContext) {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        cx.update(gpui_kit::init);
        let (window, view) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |_, cx| {
                cx.new(|cx| TerminalView::new(runtime.handle().clone(), cx))
            })
            .unwrap()
        });
        window
            .update(cx, |_, window, cx| {
                view.update(cx, |view, cx| {
                    view.event(
                        SessionEvent::Terminal(TerminalEvent::ExitStatus(0)),
                        window,
                        cx,
                    );
                    view.event(SessionEvent::Failed("Transport lost".into()), window, cx);
                    view.event(SessionEvent::Ended, window, cx);
                    assert_eq!(view.status, "Transport lost");
                })
            })
            .unwrap();
    }

    #[gpui_kit::test]
    fn terminal_uses_the_window_content_area_and_measured_cell_grid(cx: &mut TestAppContext) {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        cx.update(gpui_kit::init);
        let (window, view) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |_, cx| {
                cx.new(|cx| TerminalView::new(runtime.handle().clone(), cx))
            })
            .unwrap()
        });
        window
            .update(cx, |_, window, cx| {
                view.update(cx, |view, _| view.connected = true);
                window.render_frame(cx);
            })
            .unwrap();
        window
            .update(cx, |_, window, cx| {
                window.render_frame(cx);
                let view = view.read(cx);
                assert_eq!(view.bounds.size.height, window.viewport_size().height);
                assert_eq!(
                    view.bounds.size.width
                        + px(terminal_scrollbar::GUTTER_WIDTH)
                        + window.rem_size() * SIDEBAR_WIDTH_REMS,
                    window.viewport_size().width
                );
                assert_eq!(
                    view.terminal.lock().size(),
                    input::grid_size(
                        f32::from(view.bounds.size.width),
                        f32::from(view.bounds.size.height),
                        view.metrics.width,
                        view.metrics.height
                    )
                );
            })
            .unwrap();
    }
}
