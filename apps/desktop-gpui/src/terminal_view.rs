#[cfg(test)]
mod interaction_tests;
mod pointer;

use std::{rc::Rc, time::Duration};

use gpui_kit::{
    App, Bounds, ClipboardItem, Context, ElementInputHandler, EntityInputHandler, EventEmitter,
    FocusHandle, Focusable, KeyDownEvent, MouseButton, MouseDownEvent, Pixels, Point, Role,
    ScrollDelta, Subscription, Task, TestSupportExt, UTF16Selection, Window,
    component::{ActiveTheme, Icon, Sizable, Theme, menu::PopupMenu},
    div, point,
    prelude::*,
    px, rgb, size,
};
use iterm_core::{
    session::SessionManager,
    ssh::{TerminalEvent, TerminalSize as RemoteSize},
};
use terminal_alacritty::{Scroll, TermMode, TerminalSize};
use tokio::runtime::Handle;

use crate::{
    connection::ConnectRequest,
    files_backend::FilesBackend,
    i18n::tr,
    icons::Glyph,
    input,
    session::{
        Command, FilesSession, FilesSessionEvent, FilesTarget, HostKeyConfirmation, InputError,
        RemoteShell, Session, SessionEvent, TerminalTarget,
    },
    terminal_output::{SharedTerminal, TerminalModel},
    terminal_palette::TerminalPalette,
    terminal_preview::{self, CellMetrics},
    terminal_scrollbar,
    ui::{ContextPopup, menu_long_press},
};

pub enum Notice {
    ConfirmHostKey(HostKeyConfirmation),
    Connected,
    TitleChanged,
    GridChanged,
    FilesOpened(Box<FilesBackend>, Option<String>),
    ShellExited,
    Failed(String),
    Ended,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ShellState {
    Disconnected,
    Starting,
    Running,
    Closed,
    Signaled,
}

pub struct TerminalView {
    runtime: Handle,
    manager: SessionManager,
    focus: FocusHandle,
    terminal: SharedTerminal,
    _theme: Subscription,
    session: Option<Session>,
    endpoint: Option<String>,
    remote_shell: Option<RemoteShell>,
    opening_files: Option<Task<()>>,
    _reader: Option<Task<()>>,
    _redraw_reader: Option<Task<()>>,
    state: ShellState,
    session_error: Option<String>,
    shell_title: Option<String>,
    redraw_paused: bool,
    redraw_pending: bool,
    displayed: Option<Rc<terminal_preview::GridFrame>>,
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
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl TerminalView {
    pub fn new_shared(runtime: Handle, manager: SessionManager, cx: &mut Context<Self>) -> Self {
        Self {
            runtime,
            manager,
            focus: cx.focus_handle(),
            terminal: TerminalModel::shared(
                TerminalSize {
                    columns: 80,
                    rows: 24,
                },
                TerminalPalette::active(cx),
            ),
            // Background tabs must answer color queries even while they are not rendered.
            _theme: cx.observe_global::<Theme>(|view, cx| {
                let mut model = view.terminal.lock();
                let palette = TerminalPalette::active(cx);
                if std::ptr::eq(model.palette, palette) {
                    return;
                }
                model.palette = palette;
                drop(model);
                view.redraw(cx);
            }),
            session: None,
            endpoint: None,
            remote_shell: None,
            opening_files: None,
            _reader: None,
            _redraw_reader: None,
            state: ShellState::Disconnected,
            session_error: None,
            shell_title: None,
            redraw_paused: false,
            redraw_pending: false,
            displayed: None,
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

    pub(crate) fn endpoint(&self) -> Option<&str> {
        self.endpoint.as_deref()
    }

    pub fn is_connected(&self) -> bool {
        self.state == ShellState::Running
    }

    pub(crate) fn is_starting(&self) -> bool {
        self.state == ShellState::Starting
    }

    pub(crate) fn pause_redraw(&mut self) {
        self.redraw_paused = true;
    }

    pub(crate) fn resume_redraw(&mut self, cx: &mut Context<Self>) {
        self.redraw_paused = false;
        if std::mem::take(&mut self.redraw_pending) {
            self.redraw(cx);
        }
    }

    pub fn shell_title(&self) -> Option<&str> {
        self.shell_title.as_deref()
    }

    pub fn connect(
        &mut self,
        request: ConnectRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open(
            TerminalTarget::Ssh(self.manager.clone(), request),
            window,
            cx,
        );
    }

    pub fn open_local(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open(TerminalTarget::Local, window, cx);
    }

    fn open(&mut self, target: TerminalTarget, window: &mut Window, cx: &mut Context<Self>) {
        self.disconnect(cx);
        self.endpoint = match &target {
            TerminalTarget::Local => None,
            TerminalTarget::Ssh(_, request) => Some(crate::connection::connection_address(
                &request.config.username,
                &request.config.host,
                request.config.port,
            )),
        };
        self.scroll_pixels = 0.;
        let size = self.terminal.lock().size();
        self.terminal = TerminalModel::shared(size, TerminalPalette::active(cx));
        {
            let mut terminal = self.terminal.lock();
            terminal.cell_width = self.metrics.width as u16;
            terminal.cell_height = self.metrics.height as u16;
        }
        self.shell_title = None;
        self.state = ShellState::Starting;
        self.session_error = None;
        let session = Session::open(
            &self.runtime,
            target,
            self.remote_size(),
            self.terminal.clone(),
        );
        let events = session.events.clone();
        let redraws = session.redraws.clone();
        self.session = Some(session);
        self._reader = Some(cx.spawn_in(window, async move |this, cx| {
            while let Ok(event) = events.recv().await {
                if cx
                    .update(|_, cx| {
                        this.update(cx, |this, cx| {
                            this.event(event, cx);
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
                    .update(|_, cx| this.update(cx, |this, cx| this.redraw(cx)))
                    .is_err()
                {
                    break;
                }
                // Only repaint notifications are throttled. The background
                // parser keeps draining output, with one pending invalidation.
                cx.background_executor()
                    .timer(Duration::from_millis(4))
                    .await;
            }
        }));
        cx.notify();
    }

    pub fn disconnect(&mut self, cx: &mut Context<Self>) {
        self.finish_drag();
        self.opening_files = None;
        self.remote_shell = None;
        self._reader = None;
        self._redraw_reader = None;
        self.session = None;
        self.state = ShellState::Disconnected;
        self.composition.clear();
        self.composition_selection = 0..0;
        cx.notify();
    }

    pub(crate) fn grid_size(&self) -> TerminalSize {
        self.terminal.lock().size()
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

    fn event(&mut self, event: SessionEvent, cx: &mut Context<Self>) {
        match event {
            SessionEvent::ConfirmHostKey(prompt) => cx.emit(Notice::ConfirmHostKey(prompt)),
            SessionEvent::Ready(remote_shell) => {
                self.remote_shell = remote_shell;
                self.state = ShellState::Running;
                // Use the current grid if layout changed while the shell was starting.
                self.send(Command::Resize(self.remote_size()), cx);
                if self.is_connected() {
                    cx.emit(Notice::Connected);
                }
            }
            SessionEvent::Terminal(TerminalEvent::ExitSignal { .. }) => {
                self.state = ShellState::Signaled;
            }
            SessionEvent::Terminal(TerminalEvent::Closed) if self.state == ShellState::Running => {
                self.state = ShellState::Closed;
            }
            SessionEvent::Failed(error) => {
                self.state = ShellState::Disconnected;
                self.session_error = Some(error.clone());
                cx.emit(Notice::Failed(error));
            }
            SessionEvent::Ended => {
                // Only an orderly close of this shell channel closes its tab.
                // A transport failure takes precedence over earlier channel events.
                let shell_exited = self.state == ShellState::Closed;
                self.state = ShellState::Disconnected;
                self.session = None;
                self.redraw(cx);
                if shell_exited {
                    cx.emit(Notice::ShellExited);
                } else {
                    cx.emit(Notice::Ended);
                }
            }
            SessionEvent::Terminal(_) => {}
        }
    }

    fn send(&mut self, command: Command, cx: &mut Context<Self>) {
        let Some(session) = &self.session else { return };
        let writing = matches!(command, Command::Write(_));
        match session.send(command) {
            Ok(()) if writing && self.session_error.take().is_some() => cx.notify(),
            // The worker delivers the authoritative end or failure event.
            Ok(()) | Err(InputError::Closed) => {}
            Err(error) => {
                self.session_error = Some(error.message());
                cx.notify();
            }
        }
    }

    fn write_text(&mut self, text: &str, cx: &mut Context<Self>) {
        if self.is_connected() && !text.is_empty() {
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
        if self.is_connected()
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

    fn redraw(&mut self, cx: &mut Context<Self>) {
        if self.redraw_paused {
            self.redraw_pending = true;
            return;
        }
        if let Some(title) = self.terminal.lock().title.take() {
            self.shell_title = Some(title);
            cx.emit(Notice::TitleChanged);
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
        if self.redraw_paused {
            return;
        }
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
            cx.emit(Notice::GridChanged);
            if self.is_connected() {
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
        if !self.is_connected() || !self.composition.is_empty() {
            return;
        }
        let mode = self.terminal.lock().content().mode;
        if let Some(bytes) = input::encode_key(&event.keystroke, mode) {
            self.write_input(bytes, cx);
            cx.stop_propagation();
        }
    }

    fn open_files_here(&mut self, _: &OpenFilesHere, window: &mut Window, cx: &mut Context<Self>) {
        let Some(shell) = self.remote_shell.clone() else {
            return;
        };
        if !self.is_connected() || self.opening_files.is_some() {
            return;
        }
        let directory = self.terminal.lock().sftp_directory();
        let session = FilesSession::open(
            &self.runtime,
            self.manager.clone(),
            FilesTarget::Shell(shell),
        );
        self.opening_files = Some(cx.spawn_in(window, async move |this, cx| {
            let event = session.events.recv().await;
            let _ = cx.update(|window, cx| {
                this.update(cx, |this, cx| {
                    this.opening_files = None;
                    match event {
                        Ok(FilesSessionEvent::Ready(backend)) => {
                            cx.emit(Notice::FilesOpened(backend, directory))
                        }
                        Ok(FilesSessionEvent::Failed(error)) => {
                            let _answer = window.prompt(
                                gpui_kit::PromptLevel::Warning,
                                &tr("terminal-open-files-here"),
                                Some(&error),
                                &[gpui_kit::PromptButton::new(tr("dialog-close"))],
                                cx,
                            );
                        }
                        _ => {}
                    }
                    cx.notify();
                })
            });
        }));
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
                    Glyph::Copy,
                    self.copyable_text().is_some(),
                    false,
                ))
                .item(crate::ui::menu_action(
                    "terminal-paste",
                    Paste,
                    &self.focus,
                    Glyph::ClipboardPaste,
                    self.is_connected(),
                    false,
                ))
                .when(self.is_connected() && self.remote_shell.is_some(), |menu| {
                    menu.separator().item(crate::ui::menu_action(
                        "terminal-open-files-here",
                        OpenFilesHere,
                        &self.focus,
                        Glyph::Sftp,
                        self.opening_files.is_none(),
                        false,
                    ))
                })
        });
        self.context_menu = Some(ContextPopup::open(popup, position, window, cx, |this| {
            this.context_menu = None;
        }));
    }
}

impl Render for TerminalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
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
        if !self.redraw_paused || self.displayed.is_none() {
            self.displayed = Some(Rc::new(terminal_preview::GridFrame::new(
                &self.terminal.lock(),
                metrics,
                cx,
            )));
        }
        let frame = self.displayed.as_ref().expect("terminal frame initialized");
        let terminal_area = div()
            .id("ssh-terminal")
            .key_context(if self.is_connected() {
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
            .bg(rgb(frame.background))
            .text_color(rgb(frame.palette.foreground))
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
            .on_action(cx.listener(Self::open_files_here))
            .child(frame.canvas())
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
                        .left(frame.cursor_position.x)
                        .top(frame.cursor_position.y)
                        .bg(rgb(frame.palette.composition_background))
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
        let scrollbar = terminal_scrollbar::render(
            frame.history,
            frame.offset,
            frame.row_count(),
            move |offset, _, cx| {
                scrollbar_view.update(cx, |view, cx| view.set_display_offset(offset, cx))
            },
        );
        div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .when(
                self.session_error.is_some()
                    || (!self.is_connected() && !self.is_starting() && self.endpoint.is_some()),
                |pane| {
                    let lost = !self.is_connected() && !self.is_starting();
                    let error = self
                        .session_error
                        .clone()
                        .unwrap_or_else(|| tr("session-ended"));
                    pane.child(
                        div()
                            .id("terminal-error")
                            .test_support()
                            .role(Role::Alert)
                            .aria_label(error.clone())
                            .flex()
                            .items_center()
                            .gap_2()
                            .px_3()
                            .py_2()
                            .flex_none()
                            .text_sm()
                            .border_b_1()
                            .border_color(cx.theme().border)
                            .bg(cx.theme().danger.opacity(0.07))
                            .child(Icon::new(Glyph::Info).small().text_color(cx.theme().danger))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .when(lost, |text| {
                                        text.child(
                                            div()
                                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                .child(tr("connection-lost")),
                                        )
                                    })
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(cx.theme().muted_foreground)
                                            .child(error),
                                    ),
                            )
                            .when(lost, |banner| {
                                let focus = self.focus.clone();
                                banner.child(
                                    crate::ui::button("reconnect-terminal", true)
                                        .small()
                                        .icon(Glyph::RefreshCw)
                                        .label(tr("session-reconnect"))
                                        .on_click(move |_, window, cx| {
                                            focus.dispatch_action(&Reconnect, window, cx)
                                        }),
                                )
                            }),
                    )
                },
            )
            .child(
                div()
                    .relative()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .on_scroll(cx.listener(Self::scroll_wheel))
                    .child(terminal_area)
                    .when_some(scrollbar, |view, scrollbar| {
                        view.child(scrollbar.capture_any_mouse_down(cx.listener(
                            |this, event: &MouseDownEvent, window, cx| {
                                if event.button == MouseButton::Left {
                                    this.focus.focus(window, cx);
                                }
                            },
                        )))
                    }),
            )
            .children(ContextPopup::overlay(&mut self.context_menu, window, cx))
    }
}

gpui_kit::actions!(
    terminal,
    [
        CopySelection,
        Reconnect,
        OpenFilesHere,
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
        self.is_connected()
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
                cx.new(|cx| {
                    TerminalView::new_shared(runtime.handle().clone(), SessionManager::new(), cx)
                })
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
    fn background_shell_titles_are_retained_for_their_own_tab(cx: &mut TestAppContext) {
        use crate::terminal_output::TerminalOutput;
        let runtime = tokio::runtime::Runtime::new().unwrap();
        cx.update(gpui_kit::init);
        let manager = SessionManager::new();
        let (window, _) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |_, cx| {
                cx.new(|cx| TerminalView::new_shared(runtime.handle().clone(), manager.clone(), cx))
            })
            .unwrap()
        });
        let background = cx.update(|cx| {
            cx.new(|cx| TerminalView::new_shared(runtime.handle().clone(), manager, cx))
        });
        window
            .update(cx, |_, window, cx| {
                window.set_window_title("Foreground");
                background.update(cx, |term, cx| {
                    let (redraws, _) = async_channel::bounded(1);
                    let mut output = TerminalOutput::new(term.terminal.clone(), redraws);
                    output.feed_chunk(b"\x1b]2;Background\x07");
                    term.redraw(cx);
                    assert_eq!(term.shell_title(), Some("Background"));
                });
            })
            .unwrap();
        let mut visual = gpui_kit::VisualTestContext::from_window(window, cx);
        assert_eq!(visual.window_title().as_deref(), Some("Foreground"));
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
                cx.new(|cx| {
                    TerminalView::new_shared(runtime.handle().clone(), SessionManager::new(), cx)
                })
            })
            .unwrap()
        });
        let notices = Rc::new(RefCell::new(Vec::new()));
        let observed = notices.clone();
        let _subscription = cx.update(|cx| {
            cx.subscribe(&view, move |_, notice, _| match notice {
                Notice::Connected => observed.borrow_mut().push("connected"),
                Notice::ShellExited => observed.borrow_mut().push("shell exited"),
                Notice::Ended => panic!("orderly shell exit reported as disconnect"),
                Notice::Failed(error) => panic!("{error}"),
                _ => {}
            })
        });
        window
            .update(cx, |_, _, cx| {
                view.update(cx, |view, cx| {
                    view.session = Some(session);
                    for event in batch {
                        view.event(event, cx);
                    }
                    assert!(!view.is_connected());
                })
            })
            .unwrap();
        assert_eq!(*notices.borrow(), ["connected", "shell exited"]);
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
                cx.new(|cx| {
                    TerminalView::new_shared(runtime.handle().clone(), SessionManager::new(), cx)
                })
            })
            .unwrap()
        });
        window
            .update(cx, |_, window, cx| {
                view.update(cx, |view, cx| {
                    view.session = Some(session);
                    view.state = ShellState::Running;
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
                cx.new(|cx| {
                    TerminalView::new_shared(runtime.handle().clone(), SessionManager::new(), cx)
                })
            })
            .unwrap()
        });
        window
            .update(cx, |_, window, cx| {
                view.update(cx, |view, cx| {
                    view.session = Some(session);
                    view.state = ShellState::Running;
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
    fn disconnected_view_has_no_connection_footer(cx: &mut TestAppContext) {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        cx.update(gpui_kit::init);
        let (window, view) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |_, cx| {
                cx.new(|cx| {
                    TerminalView::new_shared(runtime.handle().clone(), SessionManager::new(), cx)
                })
            })
            .unwrap()
        });
        window
            .update(cx, |_, window, cx| window.render_frame(cx))
            .unwrap();
        window
            .update(cx, |_, window, cx| {
                window.render_frame(cx);
                assert!(window.try_find("new-connection").is_none());
                assert_eq!(
                    view.read(cx).bounds.size.height,
                    window.viewport_size().height
                );
            })
            .unwrap();
    }

    #[gpui_kit::test]
    fn transport_failures_and_signaled_shells_remain_disconnected(cx: &mut TestAppContext) {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        cx.update(gpui_kit::init);
        let (window, view) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |_, cx| {
                cx.new(|cx| {
                    TerminalView::new_shared(runtime.handle().clone(), SessionManager::new(), cx)
                })
            })
            .unwrap()
        });
        let notices = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let observed = notices.clone();
        let _subscription = cx.update(|cx| {
            cx.subscribe(&view, move |_, notice, _| match notice {
                Notice::ShellExited => panic!("transport failure closed the tab"),
                Notice::Failed(error) => observed.borrow_mut().push(error.clone()),
                Notice::Ended => observed.borrow_mut().push("ended".to_string()),
                _ => {}
            })
        });
        window
            .update(cx, |_, _, cx| {
                view.update(cx, |view, cx| {
                    view.event(SessionEvent::Ready(None), cx);
                    view.event(SessionEvent::Terminal(TerminalEvent::ExitStatus(0)), cx);
                    view.event(SessionEvent::Failed("Transport lost".into()), cx);
                    view.event(SessionEvent::Ended, cx);
                    assert!(!view.is_connected());

                    view.event(SessionEvent::Ready(None), cx);
                    view.event(
                        SessionEvent::Terminal(TerminalEvent::ExitSignal {
                            signal: "KILL".into(),
                            core_dumped: false,
                            message: String::new(),
                        }),
                        cx,
                    );
                    view.event(SessionEvent::Terminal(TerminalEvent::Closed), cx);
                    view.event(SessionEvent::Ended, cx);
                    assert!(!view.is_connected());
                })
            })
            .unwrap();
        assert_eq!(*notices.borrow(), ["Transport lost", "ended", "ended"]);
    }

    #[gpui_kit::test]
    fn terminal_uses_the_window_content_area_and_measured_cell_grid(cx: &mut TestAppContext) {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        cx.update(gpui_kit::init);
        let (window, view) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |_, cx| {
                cx.new(|cx| {
                    TerminalView::new_shared(runtime.handle().clone(), SessionManager::new(), cx)
                })
            })
            .unwrap()
        });
        window
            .update(cx, |_, window, cx| {
                view.update(cx, |view, _| view.state = ShellState::Running);
                window.render_frame(cx);
            })
            .unwrap();
        window
            .update(cx, |_, window, cx| {
                window.render_frame(cx);
                let view = view.read(cx);
                assert_eq!(view.bounds.size, window.viewport_size());
                assert!(window.try_find("terminal-scrollbar").is_none());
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
