use crate::ui::{ContextPopup, menu_long_press};
use gpui_kit::{
    MouseDownEvent, Pixels, Point, Role,
    base::actions::{Confirm, SelectDown, SelectUp},
    component::{
        ThemeStyled,
        menu::{PopupMenu, PopupMenuItem},
    },
    px,
};

use super::{file_actions::Command, *};

impl FilesWindow {
    pub(super) fn file_menu_surface(
        &self,
        surface: Div,
        window: &Window,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let focus_visible = self.list_focus.is_focused(window) && window.last_input_was_keyboard();
        surface
            .id("files-list-surface")
            .test_support()
            .role(Role::ListBox)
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
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.open_file_menu(event.position, window, cx);
                }),
            )
            .child(menu_long_press(cx.listener(
                |this, position, window, cx| {
                    if this.ready() {
                        this.selected_row = this.row_at_position(*position);
                    }
                    this.open_file_menu(*position, window, cx);
                },
            )))
    }

    fn row_at_position(&self, position: Point<Pixels>) -> Option<usize> {
        let count = self.first_entry_row() + self.entries.len();
        let scroll = self.scroll.0.borrow();
        let viewport = scroll.base_handle.bounds();
        let height = scroll.last_item_size?.contents.height;
        if count == 0 || height <= px(0.) || !viewport.contains(&position) {
            return None;
        }
        let y = position.y - viewport.top() - scroll.base_handle.offset().y;
        let index = (y / (height / count as f32)).floor();
        (index >= 0. && index < count as f32).then_some(index as usize)
    }

    fn open_file_menu(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let items = |cmd| self.file_menu_item(cmd, self.command_enabled(cmd, cx));
        let download = self
            .selected_file()
            .is_some()
            .then(|| items(Command::Download));
        let commands = [
            Command::Refresh,
            Command::Create,
            Command::Copy,
            Command::Cut,
            Command::Paste,
            Command::Rename,
            Command::Delete,
        ]
        .map(|cmd| (cmd, items(cmd)));
        let popup = PopupMenu::build(window, cx, |menu, _, _| {
            let mut menu = menu.action_context(self.list_focus.clone());
            if let Some(item) = download {
                menu = menu.item(item).separator();
            }
            for (cmd, item) in commands {
                if matches!(cmd, Command::Copy | Command::Rename) {
                    menu = menu.separator();
                }
                menu = menu.item(item);
            }
            menu
        });
        self.file_menu = Some(ContextPopup::open(popup, position, window, cx, |this| {
            this.file_menu = None;
        }));
    }

    fn file_menu_item(&self, cmd: Command, enabled: bool) -> PopupMenuItem {
        let (action_label, icon) = cmd.presentation();
        let label = match cmd {
            Command::Create => "files-menu-create",
            Command::Rename => "files-menu-rename",
            Command::Delete => "files-menu-delete",
            _ => action_label,
        };
        let item = crate::ui::menu_action(
            label,
            cmd,
            &self.list_focus,
            icon,
            enabled,
            cmd == Command::Delete,
        );
        if matches!(cmd, Command::Create | Command::Rename) {
            let target = self.list_focus.clone();
            item.on_click(move |_, window, cx| {
                let target = target.clone();
                window.defer(cx, move |window, cx| {
                    // The modal samples the last frame. Paint the list once
                    // after dismissal so the menu is absent from its backdrop.
                    window.refresh();
                    window.draw(cx).clear(cx);
                    target.dispatch_action(&cmd, window, cx);
                });
            })
        } else {
            item
        }
    }
}
