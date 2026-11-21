use std::{future::Future, path::PathBuf};

use gpui_kit::{
    Context, PathPromptOptions, PromptButton, PromptLevel, ScrollStrategy, Task, TestSupportExt,
    UniformListScrollHandle, Window,
    component::{ActiveTheme, Disableable, Sizable, button::Button},
    div,
    prelude::*,
    px, uniform_list,
};
use tokio::task::{AbortHandle, JoinHandle};

use crate::{
    files_backend::{FilesBackend, RemoteEntry},
    i18n::{tr, tr_args, tr_count},
};

enum Operation {
    Picker,
    Listing(AbortHandle),
    Transfer(AbortHandle),
}

impl Drop for Operation {
    fn drop(&mut self) {
        if let Self::Listing(task) | Self::Transfer(task) = self {
            task.abort();
        }
    }
}

enum Transfer {
    Upload { directory: String },
    Download { remote: String, name: String },
}

pub struct FilesWindow {
    backend: FilesBackend,
    directory: Option<String>,
    entries: Vec<RemoteEntry>,
    selected: Option<usize>,
    scroll: UniformListScrollHandle,
    operation: Option<Operation>,
    confirming_close: bool,
    status: String,
    _disconnect: Task<()>,
}

impl FilesWindow {
    pub fn new(backend: FilesBackend, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let view = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            view.update(cx, |view, cx| view.can_close(window, cx))
                .unwrap_or(true)
        });

        let mut closed = backend.closed.clone();
        let disconnect = cx.spawn_in(window, async move |this, cx| {
            let _ = closed.wait_for(|closed| *closed).await;
            let _ = this.update(cx, |this, cx| {
                this.operation = None;
                this.status = tr("files-disconnected");
                cx.notify();
            });
        });
        cx.defer_in(window, |this, window, cx| {
            this.list(".".into(), None, window, cx);
        });
        Self {
            backend,
            directory: None,
            entries: Vec::new(),
            selected: None,
            scroll: UniformListScrollHandle::default(),
            operation: None,
            confirming_close: false,
            status: String::new(),
            _disconnect: disconnect,
        }
    }

    fn connected(&self) -> bool {
        !*self.backend.closed.borrow() && self.backend.closed.has_changed().is_ok()
    }

    fn ready(&self) -> bool {
        self.connected() && self.operation.is_none() && !self.confirming_close
    }

    pub fn request_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.can_close(window, cx) {
            window.remove_window();
        }
    }

    fn can_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.confirming_close {
            return false;
        }
        if !matches!(self.operation, Some(Operation::Transfer(_))) {
            return true;
        }
        self.confirming_close = true;
        let answer = window.prompt(
            PromptLevel::Warning,
            &tr("files-confirm-close"),
            Some(&tr("files-confirm-close-detail")),
            &[
                PromptButton::cancel(tr("files-keep-transferring")),
                PromptButton::new(tr("files-cancel-transfer-close")),
            ],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            let close = matches!(answer.await, Ok(1));
            let _ = cx.update(|window, cx| {
                this.update(cx, |this, cx| {
                    this.confirming_close = false;
                    if close {
                        this.operation = None;
                        window.remove_window();
                    }
                    cx.notify();
                })
            });
        })
        .detach();
        false
    }

    fn run<T: Send + 'static>(
        &mut self,
        task: JoinHandle<Result<T, String>>,
        operation: fn(AbortHandle) -> Operation,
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
        if !self.connected() || self.operation.is_some() {
            return;
        }
        self.status = transfer_result
            .clone()
            .unwrap_or_else(|| tr("files-loading-directory"));
        let backend = self.backend.clone();
        let task = self
            .backend
            .runtime
            .spawn(async move { backend.list(path).await });
        self.run(
            task,
            Operation::Listing,
            move |this, result, _, _| match result {
                Ok((directory, entries)) => {
                    if this.directory.as_ref() != Some(&directory) && !entries.is_empty() {
                        this.scroll.scroll_to_item(0, ScrollStrategy::Top);
                    }
                    this.directory = Some(directory);
                    this.entries = entries;
                    this.selected = None;
                    this.status = transfer_result.unwrap_or_default();
                }
                Err(error) => {
                    this.status = match transfer_result {
                        Some(message) => tr_args(
                            "files-refresh-error",
                            &[("message", &message), ("error", &error)],
                        ),
                        None => tr_args("files-load-error", &[("error", &error)]),
                    };
                }
            },
            window,
            cx,
        );
    }

    fn choose_upload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.ready() {
            return;
        }
        let Some(directory) = self.directory.clone() else {
            return;
        };
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(tr("files-picker-upload").into()),
        });
        self.wait_for_picker(
            async move { Ok(picker.await??.and_then(|paths| paths.into_iter().next())) },
            Transfer::Upload { directory },
            window,
            cx,
        );
    }

    fn selected_file(&self) -> Option<&RemoteEntry> {
        self.entries
            .get(self.selected?)
            .filter(|entry| entry.is_file)
    }

    fn choose_download(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.ready() {
            return;
        }
        let Some(entry) = self.selected_file() else {
            return;
        };
        let initial_dir = std::env::home_dir().unwrap_or_else(|| PathBuf::from("."));
        let picker = cx.prompt_for_new_path(&initial_dir, Some(suggested_filename(&entry.name)));
        let transfer = Transfer::Download {
            remote: entry.path.clone(),
            name: entry.name.clone(),
        };
        self.wait_for_picker(async move { picker.await? }, transfer, window, cx);
    }

    fn wait_for_picker(
        &mut self,
        picker: impl Future<Output = gpui_kit::Result<Option<PathBuf>>> + 'static,
        transfer: Transfer,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.operation = Some(Operation::Picker);
        cx.spawn_in(window, async move |this, cx| {
            let path = picker.await;
            let _ = cx.update(|window, cx| {
                this.update(cx, |this, cx| {
                    this.operation = None;
                    if this.connected() {
                        match path {
                            Ok(Some(path)) => this.transfer(transfer, path, window, cx),
                            Ok(None) => (),
                            Err(error) => {
                                this.status =
                                    tr_args("files-picker-error", &[("error", &error.to_string())])
                            }
                        }
                    }
                    cx.notify();
                })
            });
        })
        .detach();
        cx.notify();
    }

    fn transfer(
        &mut self,
        transfer: Transfer,
        local: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let backend = self.backend.clone();
        let (name, refresh, progress, completed, failed, task) = match transfer {
            Transfer::Upload { directory } => {
                let name = local
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned();
                let refresh = Some(directory.clone());
                let task = self
                    .backend
                    .runtime
                    .spawn(async move { backend.upload(local, directory).await });
                (
                    name,
                    refresh,
                    "files-uploading",
                    "files-uploaded",
                    "files-upload-error",
                    task,
                )
            }
            Transfer::Download { remote, name } => {
                let task = self
                    .backend
                    .runtime
                    .spawn(async move { backend.download(remote, local).await });
                (
                    name,
                    None,
                    "files-downloading",
                    "files-downloaded",
                    "files-download-error",
                    task,
                )
            }
        };
        self.status = tr_args(progress, &[("name", &name)]);
        self.run(
            task,
            Operation::Transfer,
            move |this, result, window, cx| match result {
                Ok(bytes) => {
                    let message = tr_count(completed, bytes, &[("name", &name)]);
                    if let Some(directory) = refresh {
                        this.list(directory, Some(message), window, cx);
                    } else {
                        this.status = message;
                    }
                }
                Err(error) => this.status = tr_args(failed, &[("name", &name), ("error", &error)]),
            },
            window,
            cx,
        );
    }
}

// Save dialogs interpret suggested names using local filesystem conventions.
fn suggested_filename(name: &str) -> &str {
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    let numbered_device = stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"))
        .is_some_and(|suffix| {
            matches!(
                suffix,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        });
    if name.is_empty()
        || name.len() > 255
        || name.ends_with(['.', ' '])
        || name.contains(['/', '\\', ':', '<', '>', '"', '|', '?', '*'])
        || name.chars().any(char::is_control)
        || matches!(
            stem.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        )
        || numbered_device
    {
        "download"
    } else {
        name
    }
}

impl Render for FilesWindow {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let ready = self.ready();
        let parent = self.directory.as_deref().and_then(|path| {
            let (parent, _) = path.trim_end_matches('/').rsplit_once('/')?;
            Some(if parent.is_empty() { "/" } else { parent }.to_owned())
        });
        let toolbar = div()
            .flex()
            .items_center()
            .gap_2()
            .child(
                Button::new("files-up")
                    .small()
                    .label(tr("files-up"))
                    .disabled(!ready || parent.is_none())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if let Some(parent) = &parent {
                            this.list(parent.clone(), None, window, cx);
                        }
                    })),
            )
            .child(
                Button::new("files-refresh")
                    .small()
                    .label(tr("files-refresh"))
                    .disabled(!ready)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.list(
                            this.directory.clone().unwrap_or_else(|| ".".into()),
                            None,
                            window,
                            cx,
                        );
                    })),
            )
            .child(
                Button::new("files-upload")
                    .small()
                    .label(tr("files-upload"))
                    .disabled(!ready || self.directory.is_none())
                    .on_click(cx.listener(|this, _, window, cx| this.choose_upload(window, cx))),
            )
            .child(
                Button::new("files-download")
                    .small()
                    .label(tr("files-download"))
                    .disabled(!ready || self.selected_file().is_none())
                    .on_click(cx.listener(|this, _, window, cx| this.choose_download(window, cx))),
            );

        let entries = uniform_list(
            "remote-entries",
            self.entries.len(),
            cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                range
                    .map(|index| {
                        let entry = &this.entries[index];
                        let kind = if entry.is_dir {
                            tr("files-kind-folder")
                        } else if entry.is_file {
                            tr("files-kind-file")
                        } else {
                            tr("files-kind-other")
                        };
                        let active = this.ready() && (entry.is_dir || entry.is_file);
                        let hover = cx.theme().list_hover;
                        div()
                            .id(("entry", index))
                            .h(px(32.))
                            .px_2()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .when(this.selected == Some(index), |row| {
                                row.bg(cx.theme().list_active)
                            })
                            .when(active, |row| {
                                row.cursor_pointer().hover(|row| row.bg(hover)).on_click(
                                    cx.listener(move |this, _, window, cx| {
                                        if !this.ready() {
                                            return;
                                        }
                                        let Some(entry) = this.entries.get(index) else {
                                            return;
                                        };
                                        if entry.is_dir {
                                            this.list(entry.path.clone(), None, window, cx);
                                        } else if entry.is_file {
                                            this.selected = Some(index);
                                            cx.notify();
                                        }
                                    }),
                                )
                            })
                            .child(div().truncate().child(entry.name.clone()))
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(kind),
                            )
                            .test_support()
                    })
                    .collect()
            }),
        )
        .track_scroll(&self.scroll)
        .flex_1()
        .min_h_0();

        div()
            .size_full()
            .flex()
            .flex_col()
            .p_3()
            .gap_2()
            .font_family(cx.theme().font_family.clone())
            .text_sm()
            .child(tr_args(
                "files-panel-title",
                &[("host", &self.backend.host)],
            ))
            .child(toolbar)
            .when_some(self.directory.clone(), |view, path| {
                view.child(
                    div()
                        .font_family(cx.theme().mono_font_family.clone())
                        .child(path),
                )
            })
            .when(
                self.directory.is_some() && self.entries.is_empty(),
                |view| view.child(tr("files-empty")),
            )
            .child(entries)
            .when(!self.status.is_empty(), |view| {
                view.child(div().flex_shrink_0().child(self.status.clone()))
            })
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;
    use crate::{
        files_backend::{
            server::{Behavior, DEADLINE, TestServer},
            transfer_tests::start,
        },
        session::Session,
    };
    use gpui_kit::{
        AnyWindowHandle, ElementId, Entity, TestAppContext, VisualTestContext, WindowOptions,
        test::TestWindowExt,
    };
    use tokio::runtime::{Builder, Runtime};

    #[test]
    fn suggested_save_name_is_a_portable_basename() {
        for valid in ["hello.bin", "报告 1.txt", ".hidden", "console", "com10.txt"] {
            assert_eq!(suggested_filename(valid), valid);
        }
        for invalid in [
            "",
            ".",
            "..",
            "a/b",
            r"a\b",
            "report:",
            "a\nfile",
            "a*b",
            "a?b",
            "ab.",
            "ab ",
            "Nul",
            "cOn .txt",
            "COM1.log",
            "Lpt².txt",
            "CONOUT$",
        ] {
            assert_eq!(suggested_filename(invalid), "download", "{invalid:?}");
        }
    }

    fn open(
        behavior: Behavior,
        runtime: &Runtime,
        cx: &mut TestAppContext,
    ) -> (TestServer, Session, AnyWindowHandle, Entity<FilesWindow>) {
        let (server, session, backend) = runtime.block_on(async {
            let server = TestServer::start(behavior).await;
            let (session, backend) = start(&server).await;
            (server, session, backend)
        });
        cx.update(crate::app::init_app);
        let (handle, view) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| FilesWindow::new(backend, window, cx))
            })
            .unwrap()
        });
        wait_for_directory("/", &view, runtime, cx);
        (server, session, handle, view)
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
                view.read(cx).directory.as_deref() == Some(path) && view.read(cx).ready()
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

    #[gpui_kit::test]
    fn browse_transfer_and_cancel_system_pickers(cx: &mut TestAppContext) {
        let runtime = Builder::new_current_thread().enable_all().build().unwrap();
        let (server, session, handle, view) = open(Behavior::Nested, &runtime, cx);
        click(handle, ("entry", 0_usize), cx);
        wait_for_directory("/nested", &view, &runtime, cx);
        click(handle, "files-upload", cx);
        cx.simulate_path_prompt_response(|options| {
            assert!(options.files && !options.directories && !options.multiple);
            None
        });
        cx.run_until_parked();
        click(handle, ("entry", 0_usize), cx);
        click(handle, "files-download", cx);
        cx.simulate_new_path_selection(|_| None);
        cx.run_until_parked();
        assert!(cx.update(|cx| view.read(cx).ready()));
        assert_eq!(
            cx.update(|cx| view.read(cx).selected_file().unwrap().name.clone()),
            "inside.bin"
        );
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("sample.bin");
        let downloaded = temp.path().join("renamed-copy");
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
        click(handle, ("entry", 1_usize), cx);
        click(handle, "files-download", cx);
        cx.simulate_new_path_selection(|_| Some(downloaded.clone()));
        wait_for_directory("/nested", &view, &runtime, cx);
        assert_eq!(std::fs::read(downloaded).unwrap(), bytes);

        click(handle, "files-up", cx);
        wait_for_directory("/", &view, &runtime, cx);

        // A dialog that was open when the terminal closed cannot start a transfer.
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
    fn keep_or_cancel_transfer_from_native_close_and_command_w(cx: &mut TestAppContext) {
        let runtime = Builder::new_current_thread().enable_all().build().unwrap();
        let (server, _session, handle, view) = open(Behavior::SilentRead, &runtime, cx);
        let temp = tempfile::tempdir().unwrap();
        let local = temp.path().join("local-copy.bin");
        click(handle, ("entry", 1_usize), cx);
        click(handle, "files-download", cx);
        cx.simulate_new_path_selection(|_| Some(local.clone()));
        cx.run_until_parked();
        runtime.block_on(async {
            tokio::time::timeout(DEADLINE, server.read_started.notified())
                .await
                .unwrap();
        });
        assert!(!VisualTestContext::from_window(handle, cx).simulate_close());
        assert!(cx.pending_prompt().unwrap().1.contains("partial file"));
        cx.simulate_prompt_answer("Keep Transferring");
        cx.run_until_parked();
        assert!(cx.update(|cx| matches!(view.read(cx).operation, Some(Operation::Transfer(_)))));

        handle
            .update(cx, |_, window, cx| {
                window.activate_window();
                window.render_frame(cx);
                window.press("cmd-w", cx);
            })
            .unwrap();
        cx.simulate_prompt_answer("Cancel Transfer and Close");
        cx.run_until_parked();
        assert!(cx.update(|cx| cx.windows().is_empty()));
        assert!(!local.exists());
    }
}
