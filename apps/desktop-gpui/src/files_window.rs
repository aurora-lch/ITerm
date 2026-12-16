mod file_actions;
mod file_menu;
mod remote_file;
mod transfer_progress;
mod transfers;

#[cfg(test)]
pub(crate) use tests::transfer_tests::wait_for_transfer_signal;

use remote_file::RemoteFile;
pub(crate) use transfers::TransferList;
use transfers::{Transfer, Transfers};

use std::path::PathBuf;

use gpui_kit::{
    App, Context, Div, ElementId, Entity, FocusHandle, Focusable, Hsla, InteractiveText,
    MouseButton, PathPromptOptions, Pixels, PromptButton, PromptLevel, ScrollStrategy,
    SharedString, Size, StyledText, Subscription, Task, TestSupportExt, UniformListScrollHandle,
    Window,
    base::motion::{Interpolate, Transition, TransitionState},
    component::{
        ActiveTheme, Icon, Sizable, WindowExt,
        button::ButtonVariants,
        empty::{Empty, EmptyHeader, EmptyMedia, EmptyMediaVariant, EmptyTitle},
        input::{Input, InputEvent, InputState},
        label::Label,
        notification::Notification,
        scroll::{ScrollableElement, Scrollbar},
        spinner::Spinner,
        tooltip::Tooltip,
    },
    container_query, div,
    prelude::*,
    uniform_list,
};
use iterm_core::ssh::ConnectionState;
use iterm_files::display_remote_path;
use tokio::task::{AbortHandle, JoinHandle};

use crate::{
    files_backend::{FilesBackend, RemoteEntry},
    i18n::{tr, tr_args, tr_count},
    icons::Glyph,
    scroll_area::with_vertical_scrollbar,
    ui::ContextPopup,
};

enum Operation {
    Picker { _response: Task<()> },
    Listing { task: AbortHandle, refreshing: bool },
    Changing(AbortHandle),
}

impl Drop for Operation {
    fn drop(&mut self) {
        if let Self::Listing { task, .. } | Self::Changing(task) = self {
            task.abort();
        }
    }
}

pub enum InitialDirectory {
    Default,
    FromShell(Option<String>),
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum SortColumn {
    #[default]
    Name,
    Size,
    Modified,
    Permissions,
}

#[derive(Clone, Copy)]
enum History {
    Back,
    Forward,
}

pub struct FilesWindow {
    back: Vec<String>,
    forward: Vec<String>,
    navigating: Option<History>,
    editing_path: bool,
    sort: SortColumn,
    descending: bool,
    last_download: Option<(String, PathBuf)>,
    endpoint: String,
    backend: FilesBackend,
    directory: Option<String>,
    path_input: Entity<InputState>,
    path_edited: bool,
    _path_subscription: Subscription,
    entries: Vec<RemoteEntry>,
    // Position in the displayed list, including the parent row. Reconciled by path on refresh.
    selected_row: Option<usize>,
    list_focus: FocusHandle,
    clipboard: Option<file_actions::RemoteClipboard>,
    file_menu: Option<ContextPopup>,
    scroll: UniformListScrollHandle,
    operation: Option<Operation>,
    transfers: Transfers,
    closing: bool,
    status: String,
    _disconnect: Task<()>,
}

impl FilesWindow {
    pub fn new(
        backend: FilesBackend,
        initial_directory: InitialDirectory,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let path_input = cx.new(|cx| InputState::new(window, cx).placeholder(tr("files-path")));
        let path_subscription =
            cx.subscribe_in(&path_input, window, |this, input, event, window, cx| {
                if matches!(event, InputEvent::Change) {
                    this.path_edited = true;
                }
                if matches!(event, InputEvent::PressEnter { .. }) && this.ready() {
                    let value = input.read(cx).value();
                    if value.is_empty() {
                        let path =
                            display_remote_path(this.directory.as_deref().unwrap_or_default());
                        this.path_edited = false;
                        input.update(cx, |field, cx| field.set_value(path, window, cx));
                        return;
                    }
                    if value.contains('\0') {
                        return;
                    }
                    let path = match &this.directory {
                        Some(base) if !this.path_edited => base.clone(),
                        Some(base) if !value.starts_with('/') => {
                            format!("{}/{value}", base.trim_end_matches('/'))
                        }
                        _ => value.to_string(),
                    };
                    this.editing_path = false;
                    this.list_focus.focus(window, cx);
                    this.list(path, None, window, cx);
                }
            });

        let disconnect = Self::watch_disconnect(&backend, window, cx);
        cx.defer_in(window, move |this, window, cx| match initial_directory {
            InitialDirectory::Default => this.list(".".into(), None, window, cx),
            InitialDirectory::FromShell(Some(path)) => {
                this.list_directory(path, None, true, window, cx)
            }
            InitialDirectory::FromShell(None) => this.list(
                ".".into(),
                Some(tr("files-shell-directory-unknown")),
                window,
                cx,
            ),
        });
        Self {
            back: Vec::new(),
            forward: Vec::new(),
            navigating: None,
            editing_path: false,
            sort: SortColumn::Name,
            descending: false,
            last_download: None,
            endpoint: backend.host.clone(),
            backend,
            directory: None,
            path_input,
            path_edited: false,
            _path_subscription: path_subscription,
            entries: Vec::new(),
            selected_row: None,
            list_focus: cx.focus_handle().tab_stop(true),
            clipboard: None,
            file_menu: None,
            scroll: UniformListScrollHandle::default(),
            operation: None,
            transfers: Transfers::default(),
            closing: false,
            status: String::new(),
            _disconnect: disconnect,
        }
    }

    fn watch_disconnect(
        backend: &FilesBackend,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        let mut closed = backend.closed.clone();
        cx.spawn_in(window, async move |this, cx| {
            let _ = closed
                .wait_for(|state| *state != ConnectionState::Connected)
                .await;
            let _ = this.update(cx, |this, cx| {
                // The transfer worker cancels its network I/O on disconnect. Let it finish
                // reporting the outcome of local publication after a successful SFTP CLOSE.
                this.operation = None;
                this.transfers.release_queue();
                this.status = tr("files-disconnected");
                cx.notify();
            });
        })
    }

    pub(crate) fn reconnect(
        &mut self,
        backend: FilesBackend,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self._disconnect = Self::watch_disconnect(&backend, window, cx);
        self.backend = backend;
        self.resume_waiting(window, cx);
        self.list(
            self.directory.clone().unwrap_or_else(|| ".".into()),
            None,
            window,
            cx,
        );
    }

    pub(crate) fn with_endpoint(mut self, endpoint: String) -> Self {
        self.endpoint = endpoint;
        self
    }

    pub(crate) fn endpoint(&self) -> &str {
        &self.endpoint
    }

    pub(crate) fn connected(&self) -> bool {
        !self.closing && self.backend.is_open()
    }

    fn ready(&self) -> bool {
        self.connected()
            && self.operation.is_none()
            && self.transfers.saving_batches == 0
            && !self.transfers.uploading()
    }

    fn parent_directory(&self) -> Option<&str> {
        let path = self.directory.as_deref()?.trim_end_matches('/');
        let (parent, _) = path.rsplit_once('/')?;
        Some(if parent.is_empty() { "/" } else { parent })
    }

    fn first_entry_row(&self) -> usize {
        usize::from(self.parent_directory().is_some())
    }

    fn selected_entry(&self) -> Option<&RemoteEntry> {
        self.entries
            .get(self.selected_row?.checked_sub(self.first_entry_row())?)
    }

    fn select_row(&mut self, row: usize, cx: &mut Context<Self>) {
        if self.ready() && self.selected_row != Some(row) {
            self.selected_row = Some(row);
            cx.notify();
        }
    }

    fn move_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        let row_count = self.entries.len() + self.first_entry_row();
        if !self.ready() || row_count == 0 {
            return;
        }
        let last = row_count - 1;
        let row = match self.selected_row {
            Some(row) => row.saturating_add_signed(delta).min(last),
            None if delta < 0 => last,
            None => 0,
        };
        self.scroll.scroll_to_item(row, ScrollStrategy::Nearest);
        self.selected_row = Some(row);
        cx.notify();
    }

    fn open_selected_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(row) = self.selected_row {
            self.open_row(row.checked_sub(self.first_entry_row()), window, cx);
        }
    }

    fn navigate(&mut self, direction: History, window: &mut Window, cx: &mut Context<Self>) {
        let stack = match direction {
            History::Back => &self.back,
            History::Forward => &self.forward,
        };
        if self.ready()
            && let Some(path) = stack.last().cloned()
        {
            self.navigating = Some(direction);
            self.list(path, None, window, cx);
        }
    }

    fn sort_entries(&self, entries: &mut [RemoteEntry]) {
        entries.sort_by(|a, b| {
            let order = match self.sort {
                SortColumn::Name => a.name.cmp(&b.name),
                SortColumn::Size => a.size.cmp(&b.size),
                SortColumn::Modified => a.modified.cmp(&b.modified),
                SortColumn::Permissions => a.permissions.cmp(&b.permissions),
            }
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.path.cmp(&b.path));
            b.kind
                .is_dir()
                .cmp(&a.kind.is_dir())
                .then(if self.descending {
                    order.reverse()
                } else {
                    order
                })
        });
    }

    fn sort_by(&mut self, column: SortColumn, cx: &mut Context<Self>) {
        self.descending = self.sort == column && !self.descending;
        self.sort = column;
        let selected = self.selected_entry().map(|e| e.path.clone());
        let mut entries = std::mem::take(&mut self.entries);
        self.sort_entries(&mut entries);
        self.entries = entries;
        if let Some(path) = selected
            && let Some(ix) = self.entries.iter().position(|e| e.path == path)
        {
            let row = ix + self.first_entry_row();
            self.selected_row = Some(row);
            self.scroll.scroll_to_item(row, ScrollStrategy::Nearest);
        }
        cx.notify();
    }

    fn apply_listing(&mut self, directory: String, mut entries: Vec<RemoteEntry>) {
        if self.sort != SortColumn::Name || self.descending {
            self.sort_entries(&mut entries);
        }
        let navigation = self.navigating.take();
        if self.directory.as_ref() != Some(&directory) {
            if let Some(current) = self.directory.take() {
                match navigation {
                    Some(History::Back) => {
                        self.back.pop();
                        self.forward.push(current);
                    }
                    Some(History::Forward) => {
                        self.forward.pop();
                        self.back.push(current);
                    }
                    None => {
                        self.forward.clear();
                        self.back.push(current);
                    }
                }
            }
            self.scroll.scroll_to_item_strict(0, ScrollStrategy::Top);
            self.selected_row = None;
        } else if let Some(previous) = self.selected_entry() {
            self.selected_row = entries
                .iter()
                .position(|entry| entry.path == previous.path)
                .map(|index| self.first_entry_row() + index);
        }
        self.directory = Some(directory);
        self.entries = entries;
    }

    fn open_row(&mut self, index: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let path = match index {
            Some(index) => self
                .entries
                .get(index)
                .filter(|entry| entry.kind.is_dir())
                .map(|entry| entry.path.as_str()),
            None => self.parent_directory(),
        };
        if self.ready()
            && let Some(path) = path
        {
            self.list(path.to_owned(), None, window, cx);
        }
    }

    pub(crate) fn busy_operation(&self) -> Option<String> {
        if matches!(self.operation, Some(Operation::Changing(_))) {
            return Some(self.status.clone());
        }
        if let Some(upload) = self.transfers.active_upload() {
            return Some(tr_args("files-uploading", &[("name", &upload.name())]));
        }
        if let Some(download) = self.transfers.active_download() {
            return Some(tr_args("files-downloading", &[("name", &download.name())]));
        }
        self.transfers
            .next_queued()
            .map(|upload| tr_args("files-task-upload", &[("name", &upload.name())]))
    }

    pub(crate) fn cancel_pending(&mut self) {
        // A completed request can already have queued its UI callback. Prevent it
        // from starting a directory refresh after this tab has been closed.
        self.closing = true;
        self.transfers.cancel_transfers();
        self.operation = None;
        self.transfers.release_queue();
    }

    fn run<T: Send + 'static>(
        &mut self,
        task: JoinHandle<Result<T, String>>,
        operation: impl FnOnce(AbortHandle) -> Operation,
        finish: impl FnOnce(&mut Self, Result<T, String>, &mut Window, &mut Context<Self>) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.operation = Some(operation(task.abort_handle()));
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await.unwrap_or_else(|error| Err(error.to_string()));
            let _ = cx.update(|window, cx| {
                this.update(cx, |this, cx| {
                    this.operation = None;
                    if this.connected() {
                        finish(this, result, window, cx);
                    }
                    cx.notify();
                })
            });
        })
        .detach();
        cx.notify();
    }

    fn list(
        &mut self,
        path: String,
        transfer_result: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.list_directory(path, transfer_result, false, window, cx);
    }

    fn list_directory(
        &mut self,
        path: String,
        transfer_result: Option<String>,
        fallback_to_default: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.connected() || self.operation.is_some() {
            return;
        }
        let reported = fallback_to_default.then(|| path.clone());
        let retry = path.clone();
        self.editing_path = false;
        self.status = transfer_result.clone().unwrap_or_default();
        let refreshing = self.directory.as_ref() == Some(&path);
        let backend = self.backend.clone();
        let task = self
            .backend
            .runtime
            .spawn(async move { backend.list(path).await });
        self.run(
            task,
            |task| Operation::Listing { task, refreshing },
            move |this, result, window, cx| {
                match result {
                    Ok((directory, entries)) => {
                        this.apply_listing(directory, entries);
                        this.status = transfer_result.unwrap_or_default();
                    }
                    Err(error) => {
                        let direction = this.navigating.take();
                        if let Some(path) = reported {
                            let notice = tr_args(
                                "files-reported-directory-error",
                                &[("path", &path), ("error", &error)],
                            );
                            this.list(".".into(), Some(notice), window, cx);
                            return;
                        }
                        this.status = match transfer_result {
                            Some(message) => tr_args(
                                "files-refresh-error",
                                &[("message", &message), ("error", &error)],
                            ),
                            None => tr_args("files-load-error", &[("error", &error)]),
                        };
                        this.notify_listing_error(retry, direction, window, cx);
                    }
                }
                let path = display_remote_path(this.directory.as_deref().unwrap_or_default());
                this.path_edited = false;
                this.path_input
                    .update(cx, |field, cx| field.set_value(path, window, cx));
                this.dispatch_uploads(window, cx);
            },
            window,
            cx,
        );
    }

    fn notify_listing_error(
        &self,
        retry: String,
        direction: Option<History>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let panel = cx.weak_entity();
        let notification = Notification::error(self.status.clone()).action(move |_, _, cx| {
            let panel = panel.clone();
            let path = retry.clone();
            crate::ui::button("retry-listing", true)
                .small()
                .label(tr("files-retry"))
                .on_click(cx.listener(move |toast, _, window, cx| {
                    toast.dismiss(window, cx);
                    let _ = panel.update(cx, |files, cx| {
                        if !files.ready() {
                            return;
                        }
                        files.navigating = direction.filter(|dir| {
                            let stack = match dir {
                                History::Back => &files.back,
                                History::Forward => &files.forward,
                            };
                            stack.last() == Some(&path)
                        });
                        files.list(path.clone(), None, window, cx);
                    });
                }))
        });
        window.push_notification(notification, cx);
    }

    fn can_choose_upload(&self) -> bool {
        self.connected() && self.directory.is_some() && self.operation.is_none()
    }

    fn choose_upload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_choose_upload() {
            return;
        }
        let Some(directory) = self.directory.clone() else {
            return;
        };
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some(tr("files-picker-upload").into()),
        });
        let response = cx.spawn_in(window, async move |this, cx| {
            let paths = picker.await.unwrap_or_else(|error| Err(error.into()));
            let _ = cx.update(|window, cx| {
                this.update(cx, |this, cx| {
                    this.operation = None;
                    if this.connected() {
                        match paths {
                            Ok(Some(paths)) => this.enqueue_uploads(paths, directory, window, cx),
                            Ok(None) => {}
                            Err(error) => {
                                this.status =
                                    tr_args("files-picker-error", &[("error", &error.to_string())])
                            }
                        }
                    }
                    this.dispatch_uploads(window, cx);
                    cx.notify();
                })
            });
        });
        self.operation = Some(Operation::Picker {
            _response: response,
        });
        cx.notify();
    }

    fn selected_file(&self) -> Option<&RemoteEntry> {
        self.selected_entry().filter(|entry| entry.kind.is_file())
    }

    fn choose_download(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.ready() {
            return;
        }
        let Some(entry) = self.selected_file() else {
            return;
        };
        let directory = match crate::settings::download_directory(cx) {
            Ok(directory) => directory,
            Err(error) => {
                self.status = tr_args(
                    "files-download-error",
                    &[("name", &entry.name), ("error", &error)],
                );
                cx.notify();
                return;
            }
        };
        self.check_for_saved_download(
            entry.path.clone(),
            entry.name.clone(),
            directory,
            window,
            cx,
        );
    }
}

fn file_size(bytes: u64) -> String {
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut size = bytes as f64 / 1024.;
    let mut unit = "KiB";
    for next in ["MiB", "GiB", "TiB", "PiB", "EiB"] {
        if size < 1024. {
            break;
        }
        size /= 1024.;
        unit = next;
    }
    format!("{size:.1} {unit}")
}

fn format_permissions(mode: u32) -> String {
    let kind = match mode & 0o170000 {
        0o100000 => '-',
        0o040000 => 'd',
        0o120000 => 'l',
        0o060000 => 'b',
        0o020000 => 'c',
        0o010000 => 'p',
        0o140000 => 's',
        _ => '?',
    };
    let mut result = String::with_capacity(10);
    result.push(kind);
    for (shift, special_bit, special_exec) in [(6, 0o4000, 's'), (3, 0o2000, 's'), (0, 0o1000, 't')]
    {
        let bits = mode >> shift;
        result.push(if bits & 4 != 0 { 'r' } else { '-' });
        result.push(if bits & 2 != 0 { 'w' } else { '-' });
        result.push(match (bits & 1 != 0, mode & special_bit != 0) {
            (true, true) => special_exec,
            (false, true) => special_exec.to_ascii_uppercase(),
            (true, false) => 'x',
            (false, false) => '-',
        });
    }
    result
}

#[derive(Clone, Copy, PartialEq)]
struct RowHighlight(Hsla);

impl Interpolate for RowHighlight {
    fn interpolate(&self, target: &Self, progress: f32) -> Self {
        if self == target || progress <= 0. {
            return *self;
        }
        if progress >= 1. {
            return *target;
        }
        // Crossfade in RGB, weighting each endpoint by its visible contribution.
        let target_alpha = target.0.a * progress;
        let alpha = self.0.a * (1. - progress) + target_alpha;
        if target_alpha == 0. {
            return Self(self.0.alpha(alpha));
        }
        Self(
            self.0
                .blend(target.0.alpha(target_alpha / alpha))
                .alpha(alpha),
        )
    }
}

fn file_row(
    id: ElementId,
    selected: bool,
    enabled: bool,
    window: &mut Window,
    cx: &mut App,
) -> gpui_kit::Stateful<Div> {
    // Key the feedback by the remote path so a recycled row never inherits another item's color.
    let state = window.use_keyed_state(id.clone(), cx, |_, _| (false, TransitionState::default()));
    let (hovered, transition) = state.read(cx).clone();
    let theme = cx.theme();
    let target = if selected {
        theme.list_active
    } else if enabled && hovered {
        theme.list_hover
    } else {
        theme.list_hover.opacity(0.)
    };
    let policy =
        Transition::new(theme.motion.duration_slow).easing(theme.motion.easing_move.clone());
    let RowHighlight(color) = transition
        .sample(RowHighlight(target), policy, window, cx)
        .value;
    let inset = window.rem_size() * 0.375;
    let theme = cx.theme();
    div()
        .id(id)
        .cursor(crate::ui::action_cursor(enabled))
        .relative()
        .child(
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .left(inset)
                .right(Scrollbar::width() + inset)
                .rounded(theme.radius)
                .bg(color)
                .when(selected, |highlight| {
                    highlight
                        .border_1()
                        .border_color(theme.list_active_border.opacity(0.45))
                }),
        )
        .when(!selected, |row| {
            row.child(
                div()
                    .absolute()
                    .left(inset)
                    .right(Scrollbar::width() + inset)
                    .bottom_0()
                    .h_px()
                    .bg(theme.border.opacity(0.45)),
            )
        })
        .on_hover(move |hovered, _, cx| {
            state.update(cx, |(over, _), cx| {
                *over = *hovered;
                cx.notify();
            });
        })
}

fn entry_name(full_name: SharedString) -> impl IntoElement {
    let text = StyledText::new(full_name.clone());
    let layout = text.layout().clone();
    div()
        .id("entry-name")
        .min_w_0()
        .truncate()
        .child(
            InteractiveText::new(full_name.clone(), text).tooltip(move |_, window, cx| {
                if layout.text() == full_name.as_ref() {
                    return None;
                }
                let name = full_name.clone();
                Some(
                    Tooltip::element(move |_, _| Label::new(name.clone()).id("full-entry-name"))
                        .max_w(window.viewport_size().width - window.rem_size() * 2.)
                        .whitespace_normal()
                        .build(window, cx),
                )
            }),
        )
        .test_support()
}

fn entry_columns(
    width_in_rems: f32,
    name: Div,
    size: impl IntoElement,
    modified: impl IntoElement,
    permissions: impl IntoElement,
) -> Div {
    div()
        .w_full()
        .min_w_0()
        .flex()
        .gap_2()
        .items_center()
        .child(name.flex_1().min_w_0())
        // Keep room for the filename as the user narrows a pane.
        .when(width_in_rems >= 16., |row| {
            row.child(
                div()
                    .id("size-column")
                    .w_20()
                    .mr_4()
                    .flex_shrink_0()
                    .text_right()
                    .child(size)
                    .test_support(),
            )
        })
        .when(width_in_rems >= 30., |row| {
            row.child(
                div()
                    .id("modified-column")
                    .w(gpui_kit::rems(9.))
                    .flex_shrink_0()
                    .child(modified)
                    .test_support(),
            )
            .child(
                div()
                    .id("permissions-column")
                    .w(gpui_kit::rems(7.))
                    .flex_shrink_0()
                    .child(permissions)
                    .test_support(),
            )
        })
}

fn directory_progress(cx: &App) -> impl IntoElement {
    let label = tr("files-loading-directory");
    div()
        .id("files-directory-progress")
        .role(gpui_kit::Role::Status)
        .aria_label(label.clone())
        .flex()
        .items_center()
        .gap_2()
        .text_sm()
        .text_color(cx.theme().muted_foreground)
        .child(Spinner::new().small())
        .child(label)
        .test_support()
}

impl Focusable for FilesWindow {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.list_focus.clone()
    }
}

impl Render for FilesWindow {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.transfers.visible {
            return TransferList::new(
                vec![(self.backend.host.clone(), cx.entity())],
                self.list_focus.clone(),
            )
            .into_any_element();
        }
        container_query(cx.processor(|panel, size: Size<Pixels>, window, cx| {
            panel.render_browser(size.width / window.rem_size(), window, cx)
        }))
        .into_any_element()
    }
}

impl FilesWindow {
    fn edit_path(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.ready() {
            return;
        }
        self.editing_path = true;
        self.path_input
            .update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    fn path_field(&self, width: f32, cx: &Context<Self>) -> gpui_kit::AnyElement {
        if self.editing_path || self.directory.is_none() {
            return Input::new(&self.path_input)
                .id("files-path")
                .aria_label(tr("files-path"))
                .font_family(cx.theme().mono_font_family.clone())
                .disabled(!self.ready())
                .into_any_element();
        }
        let directory = self.directory.as_deref().unwrap_or("/");
        let mut segments = vec![("/", "/")];
        for (ix, _) in directory
            .match_indices('/')
            .skip(1)
            .chain(std::iter::once((directory.len(), "/")))
        {
            let path = &directory[..ix];
            let label = path.rsplit('/').next().unwrap_or_default();
            if !label.is_empty() {
                segments.push((label, path));
            }
        }
        let mac = cx.platform_info().os == gpui_kit::OperatingSystem::Mac;
        let shortcut = if mac { "⌘L" } else { "Ctrl L" };
        div()
            .id("files-path")
            .test_support()
            .aria_label(tr("files-path"))
            .track_focus(&self.path_input.focus_handle(cx))
            .on_key_down(
                cx.listener(|this, event: &gpui_kit::KeyDownEvent, window, cx| {
                    if event.keystroke.key == "enter" {
                        this.edit_path(window, cx);
                        cx.stop_propagation();
                    }
                }),
            )
            .flex()
            .items_center()
            .w_full()
            .h_8()
            .min_w_0()
            .rounded(cx.theme().radius)
            .bg(cx.theme().list_head)
            .border_1()
            .border_color(cx.theme().border)
            .px_1()
            .child(
                div()
                    .flex()
                    .items_center()
                    .min_w_0()
                    .overflow_x_scrollbar()
                    .children(segments.into_iter().enumerate().map(|(ix, (label, path))| {
                        let target = path.to_owned();
                        div()
                            .flex()
                            .items_center()
                            .flex_none()
                            .when(ix > 0, |seg| {
                                seg.child(
                                    Icon::new(Glyph::ChevronRight)
                                        .xsmall()
                                        .text_color(cx.theme().muted_foreground),
                                )
                            })
                            .child(
                                crate::ui::button(format!("crumb-{path}"), self.ready())
                                    .small()
                                    .ghost()
                                    .px_1()
                                    .label(display_remote_path(label))
                                    .when(path == directory, |b| {
                                        b.font_weight(gpui_kit::FontWeight::MEDIUM)
                                    })
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        cx.stop_propagation();
                                        if this.ready() {
                                            this.list(target.clone(), None, window, cx);
                                        }
                                    })),
                            )
                    })),
            )
            .child(
                div()
                    .flex_1()
                    .h_full()
                    .min_w_4()
                    .flex()
                    .items_center()
                    .justify_end()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .when(width > 42., |space| space.child(shortcut)),
            )
            .on_click(cx.listener(|this, _, window, cx| this.edit_path(window, cx)))
            .into_any_element()
    }

    fn render_browser(
        &mut self,
        width_in_rems: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let ready = self.ready();
        let has_parent = self.parent_directory().is_some();
        let listing = matches!(self.operation, Some(Operation::Listing { .. }));
        let narrow = width_in_rems < 33.;
        let icon_button = |id: &'static str, icon, enabled| {
            let label = tr(id);
            crate::ui::button(id, enabled)
                .small()
                .ghost()
                .icon(icon)
                .accessibility_label(label.clone())
                .tooltip(label)
        };
        let navigation = div()
            .flex()
            .min_w_0()
            .items_center()
            .gap_1()
            .when(!narrow, |row| row.flex_1())
            .child(
                icon_button(
                    "files-back",
                    Glyph::ArrowLeft,
                    ready && !self.back.is_empty(),
                )
                .on_click(
                    cx.listener(|this, _, window, cx| this.navigate(History::Back, window, cx)),
                ),
            )
            .child(
                icon_button(
                    "files-forward",
                    Glyph::ArrowRight,
                    ready && !self.forward.is_empty(),
                )
                .on_click(
                    cx.listener(|this, _, window, cx| this.navigate(History::Forward, window, cx)),
                ),
            )
            .child(
                icon_button("files-up", Glyph::ArrowUp, ready && has_parent)
                    .on_click(cx.listener(|this, _, window, cx| this.open_row(None, window, cx))),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .mx_1()
                    .child(self.path_field(width_in_rems, cx)),
            )
            .child(
                icon_button("files-refresh", Glyph::RefreshCw, ready).on_click(cx.listener(
                    |this, _, window, cx| this.command(file_actions::Command::Refresh, window, cx),
                )),
            );
        let toolbar = div()
            .flex()
            .items_center()
            .gap_2()
            .flex_shrink_0()
            .child(
                icon_button(
                    "files-action-create",
                    Glyph::FolderPlus,
                    self.command_enabled(file_actions::Command::Create, cx),
                )
                .on_click(cx.listener(|this, _, window, cx| {
                    this.command(file_actions::Command::Create, window, cx)
                })),
            )
            .child(
                icon_button(
                    "files-download",
                    Glyph::Download,
                    ready && self.selected_file().is_some(),
                )
                .on_click(cx.listener(|this, _, window, cx| this.choose_download(window, cx))),
            )
            .child(
                crate::ui::button("files-upload", self.can_choose_upload())
                    .small()
                    .icon(Glyph::Upload)
                    .label(tr("files-upload"))
                    .on_click(cx.listener(|this, _, window, cx| this.choose_upload(window, cx))),
            );

        let focus = self.list_focus.clone();
        let panel = cx.entity_id();
        let footer = crate::ui::status_bar(cx)
            .id("files-session-status")
            .test_support()
            .child(crate::ui::endpoint_status(
                &self.endpoint,
                self.connected(),
                cx,
            ))
            .when(!self.connected(), |bar| {
                bar.child(
                    crate::ui::button("files-reconnect", true)
                        .xsmall()
                        .label(tr("session-reconnect"))
                        .on_click(move |_, window, cx| {
                            focus.dispatch_action(&crate::app::ReconnectFiles(panel), window, cx)
                        }),
                )
            })
            .when(
                width_in_rems >= 26. && (width_in_rems >= 48. || self.status.is_empty()),
                |bar| bar.child(tr_count("files-count", self.entries.len() as u64, &[])),
            )
            .when(
                width_in_rems >= 40. && (width_in_rems >= 61. || self.status.is_empty()),
                |bar| {
                    bar.when_some(
                        self.selected_file().and_then(|file| file.size),
                        |bar, bytes| {
                            bar.child(
                                div()
                                    .pl_3()
                                    .border_l_1()
                                    .border_color(cx.theme().border)
                                    .child(tr_args(
                                        "files-selection",
                                        &[("size", &file_size(bytes))],
                                    )),
                            )
                        },
                    )
                },
            );
        let message = self.status.clone();
        let footer = footer
            .when(!message.is_empty(), |bar| {
                bar.child(
                    div()
                        .id("files-status")
                        .test_support()
                        .role(gpui_kit::Role::Status)
                        .aria_label(message.clone())
                        .min_w_0()
                        .truncate()
                        .tooltip(move |window, cx| Tooltip::new(message.clone()).build(window, cx))
                        .child(self.status.clone()),
                )
            })
            .when_some(
                self.last_download
                    .as_ref()
                    .filter(|(message, _)| message == &self.status),
                |bar, (_, path)| {
                    let path = path.clone();
                    bar.child(
                        crate::ui::button("show-download", true)
                            .ghost()
                            .xsmall()
                            .label(crate::ui::show_folder_label())
                            .on_click(move |_, _, cx| cx.reveal_path(&path)),
                    )
                },
            )
            .when_some(self.transfer_status(cx), |bar, button| bar.child(button));
        let column_right_padding = Scrollbar::width() + window.rem_size() * 0.75;
        let first_entry = usize::from(has_parent);
        let row_count = first_entry + self.entries.len();
        let show_empty =
            self.connected() && self.directory.is_some() && self.entries.is_empty() && !listing;
        let entries = uniform_list(
            "remote-entries",
            row_count,
            cx.processor(move |this, range: std::ops::Range<usize>, window, cx| {
                range
                    .map(|row_index| {
                        let index = row_index.checked_sub(first_entry);
                        let id = match index {
                            Some(index) => ElementId::from(this.entries[index].path.clone()),
                            None => ElementId::from("files-parent-row"),
                        };
                        let selected = this.selected_row == Some(row_index);
                        let row = file_row(id, selected, this.ready(), window, cx)
                            .role(gpui_kit::Role::ListBoxOption)
                            .aria_selected(selected)
                            .aria_position_in_set(row_index + 1)
                            .aria_size_of_set(row_count)
                            .w_full()
                            .h(gpui_kit::rems(1.875))
                            .pl_5()
                            .pr(column_right_padding)
                            .flex()
                            .items_center()
                            .when(selected, |row| {
                                row.aria_active_descendant()
                                    .text_color(cx.theme().accent_foreground)
                            })
                            .on_mouse_down(
                                MouseButton::Right,
                                cx.listener(move |this, _, _, cx| this.select_row(row_index, cx)),
                            )
                            .on_click(cx.listener(
                                move |this, event: &gpui_kit::ClickEvent, window, cx| {
                                    this.select_row(row_index, cx);
                                    if event.click_count() == 2 {
                                        this.open_row(index, window, cx);
                                    }
                                },
                            ));
                        let Some(index) = index else {
                            return row
                                .aria_label(tr("files-parent-directory"))
                                .gap_2()
                                .child(
                                    Icon::new(Glyph::ArrowUp)
                                        .small()
                                        .text_color(cx.theme().foreground),
                                )
                                .child("..")
                                .test_support();
                        };
                        let entry = &this.entries[index];
                        let (icon, kind) = if entry.kind.is_dir() {
                            (Glyph::Folder, "files-kind-folder")
                        } else if entry.kind.is_file() {
                            let glyph = match entry
                                .name
                                .rsplit('.')
                                .next()
                                .unwrap_or_default()
                                .to_ascii_lowercase()
                                .as_str()
                            {
                                "zip" | "gz" | "bz2" | "xz" | "tar" | "7z" | "tgz" | "zst" => {
                                    Glyph::Archive
                                }
                                "md" | "log" | "txt" | "rst" => Glyph::Text,
                                "rs" | "js" | "ts" | "go" | "py" | "swift" | "html" | "css"
                                | "json" | "yaml" | "yml" => Glyph::Code,
                                "sh" | "bash" | "ps1" => Glyph::Terminal,
                                "toml" | "ini" | "conf" => Glyph::Settings,
                                "lock" | "pem" | "key" => Glyph::Lock,
                                _ => Glyph::File,
                            };
                            (glyph, "files-kind-file")
                        } else {
                            (Glyph::Info, "files-kind-other")
                        };
                        let tint = if selected {
                            cx.theme().accent_foreground
                        } else {
                            cx.theme().muted_foreground
                        };
                        let name = div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .when(entry.kind.is_dir(), |name| {
                                name.font_weight(gpui_kit::FontWeight::MEDIUM)
                            })
                            .child(Icon::new(icon).small().text_color(tint))
                            .child(entry_name(entry.name.clone().into()));
                        let size = if entry.kind.is_file() {
                            entry.size.map(file_size)
                        } else {
                            None
                        };
                        let modified = entry.modified.map(|seconds| {
                            let time = chrono::DateTime::from_timestamp(i64::from(seconds), 0)
                                .expect("a u32 timestamp fits in chrono");
                            time.with_timezone(&chrono::Local)
                                .format("%Y-%m-%d %H:%M")
                                .to_string()
                        });
                        let permissions = entry.permissions.map(format_permissions);
                        row.when(this.ready() && entry.kind.is_file(), |row| {
                            row.on_drag(
                                RemoteFile {
                                    panel: cx.weak_entity(),
                                    entry: entry.clone(),
                                },
                                |item, _, _, cx| cx.new(|_| item.clone()),
                            )
                        })
                        .aria_label(format!("{} {}", tr(kind), entry.name))
                        .child(entry_columns(
                            width_in_rems,
                            name,
                            div()
                                .font_family(cx.theme().mono_font_family.clone())
                                .text_xs()
                                .child(size.unwrap_or_else(|| "—".into())),
                            modified.unwrap_or_else(|| "—".into()),
                            div()
                                .font_family(cx.theme().mono_font_family.clone())
                                .child(permissions.unwrap_or_else(|| "—".into())),
                        ))
                        .test_support()
                    })
                    .collect()
            }),
        )
        .track_scroll(&self.scroll)
        .flex_1()
        .min_h_0();

        let surface = with_vertical_scrollbar("files-scrollbar", &self.scroll, entries)
            .flex_1()
            .when(listing && self.entries.is_empty(), |surface| {
                surface.child(
                    div()
                        .absolute()
                        .inset_0()
                        .when(has_parent, |area| area.top_8())
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(directory_progress(cx)),
                )
            })
            .when(show_empty, |surface| {
                surface.child(
                    div()
                        .absolute()
                        .inset_0()
                        .when(has_parent, |empty| empty.top_8())
                        .flex()
                        .flex_col()
                        .child(
                            Empty::new().header(
                                EmptyHeader::new()
                                    .media(
                                        EmptyMedia::new()
                                            .with_variant(EmptyMediaVariant::Icon)
                                            .child(Icon::new(Glyph::Folder)),
                                    )
                                    .title(EmptyTitle::new().child(
                                        Label::new(tr("files-empty")).id("files-empty-row"),
                                    )),
                            ),
                        ),
                )
            });

        let header = |id: &'static str, key, column| {
            let label = tr(key);
            crate::ui::button(id, true)
                .ghost()
                .xsmall()
                .px_0()
                .label(label.clone())
                .tooltip(label)
                .when(self.sort == column, |b| {
                    b.child(if self.descending { "↓" } else { "↑" })
                })
                .on_click(cx.listener(move |this, _, _, cx| this.sort_by(column, cx)))
        };
        let table = crate::ui::content_surface(cx)
            .flex()
            .flex_col()
            .flex_1()
            .child(
                div()
                    .id("files-header")
                    .bg(cx.theme().list_head)
                    .pl_5()
                    .pr(column_right_padding)
                    .py_1()
                    .text_xs()
                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                    .text_color(cx.theme().muted_foreground)
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(entry_columns(
                        width_in_rems,
                        div().pl_6().flex().child(header(
                            "sort-name",
                            "files-name",
                            SortColumn::Name,
                        )),
                        div().flex().justify_end().child(header(
                            "sort-size",
                            "files-size",
                            SortColumn::Size,
                        )),
                        div().flex().child(header(
                            "sort-modified",
                            "files-modified",
                            SortColumn::Modified,
                        )),
                        div().flex().child(header(
                            "sort-permissions",
                            "files-permissions",
                            SortColumn::Permissions,
                        )),
                    ))
                    .test_support(),
            )
            .child(self.file_menu_surface(surface, window, cx));

        div()
            .size_full()
            .map(|panel| Self::upload_drop_target(panel, cx.weak_entity()))
            .capture_key_down(
                cx.listener(|this, event: &gpui_kit::KeyDownEvent, window, cx| {
                    let key = &event.keystroke;
                    let mac = cx.platform_info().os == gpui_kit::OperatingSystem::Mac;
                    let command = if mac {
                        key.modifiers.platform
                    } else {
                        key.modifiers.control
                    };
                    match key.key.as_str() {
                        "l" if command => this.edit_path(window, cx),
                        "escape" if this.editing_path => {
                            this.editing_path = false;
                            this.path_edited = false;
                            let value =
                                display_remote_path(this.directory.as_deref().unwrap_or_default());
                            this.path_input
                                .update(cx, |input, cx| input.set_value(value, window, cx));
                            this.list_focus.focus(window, cx);
                            cx.notify();
                        }
                        "[" if command => this.navigate(History::Back, window, cx),
                        "]" if command => this.navigate(History::Forward, window, cx),
                        "left" if !mac && key.modifiers.alt => {
                            this.navigate(History::Back, window, cx)
                        }
                        "right" if !mac && key.modifiers.alt => {
                            this.navigate(History::Forward, window, cx)
                        }
                        "up" if (mac && command) || (!mac && key.modifiers.alt) => {
                            this.open_row(None, window, cx)
                        }
                        _ => return,
                    }
                    cx.stop_propagation();
                }),
            )
            .flex()
            .flex_col()
            .bg(cx.theme().background)
            .font_family(cx.theme().font_family.clone())
            .text_sm()
            .child(
                div()
                    .flex()
                    .gap_2()
                    .px_3()
                    .py_1p5()
                    .flex_shrink_0()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .map(|row| {
                        if narrow {
                            row.flex_col()
                        } else {
                            row.items_center()
                        }
                    })
                    .child(navigation)
                    .child(toolbar)
                    .when(listing && !self.entries.is_empty(), |bar| {
                        bar.child(directory_progress(cx))
                    }),
            )
            .child(table)
            .child(footer)
            .children(ContextPopup::overlay(&mut self.file_menu, window, cx))
    }
}

#[cfg(test)]
mod tests {
    mod loading_tests;
    mod menu_tests;
    mod name_dialog_tests;
    mod row_motion_tests;
    pub(super) mod transfer_tests;

    use std::time::{Duration, Instant};

    use super::*;
    use crate::files_backend::{
        server::{Behavior, DEADLINE, TestServer},
        transfer_tests::start,
    };
    use gpui_kit::{
        AnyWindowHandle, ElementId, Entity, TestAppContext, WindowOptions, px, test::TestWindowExt,
    };
    use iterm_core::session::SessionManager;
    use tokio::runtime::{Builder, Runtime};

    #[test]
    fn permissions_match_ls_long_format() {
        for (mode, expected) in [
            (0o100644, "-rw-r--r--"),
            (0o040755, "drwxr-xr-x"),
            (0o120777, "lrwxrwxrwx"),
            (0o100000, "----------"),
            (0o106755, "-rwsr-sr-x"),
            (0o106600, "-rwS--S---"),
            (0o041777, "drwxrwxrwt"),
            (0o041666, "drw-rw-rwT"),
            (0o060660, "brw-rw----"),
            (0o020600, "crw-------"),
            (0o010600, "prw-------"),
            (0o140600, "srw-------"),
            (0o644, "?rw-r--r--"),
        ] {
            assert_eq!(format_permissions(mode), expected, "{mode:o}");
        }
    }

    fn open(
        behavior: Behavior,
        runtime: &Runtime,
        cx: &mut TestAppContext,
    ) -> (
        TestServer,
        SessionManager,
        AnyWindowHandle,
        Entity<FilesWindow>,
    ) {
        open_server(runtime.block_on(TestServer::start(behavior)), runtime, cx)
    }

    fn open_server(
        server: TestServer,
        runtime: &Runtime,
        cx: &mut TestAppContext,
    ) -> (
        TestServer,
        SessionManager,
        AnyWindowHandle,
        Entity<FilesWindow>,
    ) {
        let (session, backend) = runtime.block_on(start(&server));
        let (handle, view) = mount_panel(backend, cx);
        wait_for_directory("/", &view, runtime, cx);
        (server, session, handle, view)
    }

    fn mount_panel(
        backend: FilesBackend,
        cx: &mut TestAppContext,
    ) -> (AnyWindowHandle, Entity<FilesWindow>) {
        cx.update(crate::app::init_app);
        cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| FilesWindow::new(backend, InitialDirectory::Default, window, cx))
            })
            .unwrap()
        })
    }

    fn wait_for_directory(
        path: &str,
        view: &Entity<FilesWindow>,
        runtime: &Runtime,
        cx: &mut TestAppContext,
    ) {
        let until = Instant::now() + DEADLINE;
        loop {
            cx.run_until_parked();
            if cx.update(|cx| {
                let panel = view.read(cx);
                panel.directory.as_deref() == Some(path)
                    && panel.ready()
                    && panel.transfers.active_download().is_none()
            }) {
                return;
            }
            assert!(
                Instant::now() < until,
                "{}",
                cx.update(|cx| view.read(cx).status.clone())
            );
            // GPUI’s deterministic executor requires all wakeups on the test thread.
            runtime.block_on(async { tokio::time::sleep(Duration::from_millis(2)).await });
        }
    }

    fn click(handle: AnyWindowHandle, id: impl Into<ElementId>, cx: &mut TestAppContext) {
        handle
            .update(cx, |_, window, cx| window.click(id, cx))
            .unwrap();
        cx.run_until_parked();
    }

    fn double_click(handle: AnyWindowHandle, id: impl Into<ElementId>, cx: &mut TestAppContext) {
        handle
            .update(cx, |_, window, cx| window.double_click(id, cx))
            .unwrap();
        cx.run_until_parked();
    }

    #[gpui_kit::test]
    fn entry_columns_align_with_header_after_resize(cx: &mut TestAppContext) {
        let runtime = Builder::new_current_thread().enable_all().build().unwrap();
        let (server, _session, handle, view) = open(Behavior::Nested, &runtime, cx);
        let long_name = format!("/{}.txt", "long-name-".repeat(20));
        server.files.lock().unwrap().insert(long_name, vec![]);
        click(handle, "files-refresh", cx);
        wait_for_directory("/", &view, &runtime, cx);
        let count = cx.update(|cx| view.read(cx).entries.len());
        assert!(count >= 3);
        for (width, base_font) in [(1080., 16.), (640., 16.), (640., 20.)] {
            cx.update(|cx| {
                gpui_kit::component::Theme::update(cx, |theme| theme.font_size = px(base_font))
            });
            cx.simulate_window_resize(handle, gpui_kit::size(px(width), px(480.)));
            cx.run_until_parked();
            handle
                .update(cx, |_, window, cx| {
                    window.render_frame(cx);
                    for id in [
                        "files-up",
                        "files-refresh",
                        "files-upload",
                        "files-download",
                    ] {
                        let button = window.find(id);
                        assert_eq!(button.label(), Some(tr(id).as_str()));
                        let size = button.bounds().size;
                        if id == "files-upload" {
                            assert!(size.width > size.height, "room for the upload label");
                        } else {
                            assert_eq!(size.width, size.height, "{id} should be an icon button");
                        }
                    }
                    let header = window.find("files-header").bounds();
                    for index in 0..count {
                        let row_id = view.read(cx).entries[index].path.clone();
                        for column in ["size-column", "modified-column", "permissions-column"] {
                            let expected = window.within("files-header").find(column).bounds();
                            let actual = window.within(row_id.clone()).find(column).bounds();
                            assert_eq!(
                                (actual.left(), actual.right()),
                                (expected.left(), expected.right()),
                                "{column} in row {index} at window width {width}"
                            );
                        }
                        let row = window.find(row_id).bounds();
                        assert_eq!(row.size.height, px(base_font * 1.875));
                        assert_eq!((row.left(), row.right()), (header.left(), header.right()));
                    }
                })
                .unwrap();
        }
    }

    #[gpui_kit::test]
    fn hovering_a_truncated_name_reveals_the_complete_filename(cx: &mut TestAppContext) {
        let runtime = Builder::new_current_thread().enable_all().build().unwrap();
        let (server, _session, handle, view) = open(Behavior::Nested, &runtime, cx);
        let name = format!("{}报告.txt", "LongName".repeat(24));
        server
            .files
            .lock()
            .unwrap()
            .insert(format!("/{name}"), vec![]);
        click(handle, "files-refresh", cx);
        wait_for_directory("/", &view, &runtime, cx);
        cx.simulate_window_resize(handle, gpui_kit::size(px(640.), px(480.)));
        cx.run_until_parked();
        for (path, expected) in [
            (format!("/{name}"), Some(name.as_str())),
            ("/nested".into(), None),
        ] {
            handle
                .update(cx, |_, window, cx| {
                    window.within(path).hover("entry-name", cx);
                })
                .unwrap();
            cx.run_until_parked();
            cx.executor().advance_clock(Duration::from_secs(1));
            cx.run_until_parked();
            handle
                .update(cx, |_, window, cx| {
                    window.render_frame(cx);
                    let tooltip = window.try_find("full-entry-name");
                    assert_eq!(tooltip.as_ref().and_then(|label| label.value()), expected);
                    if let Some(label) = tooltip {
                        assert!(label.visible());
                        assert!(label.bounds().right() <= window.viewport_size().width);
                        assert!(
                            label.bounds().size.height > px(32.),
                            "long names should wrap"
                        );
                    }
                })
                .unwrap();
        }
    }

    #[gpui_kit::test]
    fn parent_row_is_first_even_in_an_empty_child_directory(cx: &mut TestAppContext) {
        use gpui_kit::component::scroll::ScrollbarHandle;
        let runtime = Builder::new_current_thread().enable_all().build().unwrap();
        let (server, _session, handle, view) = open(Behavior::Nested, &runtime, cx);
        handle
            .update(cx, |_, window, cx| {
                window.render_frame(cx);
                assert!(window.try_find("files-parent-row").is_none());
            })
            .unwrap();
        server.files.lock().unwrap().remove("/nested/inside.bin");
        click(handle, "/nested", cx);
        assert_eq!(
            cx.update(|cx| view.read(cx).selected_entry().unwrap().path.clone()),
            "/nested"
        );
        assert!(cx.update(|cx| view.read(cx).ready()));
        double_click(handle, "/nested", cx);
        wait_for_directory("/nested", &view, &runtime, cx);
        handle
            .update(cx, |_, window, cx| {
                window.render_frame(cx);
                let parent = window.find("files-parent-row").bounds();
                let empty = window.find("files-empty-row").bounds();
                let viewport = view.read(cx).scroll.viewport_bounds();
                assert!(parent.bottom() < empty.top());
                assert!((empty.center().x - viewport.center().x).abs() <= px(2.));
                assert!((empty.center().y - viewport.center().y).abs() <= px(48.));
            })
            .unwrap();
        click(handle, "files-parent-row", cx);
        assert!(cx.update(|cx| view.read(cx).ready()));
        handle
            .update(cx, |_, window, cx| {
                window.render_frame(cx);
                assert_eq!(window.find("files-parent-row").selected(), Some(true));
                assert!(view.read(cx).selected_file().is_none());
            })
            .unwrap();
        double_click(handle, "files-parent-row", cx);
        wait_for_directory("/", &view, &runtime, cx);
        assert_eq!(
            cx.update(|cx| view.read(cx).path_input.read(cx).value().to_string()),
            "/"
        );
    }

    #[gpui_kit::test]
    fn dragging_the_file_scrollbar_reaches_the_last_entry(cx: &mut TestAppContext) {
        use gpui_kit::component::scroll::ScrollbarHandle;
        let runtime = Builder::new_current_thread().enable_all().build().unwrap();
        let (_server, _session, handle, view) = open(Behavior::Nested, &runtime, cx);
        // Load the view directly to exercise large-directory rendering independently of network I/O.
        cx.update(|cx| {
            view.update(cx, |panel, cx| {
                panel.entries = (0..10_000)
                    .map(|i| {
                        let name = format!("file-{i:05}");
                        RemoteEntry {
                            path: format!("/{name}"),
                            name,
                            kind: iterm_core::sftp::protocol::FileType::File,
                            size: Some(0),
                            modified: None,
                            permissions: Some(0o100644),
                        }
                    })
                    .collect();
                cx.notify();
            })
        });
        handle
            .update(cx, |_, window, cx| {
                window.render_frame(cx);
                let panel = view.read(cx);
                let bounds = panel.scroll.viewport_bounds();
                let last = "/file-09999";
                assert!(window.try_find(last).is_none());
                let max_visible = (f32::from(bounds.size.height)
                    / f32::from(window.rem_size() * 1.875))
                .ceil() as usize
                    + 1;
                assert!(window.find_all("entry-name").len() <= max_visible);
                let x = bounds.right() - px(8.);
                window.drag(
                    gpui_kit::point(x, bounds.top() + px(12.)),
                    gpui_kit::point(x, bounds.bottom() - px(1.)),
                    cx,
                );
                window.render_frame(cx);
                let scroll = &view.read(cx).scroll;
                assert!(
                    window.try_find(last).is_some_and(|row| row.visible()),
                    "viewport {bounds:?}, content {:?}, offset {:?}",
                    scroll.content_size(),
                    scroll.offset()
                );
                assert!(window.find_all("entry-name").len() <= max_visible);
                assert!(view.read(cx).selected_row.is_none());
            })
            .unwrap();
    }

    #[gpui_kit::test]
    fn sorting_preserves_selection_and_survives_refresh(cx: &mut TestAppContext) {
        let runtime = Builder::new_current_thread().enable_all().build().unwrap();
        let (server, _session, handle, view) = open(Behavior::Normal, &runtime, cx);
        server
            .files
            .lock()
            .unwrap()
            .insert("/large.bin".into(), vec![1; 4096]);
        click(handle, "files-refresh", cx);
        wait_for_directory("/", &view, &runtime, cx);
        click(handle, "/hello.bin", cx);
        for descending in [false, true] {
            click(handle, "sort-size", cx);
            click(handle, "files-refresh", cx);
            wait_for_directory("/", &view, &runtime, cx);
            cx.update(|cx| {
                let panel = view.read(cx);
                assert_eq!(panel.selected_file().unwrap().path, "/hello.bin");
                let pos = |path| {
                    panel
                        .entries
                        .iter()
                        .position(|entry| entry.path == path)
                        .unwrap()
                };
                assert_eq!(pos("/large.bin") < pos("/hello.bin"), descending);
            });
        }
    }

    #[gpui_kit::test]
    fn path_bar_tracks_clicked_and_typed_navigation(cx: &mut TestAppContext) {
        let runtime = Builder::new_current_thread().enable_all().build().unwrap();
        let (_server, _session, handle, view) = open(Behavior::Nested, &runtime, cx);
        let path_text = |cx: &mut TestAppContext| {
            cx.update(|cx| view.read(cx).path_input.read(cx).value().to_string())
        };
        let enter_path = |path: &str, cx: &mut TestAppContext| {
            handle
                .update(cx, |_, window, cx| {
                    window.click("files-path", cx);
                    window.press("secondary-a", cx);
                    window.input(path, cx);
                    window.press("enter", cx);
                })
                .unwrap();
            cx.run_until_parked();
        };

        assert_eq!(path_text(cx), "/");
        double_click(handle, "/nested", cx);
        wait_for_directory("/nested", &view, &runtime, cx);
        assert_eq!(path_text(cx), "/nested");
        click(handle, "files-back", cx);
        wait_for_directory("/", &view, &runtime, cx);
        assert_eq!(path_text(cx), "/");
        click(handle, "files-forward", cx);
        wait_for_directory("/nested", &view, &runtime, cx);
        enter_path("..", cx);
        wait_for_directory("/", &view, &runtime, cx);
        assert_eq!(path_text(cx), "/");
        enter_path("/nested", cx);
        wait_for_directory("/nested", &view, &runtime, cx);
        enter_path("/missing", cx);
        wait_for_directory("/nested", &view, &runtime, cx);
        assert_eq!(path_text(cx), "/nested");
        assert!(cx.update(|cx| !view.read(cx).status.is_empty()));
        click(handle, "files-up", cx);
        wait_for_directory("/", &view, &runtime, cx);
        assert_eq!(path_text(cx), "/");
    }

    #[cfg(target_os = "linux")]
    #[gpui_kit::test]
    fn duplicate_directory_labels_keep_selection_and_typed_paths_distinct(cx: &mut TestAppContext) {
        use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

        let runtime = Builder::new_current_thread().enable_all().build().unwrap();
        let disk = tempfile::tempdir().unwrap();
        let plain = "/notes-⟨ff⟩";
        let legacy = iterm_files::remote_path_id(b"/notes-\xff").unwrap();
        std::fs::create_dir(disk.path().join(OsStr::from_bytes(b"notes-\xff"))).unwrap();
        std::fs::create_dir(disk.path().join("notes-⟨ff⟩")).unwrap();
        let server = runtime.block_on(TestServer::start_filesystem(disk.path()));
        let (_server, _session, handle, view) = open_server(server, &runtime, cx);

        double_click(handle, legacy.clone(), cx);
        wait_for_directory(&legacy, &view, &runtime, cx);
        assert_eq!(
            cx.update(|cx| view.read(cx).path_input.read(cx).value().to_string()),
            plain
        );
        handle
            .update(cx, |_, window, cx| {
                window.click("files-path", cx);
                window.press("enter", cx);
            })
            .unwrap();
        wait_for_directory(&legacy, &view, &runtime, cx);
        handle
            .update(cx, |_, window, cx| {
                window.click("files-path", cx);
                window.press("secondary-a", cx);
                window.input(plain, cx);
                window.press("enter", cx);
            })
            .unwrap();
        wait_for_directory(plain, &view, &runtime, cx);
    }

    #[gpui_kit::test]
    fn upload_picker_and_direct_toolbar_download_use_the_chosen_directory(cx: &mut TestAppContext) {
        let runtime = Builder::new_current_thread().enable_all().build().unwrap();
        let (server, session, handle, view) = open(Behavior::Nested, &runtime, cx);
        double_click(handle, "/nested", cx);
        wait_for_directory("/nested", &view, &runtime, cx);
        click(handle, "files-upload", cx);
        cx.simulate_path_prompt_response(|options| {
            assert!(options.files && !options.directories && options.multiple);
            None
        });
        cx.run_until_parked();
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("sample.bin");
        let downloads = temp.path().join("Local Downloads");
        cx.update(|cx| crate::settings::set_test_download_directory(&downloads, cx));
        let downloaded = downloads.join("sample.bin");
        let bytes = b"hello\0\xff";
        std::fs::write(&source, bytes).unwrap();
        click(handle, "files-upload", cx);
        cx.simulate_path_prompt_response(|_| Some(vec![source.clone()]));
        wait_for_directory("/nested", &view, &runtime, cx);
        assert!(cx.update(|cx| view.read(cx).status.contains("Uploaded sample.bin")));
        std::fs::write(&source, b"replacement").unwrap();
        click(handle, "files-upload", cx);
        cx.simulate_path_prompt_response(|_| Some(vec![source.clone()]));
        wait_for_directory("/nested", &view, &runtime, cx);
        assert!(cx.update(|cx| view.read(cx).status.contains("already exists")));
        click(handle, "/nested/sample.bin", cx);
        click(handle, "files-download", cx);
        wait_for_directory("/nested", &view, &runtime, cx);
        assert_eq!(std::fs::read(&downloaded).unwrap(), bytes);
        let status = cx.update(|cx| view.read(cx).status.clone());
        assert!(status.contains(downloaded.to_str().unwrap()), "{status}");

        click(handle, "files-up", cx);
        wait_for_directory("/", &view, &runtime, cx);

        // A path picker that outlives its underlying transport cannot start a transfer.
        let files = server.files.lock().unwrap().clone();
        click(handle, "files-upload", cx);
        drop(session);
        cx.simulate_path_prompt_response(|_| Some(vec![source]));
        cx.run_until_parked();
        assert!(
            cx.update(|cx| !view.read(cx).ready() && view.read(cx).status.contains("disconnected"))
        );
        assert_eq!(*server.files.lock().unwrap(), files);
    }

    #[gpui_kit::test]
    fn closing_a_file_tab_cancels_its_download_without_interrupting_a_sibling(
        cx: &mut TestAppContext,
    ) {
        let runtime = Builder::new_current_thread().enable_all().build().unwrap();
        let (server, _session, handle, view) = open(Behavior::SilentRead, &runtime, cx);
        let sibling = handle
            .update(cx, |_, window, cx| {
                let backend = view.read(cx).backend.clone();
                cx.new(|cx| FilesWindow::new(backend, InitialDirectory::Default, window, cx))
            })
            .unwrap();
        wait_for_directory("/", &sibling, &runtime, cx);
        let temp = tempfile::tempdir().unwrap();
        cx.update(|cx| crate::settings::set_test_download_directory(temp.path(), cx));
        click(handle, "/hello.bin", cx);
        click(handle, "files-download", cx);
        wait_for_transfer_signal(&server.read_started, &runtime, cx);
        cx.update(|cx| view.update(cx, |view, cx| view.set_tasks_visible(true, cx)));
        handle
            .update(cx, |_, window, cx| {
                window.render_frame(cx);
                let length = server.files.lock().unwrap()["/hello.bin"].len();
                let expected = format!("0 B / {length} B (0%) · Download 0 B/s");
                let texts = gpui_kit::base::test_support::texts(window);
                for value in [format!("0 B / {length} B"), "0%".into(), "0 B/s".into()] {
                    assert!(
                        texts
                            .iter()
                            .any(|text| text.visible() && text.text() == value.as_str()),
                        "{value}"
                    );
                }
                assert_eq!(
                    window.find(("files-task-metrics", 0usize)).value(),
                    Some(expected.as_str())
                );
                assert!(window.try_find(("files-task-pause", 0usize)).is_some());
            })
            .unwrap();
        assert_eq!(
            cx.update(|cx| view.read(cx).busy_operation()),
            Some("Downloading hello.bin…".into())
        );
        cx.update(|cx| view.update(cx, |view, _| view.cancel_pending()));

        // The sibling can issue a fresh request on the same authenticated connection.
        server
            .files
            .lock()
            .unwrap()
            .insert("/after.bin".into(), vec![]);
        handle
            .update(cx, |_, window, cx| {
                sibling.update(cx, |panel, cx| panel.list("/".into(), None, window, cx));
            })
            .unwrap();
        wait_for_directory("/", &sibling, &runtime, cx);
        assert!(cx.update(|cx| {
            sibling
                .read(cx)
                .entries
                .iter()
                .any(|entry| entry.name == "after.bin")
        }));
        assert_eq!(std::fs::read_dir(temp.path()).unwrap().count(), 0);
    }

    #[gpui_kit::test]
    fn closing_the_tab_stops_an_upload_waiting_for_remote_open(cx: &mut TestAppContext) {
        let runtime = Builder::new_current_thread().enable_all().build().unwrap();
        let (server, _manager, handle, panel) = open(Behavior::DelayedFileOpen, &runtime, cx);
        let disk = tempfile::tempdir().unwrap();
        let source = disk.path().join("partial.bin");
        std::fs::write(&source, b"contents").unwrap();
        click(handle, "files-upload", cx);
        cx.simulate_path_prompt_response(|_| Some(vec![source]));
        cx.run_until_parked();
        wait_for_transfer_signal(&server.file_open_started, &runtime, cx);
        let backend = cx.update(|cx| {
            panel.update(cx, |view, _| {
                assert_eq!(
                    view.busy_operation().as_deref(),
                    Some("Uploading partial.bin…")
                );
                let backend = view.backend.clone();
                view.cancel_pending();
                backend
            })
        });
        server.allow_file_open.notify_one();
        let (_, files) = runtime.block_on(backend.list(".".into())).unwrap();
        // The exclusive OPEN created only the staging file before its reply was lost.
        assert!(!files.iter().any(|file| file.name == "partial.bin"));
        assert!(
            files
                .iter()
                .any(|file| file.name.starts_with(".iterm-upload-")
                    && file.name.ends_with(".part")
                    && file.size == Some(0))
        );
    }
}
