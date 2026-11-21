use std::cell::Cell;

use gpui_kit::{
    Action, App, KeyBinding, MouseButton, MouseDownEvent, OperatingSystem, WeakEntity,
    base::actions::{Confirm, SelectDown, SelectUp},
    component::{
        ThemeStyled, WindowExt,
        button::ButtonVariants,
        dialog::{DialogAction, DialogClose, DialogFooter},
        form::Field,
        input::InputGroup,
        menu::{ContextMenuExt, PopupMenuItem},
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
enum Command {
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
    fn presentation(self) -> (&'static str, IconName) {
        match self {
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

    fn command_enabled(&self, cmd: Command) -> bool {
        let target = self.selected_entry();
        self.ready()
            && match cmd {
                Command::Refresh => true,
                Command::Create => self.directory.is_some(),
                Command::Rename | Command::Delete | Command::Cut => target.is_some(),
                Command::Copy => target.is_some_and(|entry| !entry.kind.is_other()),
                Command::Paste | Command::MoveHere => {
                    self.directory.is_some() && self.clipboard.is_some()
                }
            }
    }

    pub(super) fn file_menu_surface(
        &self,
        surface: Div,
        window: &Window,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let panel = cx.weak_entity();
        let focus_visible = self.list_focus.is_focused(window) && window.last_input_was_keyboard();
        surface
            .id("files-list-surface")
            .test_support()
            .role(gpui_kit::Role::ListBox)
            .aria_label(tr("sidebar-files"))
            .key_context("SftpFileList")
            .track_focus(&self.list_focus)
            .when(focus_visible, |surface| {
                surface.focus_ring_style(window, cx)
            })
            .on_action(cx.listener(|this, _: &SelectUp, _, cx| this.move_selection(-1, cx)))
            .on_action(cx.listener(|this, _: &SelectDown, _, cx| this.move_selection(1, cx)))
            .on_action(
                cx.listener(|this, _: &Confirm, window, cx| this.open_selected_folder(window, cx)),
            )
            .on_action(
                cx.listener(|this, action: &Command, window, cx| this.command(*action, window, cx)),
            )
            .capture_any_mouse_down(cx.listener(|this, event: &MouseDownEvent, window, cx| {
                if matches!(event.button, MouseButton::Left | MouseButton::Right) {
                    this.list_focus.focus(window, cx);
                }
                if event.button == MouseButton::Right && this.ready() {
                    this.selected_row = None;
                    cx.notify();
                }
            }))
            .context_menu(move |mut menu, _, cx| {
                let Some(view) = panel.upgrade() else {
                    return menu;
                };
                let this = view.read(cx);
                menu = menu.action_context(this.list_focus.clone());
                for cmd in [
                    Command::Refresh,
                    Command::Create,
                    Command::Copy,
                    Command::Cut,
                    Command::Paste,
                    Command::Rename,
                    Command::Delete,
                ] {
                    if matches!(cmd, Command::Copy | Command::Rename) {
                        menu = menu.separator();
                    }
                    let (action_label, icon) = cmd.presentation();
                    let label = match cmd {
                        Command::Create => "files-menu-create",
                        Command::Rename => "files-menu-rename",
                        Command::Delete => "files-menu-delete",
                        _ => action_label,
                    };
                    menu = menu.item(
                        PopupMenuItem::new(tr(label))
                            .icon(icon)
                            .action(Box::new(cmd))
                            .disabled(!this.command_enabled(cmd)),
                    );
                }
                menu
            })
    }

    fn command(&mut self, cmd: Command, window: &mut Window, cx: &mut Context<Self>) {
        if !self.command_enabled(cmd) {
            return;
        }
        let entry = self.selected_entry().cloned();
        match cmd {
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
        self.operation = Some(Operation::Picker);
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
        cx.spawn_in(window, async move |this, cx| {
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
        })
        .detach();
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
