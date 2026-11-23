use std::cell::Cell;

use gpui_kit::{
    Action, App, KeyBinding, OperatingSystem, WeakEntity,
    base::actions::{Confirm, SelectDown, SelectUp},
    component::{
        button::ButtonVariants,
        dialog::{DialogAction, DialogClose},
        form::Field,
        input::InputGroup,
    },
};

use super::*;

#[derive(Clone)]
pub(super) struct RemoteClipboard {
    entry: RemoteEntry,
    cut: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Action)]
#[action(namespace = sftp, no_json)]
pub(super) enum Command {
    Download,
    Refresh,
    Create,
    Rename,
    Delete,
    Copy,
    Cut,
    Paste,
    MoveHere,
}

impl Command {
    pub(super) fn presentation(self) -> (&'static str, IconName) {
        match self {
            Self::Download => ("files-download", IconName::Download),
            Self::Refresh => ("files-refresh", IconName::RefreshCw),
            Self::Create => ("files-action-create", IconName::FolderPlus),
            Self::Rename => ("files-action-rename", IconName::Pencil),
            Self::Delete => ("files-action-delete", IconName::Trash),
            Self::Copy => ("files-action-copy", IconName::Copy),
            Self::Cut => ("files-action-cut", IconName::Scissors),
            Self::Paste | Self::MoveHere => ("files-action-paste", IconName::ClipboardPaste),
        }
    }
}

struct ClipboardOwner(WeakEntity<FilesWindow>);

impl gpui_kit::Global for ClipboardOwner {}

enum Mutation {
    Create(String),
    Rename(RemoteEntry, String),
    Delete(RemoteEntry),
    Paste(RemoteClipboard),
}

impl FilesWindow {
    pub(crate) fn bind_keys(cx: &mut App) {
        let context = Some("SftpFileList");
        let mac = cx.platform_info().os == OperatingSystem::Mac;
        cx.bind_keys([
            KeyBinding::new("up", SelectUp, context),
            KeyBinding::new("down", SelectDown, context),
            KeyBinding::new(
                if mac { "cmd-down" } else { "enter" },
                Confirm { secondary: false },
                context,
            ),
        ]);
        for (command, mac_key, windows_key) in [
            (Command::Download, "cmd-s", "ctrl-s"),
            (Command::Refresh, "cmd-r", "f5"),
            (Command::Create, "cmd-shift-n", "ctrl-shift-n"),
            (Command::Copy, "cmd-c", "ctrl-c"),
            (Command::Cut, "cmd-x", "ctrl-x"),
            (Command::Paste, "cmd-v", "ctrl-v"),
            (Command::Rename, "enter", "f2"),
            (Command::Delete, "cmd-backspace", "delete"),
        ] {
            cx.bind_keys([KeyBinding::new(
                if mac { mac_key } else { windows_key },
                command,
                context,
            )]);
        }
        if mac {
            cx.bind_keys([KeyBinding::new("alt-cmd-v", Command::MoveHere, context)]);
        }
    }

    // The source tab owns the selection. A weak reference lets closing it
    // invalidate the shared clipboard without keeping an SSH connection alive.
    fn clipboard_owner(&self, cx: &Context<Self>) -> bool {
        cx.try_global::<ClipboardOwner>()
            .is_some_and(|owner| owner.0 == cx.weak_entity())
    }

    fn remote_clipboard(&self, cx: &Context<Self>) -> Option<RemoteFile> {
        let owner = &cx.try_global::<ClipboardOwner>()?.0;
        if *owner == cx.weak_entity() {
            return None;
        }
        owner
            .read_with(cx, |panel, _| {
                let item = panel.clipboard.as_ref()?;
                (panel.connected() && !item.cut && item.entry.kind.is_file()).then(|| RemoteFile {
                    panel: owner.clone(),
                    entry: item.entry.clone(),
                })
            })
            .ok()
            .flatten()
    }

    pub(super) fn command_enabled(&self, cmd: Command, cx: &Context<Self>) -> bool {
        let target = self.selected_entry();
        self.ready()
            && match cmd {
                Command::Download => self.selected_file().is_some(),
                Command::Refresh => true,
                Command::Create => self.directory.is_some(),
                Command::Rename | Command::Delete | Command::Cut => target.is_some(),
                Command::Copy => target.is_some_and(|entry| !entry.kind.is_other()),
                Command::Paste | Command::MoveHere => {
                    self.directory.is_some()
                        && ((self.clipboard_owner(cx) && self.clipboard.is_some())
                            || (cmd == Command::Paste && self.remote_clipboard(cx).is_some()))
                }
            }
    }

    pub(super) fn command(&mut self, cmd: Command, window: &mut Window, cx: &mut Context<Self>) {
        if !self.command_enabled(cmd, cx) {
            return;
        }
        let entry = self.selected_entry().cloned();
        match cmd {
            Command::Download => self.choose_download(window, cx),
            Command::Refresh => self.list(
                self.directory.clone().unwrap_or_else(|| ".".into()),
                None,
                window,
                cx,
            ),
            Command::Create => self.name_dialog(None, window, cx),
            Command::Rename => {
                if let Some(entry) = entry {
                    self.name_dialog(Some(entry), window, cx);
                }
            }
            Command::Delete => {
                if let Some(entry) = entry {
                    self.confirm_delete(entry, window, cx);
                }
            }
            Command::Copy | Command::Cut => {
                if let Some(entry) = entry {
                    let cut = matches!(cmd, Command::Cut);
                    self.status = tr_args(
                        if cut {
                            "files-cut-ready"
                        } else {
                            "files-copy-ready"
                        },
                        &[("name", &entry.name)],
                    );
                    self.clipboard = Some(RemoteClipboard { entry, cut });
                    let owner = ClipboardOwner(cx.weak_entity());
                    cx.set_global(owner);
                    cx.notify();
                }
            }
            Command::Paste | Command::MoveHere => {
                if let Some(file) = self.remote_clipboard(cx) {
                    self.copy_from_server(&file, window, cx);
                } else if let Some(mut source) = self.clipboard.clone() {
                    source.cut |= cmd == Command::MoveHere;
                    self.mutate(Mutation::Paste(source), window, cx);
                }
            }
        }
    }

    fn name_dialog(
        &self,
        target: Option<RemoteEntry>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(directory) = self.directory.clone() else {
            return;
        };
        let action = if target.is_some() {
            Command::Rename
        } else {
            Command::Create
        };
        let initial = target
            .as_ref()
            .map(|entry| entry.name.clone())
            .unwrap_or_default();
        let input = cx.new(|cx| InputState::new(window, cx).default_value(initial));
        let panel: WeakEntity<Self> = cx.weak_entity();
        let first_frame = Cell::new(true);
        let title = tr(action.presentation().0);
        crate::ui::open_dialog(window, cx, title, move |dialog, window, cx| {
            if first_frame.replace(false) {
                input.update(cx, |state, cx| {
                    state.focus(window, cx);
                    state.select_all(window, cx);
                });
            }
            let input_for_ok = input.clone();
            let target = target.clone();
            let panel = panel.clone();
            let directory = directory.clone();
            let name = input.read(cx).value();
            let error = FilesBackend::validate_name(&directory, &name).err();
            let disabled = error.is_some();
            let invalid = disabled && !name.is_empty();
            let commit_label = if target.is_some() {
                "files-action-rename"
            } else {
                "files-action-create-confirm"
            };
            let field = Field::new()
                .label(tr("files-action-name"))
                .child(
                    InputGroup::new("file-action-name-group")
                        .invalid(invalid)
                        .input(
                            Input::new(&input)
                                .id("file-action-name")
                                .aria_label(tr("files-action-name")),
                        ),
                )
                .when_some(error, |field, message| {
                    if !invalid {
                        return field.description(message);
                    }
                    field.description_fn(move |_, cx| {
                        div()
                            .id("file-action-name-error")
                            .test_support()
                            .role(gpui_kit::Role::Alert)
                            .aria_label(message.clone())
                            .text_color(cx.theme().danger)
                            .child(message.clone())
                    })
                });
            dialog
                .centered()
                .child(field)
                .footer(crate::ui::dialog_footer([
                    DialogClose::new()
                        .trigger(|button| {
                            button
                                .cursor_pointer()
                                .label(tr("files-action-cancel"))
                                .accessibility_label(tr("files-action-cancel"))
                        })
                        .into_any_element(),
                    DialogAction::new()
                        .child(
                            crate::ui::button("file-action-ok", !disabled)
                                .primary()
                                .label(tr(commit_label)),
                        )
                        .into_any_element(),
                ]))
                .on_ok(move |_, window, cx| {
                    let name = input_for_ok.read(cx).value().to_string();
                    if FilesBackend::validate_name(&directory, &name).is_err() {
                        return false;
                    }
                    let _ = panel.update(cx, |this, cx| {
                        if this.directory.as_ref() == Some(&directory) {
                            let op = match &target {
                                Some(entry) => Mutation::Rename(entry.clone(), name),
                                None => Mutation::Create(name),
                            };
                            this.mutate(op, window, cx);
                        }
                    });
                    true
                })
        });
    }

    fn confirm_delete(&mut self, entry: RemoteEntry, window: &mut Window, cx: &mut Context<Self>) {
        let answer = window.prompt(
            PromptLevel::Warning,
            &tr_args("files-action-confirm-delete", &[("name", &entry.name)]),
            Some(&tr("files-action-delete-detail")),
            &[
                PromptButton::cancel(tr("files-action-cancel")),
                PromptButton::new(tr("files-action-delete")),
            ],
            cx,
        );
        let response = cx.spawn_in(window, async move |this, cx| {
            let confirmed = matches!(answer.await, Ok(1));
            let _ = cx.update(|window, cx| {
                this.update(cx, |this, cx| {
                    this.operation = None;
                    if confirmed {
                        this.mutate(Mutation::Delete(entry), window, cx);
                    }
                    cx.notify();
                })
            });
        });
        self.operation = Some(Operation::Picker {
            _response: response,
        });
        cx.notify();
    }

    fn mutate(&mut self, op: Mutation, window: &mut Window, cx: &mut Context<Self>) {
        if !self.ready() {
            return;
        }
        let Some(directory) = self.directory.clone() else {
            return;
        };
        let (action, clear_clipboard) = match &op {
            Mutation::Create(_) => (Command::Create, false),
            Mutation::Paste(source) => (Command::Paste, source.cut),
            Mutation::Rename(entry, _) | Mutation::Delete(entry) => {
                let affected = self.clipboard.as_ref().is_some_and(|source| {
                    source.entry.path == entry.path
                        || source
                            .entry
                            .path
                            .strip_prefix(&entry.path)
                            .is_some_and(|rest| rest.starts_with('/'))
                });
                (
                    if matches!(op, Mutation::Rename(..)) {
                        Command::Rename
                    } else {
                        Command::Delete
                    },
                    affected,
                )
            }
        };
        let (progress, name) = match &op {
            Mutation::Create(name) => ("files-creating", name),
            Mutation::Rename(entry, _) => ("files-renaming", &entry.name),
            Mutation::Delete(entry) => ("files-deleting", &entry.name),
            Mutation::Paste(source) if source.cut => ("files-moving", &source.entry.name),
            Mutation::Paste(source) => ("files-copying", &source.entry.name),
        };
        self.status = tr_args(progress, &[("name", name)]);
        let backend = self.backend.clone();
        let destination = directory.clone();
        let task = self.backend.runtime.spawn(async move {
            match op {
                Mutation::Create(name) => backend.create_directory(destination, name).await,
                Mutation::Rename(entry, name) => backend.rename_entry(entry, name).await,
                Mutation::Delete(entry) => backend.delete_entry(entry).await,
                Mutation::Paste(source) => {
                    backend
                        .paste_entry(source.entry, destination, source.cut)
                        .await
                }
            }
        });
        self.run(
            task,
            Operation::Changing,
            move |this, result, window, cx| {
                if result.is_ok() && clear_clipboard {
                    this.clipboard = None;
                }
                let status = result.err().map(|error| {
                    tr_args(
                        "files-action-failed",
                        &[("action", &tr(action.presentation().0)), ("error", &error)],
                    )
                });
                // A recursive operation can change part of a remote tree before an error.
                this.list(directory, status, window, cx);
            },
            window,
            cx,
        );
    }
}
