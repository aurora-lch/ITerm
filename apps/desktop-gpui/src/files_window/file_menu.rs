use gpui_kit::{
    Anchor, Animation, AnimationExt, DismissEvent, HitboxBehavior, LongPressEvent, MouseDownEvent,
    Pixels, Point, Role, TouchPhase, anchored,
    base::{
        LayoutDirection, LogicalStyledExt, POPUP_PRIORITY,
        actions::{Confirm, SelectDown, SelectUp},
        logical_anchor,
    },
    canvas,
    component::{
        ThemeStyled, h_flex,
        kbd::Kbd,
        menu::{PopupMenu, PopupMenuItem},
    },
    deferred, px,
};

use super::{file_actions::Command, *};

pub(super) struct FileMenu {
    popup: Entity<PopupMenu>,
    position: Point<Pixels>,
    _dismiss: Subscription,
}

impl FileMenu {
    fn render(&self, window: &Window, cx: &App) -> impl IntoElement + use<> {
        let motion = &cx.theme().motion;
        let surface = div().child(self.popup.clone());
        let surface = if motion.duration_normal.is_zero() || cx.reduce_motion() {
            surface.into_any_element()
        } else {
            let ease = motion.easing_enter.clone();
            surface
                .with_animation(
                    ("file-menu-entrance", self.popup.entity_id()),
                    Animation::new(motion.duration_normal).with_easing(move |t| ease.sample(t)),
                    |surface, opacity| surface.opacity(opacity),
                )
                .into_any_element()
        };
        let menu = anchored()
            .position(self.position)
            .anchor(logical_anchor(Anchor::TopLeft, LayoutDirection::global(cx)))
            .snap_to_window_with_margin(px(8.))
            .child(surface);
        let viewport = window.viewport_size();
        let layer = div()
            .w(viewport.width)
            .h(viewport.height)
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .child(menu);
        deferred(anchored().position(Point::default()).child(layer)).with_priority(POPUP_PRIORITY)
    }
}

impl FilesWindow {
    pub(super) fn file_menu_overlay(
        &mut self,
        window: &Window,
        cx: &App,
    ) -> Option<impl IntoElement + use<>> {
        // Switching panes unmounts the list but keeps FilesWindow alive.
        self.file_menu
            .take_if(|menu| !menu.popup.focus_handle(cx).is_focused(window));
        self.file_menu.as_ref().map(|menu| menu.render(window, cx))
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
            .child(
                canvas(
                    |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
                    move |_, hitbox, window, _| {
                        window.on_mouse_event(move |event: &LongPressEvent, phase, window, cx| {
                            if phase.bubble()
                                && event.phase == TouchPhase::Started
                                && !window.default_prevented()
                                && hitbox.is_hovered_at(event.start_position, window)
                            {
                                window.prevent_default();
                                let _ = panel.update(cx, |this, cx| {
                                    if this.ready() {
                                        this.selected_row =
                                            this.row_at_position(event.start_position);
                                    }
                                    this.open_file_menu(event.start_position, window, cx);
                                });
                            }
                        });
                    },
                )
                .absolute()
                .inset_0(),
            )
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
        let popup = PopupMenu::build(window, cx, |menu, _, cx| {
            let mut menu = menu.action_context(self.list_focus.clone());
            if self.selected_file().is_some() {
                menu = menu
                    .item(self.file_menu_item(Command::Download, cx))
                    .separator();
            }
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
                menu = menu.item(self.file_menu_item(cmd, cx));
            }
            menu
        });
        popup.focus_handle(cx).focus(window, cx);
        let dismiss = cx.subscribe_in(&popup, window, |this, _, _: &DismissEvent, _, cx| {
            this.file_menu = None;
            cx.notify();
        });
        self.file_menu = Some(FileMenu {
            popup,
            position,
            _dismiss: dismiss,
        });
        cx.notify();
    }

    fn file_menu_item(&self, cmd: Command, cx: &App) -> PopupMenuItem {
        let (action_label, icon) = cmd.presentation();
        let label = tr(match cmd {
            Command::Create => "files-menu-create",
            Command::Rename => "files-menu-rename",
            Command::Delete => "files-menu-delete",
            _ => action_label,
        });
        let enabled = self.command_enabled(cmd);
        let item = if cmd == Command::Delete && enabled {
            let focus = self.list_focus.clone();
            PopupMenuItem::element(move |window, cx| {
                h_flex()
                    .id("file-menu-delete-label")
                    .test_support()
                    .aria_label(label.clone())
                    .flex_row_dir(cx)
                    .flex_1()
                    .gap_3()
                    .justify_between()
                    .child(Label::new(label.clone()).text_color(cx.theme().danger))
                    .children(
                        Kbd::binding_for_action_in(&cmd, &focus, window).map(|hint| {
                            hint.p_0()
                                .flex_nowrap()
                                .border_0()
                                .bg(gpui_kit::transparent_white())
                        }),
                    )
            })
            .icon(Icon::new(icon).text_color(cx.theme().danger))
        } else {
            PopupMenuItem::new(label).icon(icon)
        };
        item.action(Box::new(cmd)).disabled(!enabled)
    }
}
