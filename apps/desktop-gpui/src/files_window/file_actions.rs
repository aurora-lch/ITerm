use std::cell::Cell;

use gpui_kit::{
    Action, App, KeyBinding, OperatingSystem, WeakEntity,
    base::actions::{Cancel, Confirm, SelectDown, SelectUp},
    component::{
        WindowExt,
        button::ButtonVariants,
        dialog::{DialogAction, DialogClose, DialogFooter},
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

    pub(super) fn command_enabled(&self, cmd: Command) -> bool {
        let target = self.selected_entry();
        self.ready()
            && match cmd {
                Command::Download => self.selected_file().is_some(),
                Command::Refresh => true,
                Command::Create => self.directory.is_some(),
                Command::Rename | Command::Delete | Command::Cut => target.is_some(),
                Command::Copy => target.is_some_and(|entry| !entry.kind.is_other()),
                Command::Paste | Command::MoveHere => {
                    self.directory.is_some() && self.clipboard.is_some()
                }
            }
    }

    pub(super) fn command(&mut self, cmd: Command, window: &mut Window, cx: &mut Context<Self>) {
        if !self.command_enabled(cmd) {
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
                    cx.notify();
                }
            }
            Command::Paste | Command::MoveHere => {
                if let Some(mut source) = self.clipboard.clone() {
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
        window.open_dialog(cx, move |dialog, window, cx| {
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
                .title(tr(action.presentation().0))
                .centered()
                .child(field)
                .footer(
                    DialogFooter::new()
                        .child(DialogClose::new().trigger(|button| {
                            button
                                .label(tr("files-action-cancel"))
                                .accessibility_label(tr("files-action-cancel"))
                        }))
                        .child(
                            DialogAction::new().child(
                                Button::new("file-action-ok")
                                    .primary()
                                    .label(tr(commit_label))
                                    .disabled(disabled),
                            ),
                        ),
                )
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
        let panel = cx.weak_entity();
        let cancel = cx.focus_handle();
        let first_frame = Cell::new(true);
        self.operation = Some(Operation::Picker);
        window.open_alert_dialog(cx, move |alert, window, cx| {
            if first_frame.replace(false) {
                cancel.focus(window, cx);
            }
            let panel_for_delete = panel.clone();
            let panel_for_cancel = panel.clone();
            let entry = entry.clone();
            alert
                .centered()
                .title(Label::new(tr_args(
                    "files-action-confirm-delete",
                    &[("name", &entry.name)],
                )))
                .description(
                    Label::new(tr("files-action-delete-detail"))
                        .text_color(cx.theme().muted_foreground),
                )
                .footer(
                    DialogFooter::new()
                        .child(DialogClose::new().trigger(|button| {
                            // The dialog maps Enter to Confirm, even when Cancel has focus.
                            div()
                                .on_action(|_: &Confirm, window, cx| {
                                    window.dispatch_action(Box::new(Cancel), cx);
                                })
                                .child(
                                    button
                                        .track_focus(&cancel)
                                        .label(tr("files-action-cancel"))
                                        .accessibility_label(tr("files-action-cancel")),
                                )
                        }))
                        .child(
                            DialogAction::new().child(
                                Button::new("file-confirm-delete")
                                    .danger()
                                    .label(tr("files-action-delete")),
                            ),
                        ),
                )
                .on_cancel(move |_, _, cx| {
                    let _ = panel_for_cancel.update(cx, |this, cx| {
                        this.operation = None;
                        cx.notify();
                    });
                    true
                })
                .on_ok(move |_, window, cx| {
                    let _ = panel_for_delete.update(cx, |this, cx| {
                        this.operation = None;
                        this.mutate(Mutation::Delete(entry.clone()), window, cx);
                    });
                    true
                })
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
        self.status = tr("files-action-busy");
        self.run(
            task,
            Operation::Mutation,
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
