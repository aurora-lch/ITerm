mod context_popup;
mod destructive_prompt;
pub(crate) use context_popup::{ContextPopup, menu_long_press};
pub(crate) use destructive_prompt::confirm_destructive;

use gpui_kit::{
    Action, App, CursorStyle, Div, ElementId, FocusHandle, Role, SharedString, TestSupportExt,
    Window,
    assets::IconName,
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
    div()
        .min_w_0()
        .min_h_0()
        .rounded(cx.theme().radius_lg)
        .bg(cx.theme().background)
        .border_1()
        .border_color(cx.theme().border)
        .shadow_sm()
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
                .icon(IconName::Close)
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

pub(crate) fn menu_action(
    label_key: &'static str,
    action: impl Action + Clone,
    target: &FocusHandle,
    icon: IconName,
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
                Icon::new(icon)
                    .xsmall()
                    .when(destructive && enabled, |icon| {
                        icon.text_color(cx.theme().danger)
                    }),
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
    .action(Box::new(action))
    .disabled(!enabled)
}
