use super::*;
use gpui_kit::{
    Action, Div, FontWeight,
    assets::IconName,
    component::{Icon, Placement, Selectable, Sizable, button::ButtonVariants},
    rems,
};

impl Desktop {
    pub(super) fn sidebar(&self, window: &Window, cx: &Context<Self>) -> Div {
        let expanded = window.viewport_size().width / window.rem_size() >= 50.;
        let theme = cx.theme();
        let nav =
            |id: &'static str, label: String, icon: Icon, area, transfers, action: &dyn Action| {
                let selected = self.area == area && self.showing_transfers == transfers;
                crate::ui::button(id, true)
                    .ghost()
                    .icon(icon)
                    .w_full()
                    .h_9()
                    .when(expanded, |button| {
                        button.child(div().flex_1().min_w_0().truncate().child(label.clone()))
                    })
                    .selected(selected)
                    .toggled(selected)
                    .when(selected, |button| {
                        button
                            .bg(theme.tokens.sidebar_accent)
                            .text_color(theme.sidebar_accent_foreground)
                            .border_1()
                            .border_color(theme.sidebar_border)
                            .shadow_sm()
                    })
                    .accessibility_label(label.clone())
                    .tooltip_with_action(label, action, Some("SshWorkspace"))
                    .tooltip_placement(Placement::Right)
                    .on_click(cx.listener(move |desktop, _, window, cx| {
                        desktop.show_section(area, transfers, window, cx)
                    }))
            };
        let brand = div()
            .flex()
            .items_center()
            .gap_2()
            .h_10()
            .mb_2()
            .map(|row| {
                if expanded {
                    row.px_2()
                } else {
                    row.justify_center()
                }
            })
            .child(
                div()
                    .size_7()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(theme.radius)
                    .bg(theme.tokens.sidebar_primary)
                    .text_color(theme.sidebar_primary_foreground)
                    .border_1()
                    .border_color(theme.sidebar_border)
                    .shadow_sm()
                    .child(Icon::new(IconName::SquareTerminal).small()),
            )
            .when(expanded, |row| {
                row.child(div().font_weight(FontWeight::SEMIBOLD).child("ITerm"))
            });
        div()
            .w(rems(if expanded { 11.5 } else { 3.5 }))
            .h_full()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .px_2()
            .py_3()
            .gap_1()
            .text_color(theme.sidebar_foreground)
            .child(brand)
            .child(nav(
                "ssh-view",
                tr("sidebar-terminal"),
                Icon::default().data(include_bytes!("../../assets/icons/ssh.svg")),
                Some(Area::Terminal),
                false,
                &ShowTerminal,
            ))
            .child(nav(
                "remote-files",
                tr("sidebar-files"),
                Icon::default().data(include_bytes!("../../assets/icons/sftp.svg")),
                Some(Area::Files),
                false,
                &ShowFiles,
            ))
            .child(nav(
                "transfer-tasks",
                tr("sidebar-transfers"),
                Icon::new(IconName::ArrowUpDown),
                Some(Area::Files),
                true,
                &ShowTransfers,
            ))
            .child(div().flex_1())
            .child(div().h_px().mx_2().mb_1().bg(theme.sidebar_border))
            .child(nav(
                "settings-view",
                tr("settings-title"),
                Icon::new(IconName::Settings),
                None,
                false,
                &ShowSettings,
            ))
    }
}
