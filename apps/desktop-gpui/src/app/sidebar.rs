use super::*;
use crate::{
    icons::{self, Glyph},
    saved_connections::SavedConnection,
};
use gpui_kit::{
    Action, Div, FontWeight,
    component::{
        Placement, Selectable, Sizable, ThemeMode, button::ButtonVariants,
        scroll::ScrollableElement,
    },
    rems,
};

impl Desktop {
    pub(super) fn wide(window: &Window) -> bool {
        window.viewport_size().width / window.rem_size() >= 54.
    }

    pub(super) fn expanded(&self, window: &Window) -> bool {
        if Self::wide(window) {
            !self.sidebar_collapsed
        } else {
            self.sidebar_open
        }
    }

    pub(super) fn sidebar_toggle(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        crate::ui::button("toggle-sidebar", true)
            .small()
            .ghost()
            .icon(Glyph::Sidebar)
            .accessibility_label(tr("sidebar-toggle"))
            .tooltip(tr("sidebar-toggle"))
            .on_click(cx.listener(|this, _, window, cx| {
                if Self::wide(window) {
                    this.sidebar_collapsed = !this.sidebar_collapsed;
                } else {
                    this.sidebar_open = !this.sidebar_open;
                }
                cx.notify();
            }))
    }

    // Reuse the pane's picker so a quick connection follows the same credential
    // and host-key checks as opening the profile from the searchable list.
    fn browse(&mut self, id: Option<uuid::Uuid>, window: &mut Window, cx: &mut Context<Self>) {
        self.sidebar_open = false;
        self.cancel_drag(window, cx);
        let area = self.area.unwrap_or(Area::Terminal);
        self.area = Some(area);
        self.showing_transfers = false;
        self.open_picker(area, window, cx);
        let group = &self.groups[area as usize];
        if let Some(id) = id
            && let Some(picker) = group.picker(group.active_pane)
        {
            picker.update(cx, |picker, cx| picker.choose_id(id, window, cx));
        }
    }

    fn profile_button(
        &self,
        profile: &SavedConnection,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let id = profile.id;
        let area = self.area.unwrap_or(Area::Terminal);
        let group = &self.groups[area as usize];
        let online = group
            .tabs
            .iter()
            .find(|tab| tab.profile_id == Some(id) && tab.view.online(cx))
            .map(|tab| tab.id);
        let name = if profile.name.trim().is_empty() {
            profile.address()
        } else {
            profile.name.clone()
        };
        let label = if online.is_some() {
            format!("{} · {}", profile.list_title(), tr("session-connected"))
        } else {
            profile.list_title()
        };
        let pending = group
            .picker(group.active_pane)
            .is_some_and(|p| p.read(cx).has_selection());
        crate::ui::button(format!("quick-{id}"), online.is_some() || !pending)
            .ghost()
            .small()
            .w_full()
            .h_9()
            .icon(Glyph::for_profile(&profile.name))
            .accessibility_label(label.clone())
            .tooltip(label)
            .tooltip_placement(Placement::Right)
            .child(div().flex_1().min_w_0().truncate().child(name))
            .when(online.is_some(), |b| {
                b.child(div().size_1p5().rounded_full().bg(cx.theme().success))
            })
            .on_click(cx.listener(move |this, _, window, cx| {
                if let Some(tab) = online {
                    this.sidebar_open = false;
                    this.cancel_drag(window, cx);
                    this.area = Some(area);
                    this.showing_transfers = false;
                    this.activate_tab(area, tab, window, cx);
                } else {
                    this.browse(Some(id), window, cx);
                }
            }))
    }

    fn quick_connections(&self, cx: &Context<Self>) -> Div {
        let theme = cx.theme();
        div()
            .flex()
            .flex_col()
            .mt_3()
            .pt_2()
            .border_t_1()
            .border_color(theme.sidebar_border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .pl_2()
                    .mb_1()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(tr("picker-title")),
                    )
                    .child(
                        crate::ui::button("search-connections", true)
                            .ghost()
                            .small()
                            .icon(Glyph::Search)
                            .accessibility_label(tr("picker-search"))
                            .tooltip(tr("picker-search"))
                            .on_click(
                                cx.listener(|this, _, window, cx| this.browse(None, window, cx)),
                            ),
                    ),
            )
            .children(
                self.quick_profiles
                    .iter()
                    .map(|profile| self.profile_button(profile, cx)),
            )
            .child(
                crate::ui::button("all-connections", true)
                    .ghost()
                    .small()
                    .h_9()
                    .w_full()
                    .icon(Glyph::ChevronRight)
                    .text_color(theme.muted_foreground)
                    .accessibility_label(tr("sidebar-all"))
                    .child(div().min_w_0().flex_1().truncate().child(tr("sidebar-all")))
                    .on_click(cx.listener(|this, _, window, cx| this.browse(None, window, cx))),
            )
    }

    pub(super) fn sidebar(&self, window: &Window, cx: &Context<Self>) -> Div {
        let expanded = self.expanded(window);
        let mac = cx.platform_info().os == OperatingSystem::Mac;
        // The Alt shortcuts are wider than the single Command symbol.
        let width = (window.viewport_size().width / window.rem_size() * 0.155)
            .clamp(if mac { 11.5 } else { 12.5 }, 14.);
        let theme = cx.theme();
        let running: usize = self.groups[Area::Files as usize]
            .tabs
            .iter()
            .map(|tab| match &tab.view {
                TabView::Files(panel) => panel.read(cx).active_transfers(),
                _ => 0,
            })
            .sum();
        let nav = |id: &'static str,
                   label: String,
                   icon: Glyph,
                   area,
                   transfers,
                   action: &dyn Action,
                   shortcut: &str| {
            let selected = self.area == area && self.showing_transfers == transfers;
            let count = transfers && running > 0;
            crate::ui::button(id, true)
                .ghost()
                .small()
                .px_2()
                .gap_1p5()
                .icon(icon)
                .w_full()
                .min_w_0()
                .h_10()
                .when(expanded, |button| {
                    button
                        .child(div().flex_1().min_w_0().truncate().child(label.clone()))
                        .when(count, |b| {
                            b.child(
                                div()
                                    .px_1p5()
                                    .rounded(theme.radius)
                                    .text_xs()
                                    .bg(theme.accent)
                                    .text_color(theme.accent_foreground)
                                    .child(running.to_string()),
                            )
                        })
                        .when(!count && !shortcut.is_empty(), |b| {
                            b.child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(shortcut.to_owned()),
                            )
                        })
                })
                .selected(selected)
                .toggled(selected)
                .when(selected, |button| {
                    button
                        .bg(theme.tokens.sidebar_accent)
                        .text_color(theme.sidebar_accent_foreground)
                        .font_weight(FontWeight::SEMIBOLD)
                })
                .accessibility_label(label.clone())
                .tooltip_with_action(label, action, Some("SshWorkspace"))
                .tooltip_placement(Placement::Right)
                .on_click(cx.listener(move |desktop, _, window, cx| {
                    desktop.show_section(area, transfers, window, cx)
                }))
        };
        let (mode, icon) = if theme.mode == ThemeMode::Light {
            (ThemePreference::Dark, Glyph::Moon)
        } else {
            (ThemePreference::Light, Glyph::Sun)
        };
        let toggle_theme = crate::ui::button("toggle-theme", true)
            .ghost()
            .icon(icon)
            .accessibility_label(tr(mode.label_key()))
            .tooltip(tr(mode.label_key()))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.settings
                    .update(cx, |settings, cx| settings.choose_theme(mode, window, cx));
                cx.notify();
            }));
        let brand = div()
            .h_12()
            .mb_2()
            .flex()
            .items_center()
            .gap_2()
            .map(|brand| {
                if expanded {
                    brand.px_2()
                } else {
                    brand.justify_center()
                }
            })
            .child(icons::logo().size_9())
            .when(expanded, |row| {
                row.child(
                    div()
                        .text_xl()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.foreground)
                        .child("ITerm"),
                )
            });
        div()
            .w(rems(if expanded { width } else { 3.5 }))
            .h_full()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .bg(theme.tokens.sidebar)
            .border_r_1()
            .border_color(theme.sidebar_border)
            .text_sm()
            .text_color(theme.sidebar_foreground)
            .when(mac && expanded, |rail| {
                rail.child(
                    TitleBar::new()
                        .h_12()
                        .border_0()
                        .bg(theme.tokens.sidebar)
                        .child(
                            div()
                                .flex_1()
                                .flex()
                                .justify_end()
                                .pr_2()
                                .child(self.sidebar_toggle(cx)),
                        ),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .py_3()
                    .gap_1()
                    .map(|rail| if expanded { rail.px_3() } else { rail.px_2() })
                    .child(brand)
                    .child(nav(
                        "ssh-view",
                        tr("sidebar-terminal"),
                        Glyph::Terminal,
                        Some(Area::Terminal),
                        false,
                        &ShowTerminal,
                        if mac { "⌘1" } else { "Alt T" },
                    ))
                    .child(nav(
                        "remote-files",
                        tr("sidebar-files"),
                        Glyph::Sftp,
                        Some(Area::Files),
                        false,
                        &ShowFiles,
                        if mac { "⌘2" } else { "Alt F" },
                    ))
                    .child(nav(
                        "transfer-tasks",
                        tr("sidebar-transfers"),
                        Glyph::Transfer,
                        Some(Area::Files),
                        true,
                        &ShowTransfers,
                        if mac { "⌘3" } else { "Alt J" },
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scrollbar()
                            .when(expanded, |space| space.child(self.quick_connections(cx))),
                    )
                    .child(
                        crate::ui::button("sidebar-new", true)
                            .small()
                            .px_2()
                            .w_full()
                            .h_9()
                            .icon(Glyph::Plus)
                            .accessibility_label(tr("menu-new"))
                            .tooltip_with_action(tr("menu-new"), &NewConnection, None)
                            .when(expanded, |b| {
                                b.child(
                                    div()
                                        .min_w_0()
                                        .flex_1()
                                        .truncate()
                                        .child(tr("connection-new")),
                                )
                            })
                            .on_click(
                                cx.listener(|this, _, window, cx| this.open_connection(window, cx)),
                            ),
                    )
                    .child(div().h_px().my_2().bg(theme.sidebar_border))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .when(!expanded, |row| row.flex_col())
                            .child(
                                div()
                                    .min_w_0()
                                    .map(|slot| {
                                        if expanded {
                                            slot.flex_1()
                                        } else {
                                            slot.w_full()
                                        }
                                    })
                                    .child(nav(
                                        "settings-view",
                                        tr("settings-title"),
                                        Glyph::Settings,
                                        None,
                                        false,
                                        &ShowSettings,
                                        if mac { "⌘," } else { "" },
                                    )),
                            )
                            .child(toggle_theme),
                    ),
            )
    }
}
