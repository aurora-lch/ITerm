use gpui_kit::{
    App, ClickEvent, Context, DismissEvent, Entity, FocusHandle, Focusable, MouseButton, OwnedMenu,
    OwnedMenuItem, Role, SharedString, Subscription, TestSupportExt, Window, anchored,
    base::actions::{SelectLeft, SelectRight},
    component::{
        Selectable, Sizable,
        button::{Button, ButtonVariants},
        h_flex,
        kbd::Kbd,
        menu::{PopupMenu, PopupMenuItem},
    },
    deferred, div,
    prelude::*,
    px,
};

pub(crate) struct WindowsMenuBar {
    menus: Vec<OwnedMenu>,
    open: Option<OpenMenu>,
}

struct OpenMenu {
    index: usize,
    popup: Entity<PopupMenu>,
    action_context: Option<FocusHandle>,
    _dismiss: Subscription,
}

impl WindowsMenuBar {
    pub(crate) fn new(cx: &mut App) -> Entity<Self> {
        cx.new(|cx| Self {
            menus: cx.get_menus().unwrap_or_default(),
            open: None,
        })
    }

    fn open(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let focus = self
            .open
            .as_ref()
            .map(|menu| menu.action_context.clone())
            .unwrap_or_else(|| window.focused(cx));
        let popup = PopupMenu::build(window, cx, |popup, window, cx| {
            menu_items(popup, &self.menus[index], focus.as_ref(), window, cx)
        });
        let dismiss = cx.subscribe(&popup, |this, _, _: &DismissEvent, cx| {
            this.open = None;
            cx.notify();
        });
        popup.focus_handle(cx).focus(window, cx);
        self.open = Some(OpenMenu {
            index,
            popup,
            action_context: focus,
            _dismiss: dismiss,
        });
        cx.notify();
    }

    fn toggle(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.open.as_ref().is_some_and(|menu| menu.index == index) {
            if let Some(focus) = self.open.take().and_then(|menu| menu.action_context) {
                focus.focus(window, cx);
            }
            cx.notify();
        } else {
            self.open(index, window, cx);
        }
    }

    fn switch(&mut self, step: isize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(menu) = &self.open {
            let count = self.menus.len() as isize;
            for offset in 1..=count {
                let index = (menu.index as isize + offset * step).rem_euclid(count) as usize;
                if !self.menus[index].disabled {
                    self.open(index, window, cx);
                    break;
                }
            }
        }
    }
}

impl Render for WindowsMenuBar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .id("app-menu-bar")
            .role(Role::MenuBar)
            .key_context("AppMenuBar")
            .size_full()
            .gap_x_1()
            .on_action(cx.listener(|this, _: &SelectLeft, window, cx| this.switch(-1, window, cx)))
            .on_action(cx.listener(|this, _: &SelectRight, window, cx| this.switch(1, window, cx)))
            .children(self.menus.iter().enumerate().map(|(index, menu)| {
                let open = self.open.as_ref().filter(|open| open.index == index);
                div()
                    .id(index)
                    .relative()
                    .child(
                        menu_heading(menu, open.is_some())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, window, cx| {
                                    window.prevent_default();
                                    cx.stop_propagation();
                                    this.toggle(index, window, cx);
                                }),
                            )
                            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                                if !matches!(event, ClickEvent::Mouse(_)) {
                                    this.toggle(index, window, cx);
                                }
                            })),
                    )
                    .when(!menu.disabled, |trigger| {
                        trigger.on_hover(cx.listener(move |this, hovered, window, cx| {
                            if *hovered
                                && this.open.as_ref().is_some_and(|open| open.index != index)
                            {
                                this.open(index, window, cx);
                            }
                        }))
                    })
                    .when_some(open, |trigger, menu| {
                        trigger.child(deferred(
                            anchored()
                                .snap_to_window_with_margin(px(8.))
                                .child(div().top_1().child(menu.popup.clone())),
                        ))
                    })
            }))
    }
}

fn menu_heading(menu: &OwnedMenu, open: bool) -> Button {
    crate::ui::button("menu", !menu.disabled)
        .small()
        .compact()
        .ghost()
        .py_0p5()
        .label(menu.name.clone())
        .open(open)
}

fn menu_items(
    mut popup: PopupMenu,
    menu: &OwnedMenu,
    focus: Option<&FocusHandle>,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    if let Some(focus) = focus {
        popup = popup.action_context(focus.clone());
    }
    for item in &menu.items {
        popup = match item {
            OwnedMenuItem::Action {
                name,
                action,
                checked,
                disabled,
                ..
            } => {
                let label = SharedString::from(name.clone());
                let enabled = !disabled;
                let shortcut = focus
                    .and_then(|focus| Kbd::binding_for_action_in(action.as_ref(), focus, window))
                    .or_else(|| Kbd::global_binding_for_action(action.as_ref(), window));
                popup.item(
                    PopupMenuItem::element(move |_, _| {
                        command_row(label.clone(), enabled)
                            .children(shortcut.clone().map(|kbd| kbd.appearance(false)))
                    })
                    .on_click(crate::ui::menu_action_handler(
                        action.boxed_clone(),
                        focus.cloned(),
                    ))
                    .disabled(*disabled)
                    .checked(*checked),
                )
            }
            OwnedMenuItem::Separator => popup.separator(),
            OwnedMenuItem::Submenu(submenu) => {
                let submenu = submenu.clone();
                let focus = focus.cloned();
                popup.submenu(
                    submenu.name.clone(),
                    window,
                    cx,
                    move |popup, window, cx| {
                        menu_items(popup, &submenu, focus.as_ref(), window, cx)
                    },
                )
            }
            OwnedMenuItem::SystemMenu(_) => popup,
        };
    }
    popup
}

fn command_row(label: SharedString, enabled: bool) -> impl IntoElement + Styled + ParentElement {
    // Extend through PopupMenu's row padding so its full click target uses the same cursor.
    h_flex()
        .id("command")
        .test_support()
        .aria_label(label.clone())
        .flex_1()
        .self_stretch()
        .items_center()
        .justify_between()
        .gap_3()
        .mx_neg_2()
        .px_2()
        .cursor(crate::ui::action_cursor(enabled))
        .child(gpui_kit::text!(id = "caption", label))
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{CursorStyle, Menu};

    #[test]
    fn windows_menu_headings_and_rows_set_the_cursor_for_their_enabled_state() {
        for (enabled, cursor) in [
            (true, CursorStyle::PointingHand),
            (false, CursorStyle::Arrow),
        ] {
            let menu = Menu::new("Help").disabled(!enabled).owned();
            assert_eq!(
                menu_heading(&menu, false).style().mouse_cursor,
                Some(cursor)
            );
            assert_eq!(
                command_row("Report a Bug…".into(), enabled)
                    .style()
                    .mouse_cursor,
                Some(cursor)
            );
        }
    }
}
