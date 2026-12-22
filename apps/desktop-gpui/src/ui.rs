mod context_popup;
mod destructive_prompt;
pub(crate) use context_popup::{ContextPopup, menu_long_press};
pub(crate) use destructive_prompt::confirm_destructive;

use crate::icons::Glyph;
use gpui_kit::{
    Action, App, CursorStyle, Div, ElementId, FocusHandle, Role, SharedString, TestSupportExt,
    Window,
    base::LogicalStyledExt,
    component::{
        ActiveTheme, Disableable, Icon, Sizable, WindowExt,
        button::{Button, ButtonVariants},
        dialog::{Dialog, DialogClose, DialogEntrance, DialogFooter},
        h_flex,
        kbd::Kbd,
        menu::PopupMenuItem,
    },
    div,
    prelude::*,
};

pub(crate) fn action_cursor(enabled: bool) -> CursorStyle {
    if enabled {
        CursorStyle::PointingHand
    } else {
        CursorStyle::Arrow
    }
}

pub(crate) fn button(id: impl Into<ElementId>, enabled: bool) -> Button {
    Button::new(id)
        .disabled(!enabled)
        .cursor(action_cursor(enabled))
}

pub(crate) fn content_surface(cx: &App) -> Div {
    div().min_w_0().min_h_0().bg(cx.theme().background)
}

#[cfg(test)]
pub(crate) fn open_test_window<V: Render>(
    cx: &mut gpui_kit::TestAppContext,
    size: Option<gpui_kit::Size<gpui_kit::Pixels>>,
    build: impl FnOnce(&mut Window, &mut gpui_kit::Context<V>) -> V,
) -> (gpui_kit::AnyWindowHandle, gpui_kit::Entity<V>) {
    use gpui_kit::{Context, base::Root};

    // Test windows mount synchronously, so the builder can borrow the fixture.
    let mut content = None;
    let mount = |window: &mut Window, cx: &mut Context<Root>| {
        let view = cx.new(|cx| build(window, cx));
        content = Some(view.clone());
        Root::new(view, window, cx)
    };
    let handle = match size {
        Some(size) => cx.open_window(size, mount),
        None => cx.add_window(mount),
    };
    (handle.into(), content.expect("test window content"))
}

pub(crate) fn dialog_footer<E: IntoElement>(actions: impl IntoIterator<Item = E>) -> DialogFooter {
    // DialogClose and DialogAction fill their parent. Give each action a
    // content-sized parent so the footer can align the group at the end.
    DialogFooter::new().flex_wrap().children(
        actions
            .into_iter()
            .map(|action| div().flex_none().child(action)),
    )
}

pub(crate) fn open_dialog(
    window: &mut Window,
    cx: &mut App,
    title: impl Into<SharedString>,
    build: impl Fn(Dialog, &mut Window, &mut App) -> Dialog + 'static,
) {
    let title = title.into();
    window.open_dialog(cx, move |dialog, window, cx| {
        let close = DialogClose::new().trigger(|button| {
            button
                .small()
                .ghost()
                .icon(Glyph::Close)
                .cursor_pointer()
                .accessibility_label(crate::i18n::tr("dialog-close"))
        });
        let heading = h_flex()
            .flex_row_dir(cx)
            .gap_2()
            .child(div().flex_1().min_w_0().child(title.clone()))
            .child(div().size_6().flex_shrink_0().child(close));
        build(
            dialog
                .entrance(DialogEntrance::Fade)
                .close_button(false)
                .title(heading),
            window,
            cx,
        )
    });
}

// GPUI Kit 1.1 adds a shortcut beside any item with an action. Our custom rows
// already draw it inside the full-width cursor target, so dispatch on activation.
pub(crate) fn menu_action_handler(
    action: Box<dyn Action>,
    target: Option<FocusHandle>,
) -> impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) {
    move |_, window, cx| {
        if let Some(target) = &target {
            target.focus(window, cx);
        }
        window.dispatch_action(action.boxed_clone(), cx);
    }
}

pub(crate) fn menu_action(
    label_key: &'static str,
    action: impl Action + Clone,
    target: &FocusHandle,
    icon: Glyph,
    enabled: bool,
    destructive: bool,
) -> PopupMenuItem {
    let focus = target.clone();
    let binding = action.clone();
    let label = SharedString::from(crate::i18n::tr(label_key));
    PopupMenuItem::element(move |window, cx| {
        // Include the menu item's horizontal padding in the cursor hit area.
        h_flex()
            .id(label_key)
            .test_support()
            .aria_label(label.clone())
            .flex_row_dir(cx)
            .flex_1()
            .items_center()
            .self_stretch()
            .mx_neg_2()
            .px_2()
            .gap_1()
            .cursor(action_cursor(enabled))
            .child(
                div().id(icon.asset_name()).test_support().child(
                    Icon::new(icon)
                        .xsmall()
                        .when(destructive && enabled, |icon| {
                            icon.text_color(cx.theme().danger)
                        }),
                ),
            )
            .child(
                div()
                    .id("command-name")
                    .test_support()
                    .role(Role::Label)
                    .aria_value(label.clone())
                    .flex_1()
                    .when(destructive && enabled, |label| {
                        label.text_color(cx.theme().danger)
                    })
                    .child(label.clone()),
            )
            .children(
                Kbd::binding_for_action_in(&binding, &focus, window)
                    .or_else(|| Kbd::global_binding_for_action(&binding, window))
                    .map(|kbd| {
                        kbd.p_0()
                            .flex_nowrap()
                            .border_0()
                            .bg(gpui_kit::transparent_white())
                    }),
            )
    })
    .on_click(menu_action_handler(Box::new(action), Some(target.clone())))
    .disabled(!enabled)
}

/// Session chrome stays outside the terminal's cell grid and the virtual file list.
pub(crate) fn status_bar(cx: &App) -> Div {
    div()
        .flex()
        .items_center()
        .gap_3()
        .h_7()
        .px_3()
        .flex_shrink_0()
        .min_w_0()
        .overflow_hidden()
        .whitespace_nowrap()
        .text_xs()
        .bg(cx.theme().tokens.status_bar)
        .border_t_1()
        .border_color(cx.theme().status_bar_border)
        .text_color(cx.theme().muted_foreground)
}

pub(crate) fn show_folder_label() -> String {
    crate::i18n::tr(if cfg!(target_os = "macos") {
        "show-in-finder"
    } else {
        "show-in-folder"
    })
}

pub(crate) fn remember_password_label() -> String {
    crate::i18n::tr(if cfg!(windows) {
        "remember-windows"
    } else if cfg!(target_os = "macos") {
        "remember-keychain"
    } else {
        "connection-remember-password"
    })
}

pub(crate) fn status_dot(online: bool, cx: &App) -> Div {
    div()
        .size_2()
        .flex_none()
        .rounded_full()
        .when(online, |dot| dot.bg(cx.theme().success))
        .when(!online, |dot| {
            dot.border_1().border_color(cx.theme().muted_foreground)
        })
}

pub(crate) fn count_badge(value: usize, cx: &App) -> Div {
    div()
        .flex_none()
        .px_1p5()
        .text_xs()
        .rounded_sm()
        .border_1()
        .border_color(cx.theme().border)
        .bg(cx.theme().background)
        .text_color(cx.theme().muted_foreground)
        .child(value.to_string())
}

pub(crate) fn endpoint_status(endpoint: &str, online: bool, cx: &App) -> Div {
    let label = crate::i18n::tr(if online {
        "session-connected"
    } else {
        "session-disconnected"
    });
    div()
        .flex()
        .items_center()
        .gap_2()
        .flex_1()
        .min_w_0()
        .child(status_dot(online, cx))
        .child(
            div()
                .flex_none()
                .text_color(cx.theme().foreground)
                .child(label),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .font_family(cx.theme().mono_font_family.clone())
                .child(endpoint.to_owned()),
        )
}
