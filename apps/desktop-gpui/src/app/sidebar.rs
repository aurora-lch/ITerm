use super::*;
use crate::{icons::Glyph, saved_connections::SavedConnection};
use gpui_kit::{
    Action, CursorStyle, Div, Focusable, FontWeight, MouseButton,
    component::{
        Icon, Placement, Selectable, Sizable, button::ButtonVariants, input::Input,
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

    pub(super) fn profile_counts(&self, cx: &App) -> HashMap<uuid::Uuid, usize> {
        let mut counts = HashMap::new();
        for tab in self.groups.iter().flat_map(|group| &group.tabs) {
            if let Some(id) = tab.profile_id {
                *counts.entry(id).or_default() += usize::from(tab.view.online(cx));
            }
        }
        counts
    }

    fn profile_button(
        &self,
        profile: &SavedConnection,
        count: Option<usize>,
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
        let mut label = profile.list_title();
        if let Some(n) = count {
            label.push_str(" · ");
            label.push_str(&tr(if n > 0 {
                "session-connected"
            } else {
                "session-disconnected"
            }));
            if n > 0 {
                label.push_str(" · ");
                label.push_str(&tr_args("picker-tab-count", &[("count", &n.to_string())]));
            }
        }
        let pending = group
            .picker(group.active_pane)
            .is_some_and(|p| p.read(cx).has_selection());
        crate::ui::button(format!("quick-{id}"), online.is_some() || !pending)
            .ghost()
            .small()
            .px_2()
            .gap_2()
            .w_full()
            .h(rems(1.875))
            .when(
                group.selected() == online
                    && online.is_some()
                    && !group.showing_picker(group.active_pane),
                |b| b.bg(cx.theme().list_hover),
            )
            .accessibility_label(label.clone())
            .tooltip(label)
            .tooltip_placement(Placement::Right)
            .child(Icon::new(Glyph::for_profile(&profile.name)).size_4())
            .child(div().flex_1().min_w_0().truncate().child(name))
            .child(
                div()
                    .w_7()
                    .flex()
                    .justify_end()
                    .when_some(count, |slot, n| {
                        slot.child(crate::ui::status_dot(n > 0, cx))
                    }),
            )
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

    fn add_profile(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        crate::ui::button("sidebar-new", true)
            .small()
            .ghost()
            .icon(Glyph::Plus)
            .accessibility_label(tr("menu-new"))
            .tooltip_with_action(tr("menu-new"), &NewConnection, None)
            .on_click(cx.listener(|this, _, window, cx| this.open_connection(window, cx)))
    }

    fn quick_connections(&self, cx: &Context<Self>) -> Div {
        let theme = cx.theme();
        let counts = self.profile_counts(cx);
        let query = self.filter.read(cx).value().trim().to_lowercase();
        let (open, saved): (Vec<_>, Vec<_>) = self
            .quick_profiles
            .iter()
            .filter(|p| {
                query.is_empty()
                    || p.name.to_lowercase().contains(&query)
                    || p.address().to_lowercase().contains(&query)
            })
            .partition(|p| counts.get(&p.id).is_some_and(|n| *n > 0));
        let limit = if query.is_empty() { 6 } else { saved.len() };
        let heading = |key| {
            div()
                .px_2()
                .mt_2()
                .mb_1()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(tr(key))
        };
        div()
            .flex()
            .flex_col()
            .mt_4()
            .gap_1()
            .flex_1()
            .min_h_0()
            .child(
                div()
                    .flex()
                    .items_center()
                    .pl_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.muted_foreground)
                            .child(tr("sidebar-connections")),
                    )
                    .child(self.add_profile(cx)),
            )
            .child(
                Input::new(&self.filter)
                    .id("sidebar-filter")
                    .small()
                    .aria_label(tr("sidebar-filter"))
                    .prefix(Icon::new(Glyph::Search).small())
                    .cleanable(true)
                    .when(query.is_empty(), |input| {
                        input.suffix(div().text_xs().text_color(theme.muted_foreground).child(
                            if cx.platform_info().os == OperatingSystem::Mac {
                                "⌘K"
                            } else {
                                "Ctrl ⇧K"
                            },
                        ))
                    }),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scrollbar()
                    .when(!open.is_empty(), |list| list.child(heading("sidebar-open")))
                    .children(
                        open.iter()
                            .map(|p| self.profile_button(p, counts.get(&p.id).copied(), cx)),
                    )
                    .when(!saved.is_empty(), |list| {
                        list.child(heading("sidebar-saved"))
                    })
                    .children(
                        saved
                            .iter()
                            .take(limit)
                            .map(|p| self.profile_button(p, counts.get(&p.id).copied(), cx)),
                    )
                    .when(
                        open.is_empty() && saved.is_empty() && !query.is_empty(),
                        |list| list.child(heading("picker-no-matches")),
                    )
                    .child(
                        crate::ui::button("all-connections", true)
                            .ghost()
                            .small()
                            .h(rems(1.875))
                            .w_full()
                            .px_2()
                            .gap_2()
                            .text_color(theme.muted_foreground)
                            .accessibility_label(tr("sidebar-all"))
                            .child(div().w_4())
                            .child(div().min_w_0().flex_1().truncate().child(tr("sidebar-all")))
                            .child(
                                div()
                                    .w_7()
                                    .text_right()
                                    .text_xs()
                                    .child(self.quick_profiles.len().to_string()),
                            )
                            .on_click(
                                cx.listener(|this, _, window, cx| this.browse(None, window, cx)),
                            ),
                    ),
            )
    }

    pub(super) fn focus_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if Self::wide(window) {
            self.sidebar_collapsed = false;
        } else {
            self.sidebar_open = true;
        }
        self.filter.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    pub(super) fn sidebar(&self, window: &Window, cx: &Context<Self>) -> Div {
        let expanded = self.expanded(window);
        let mac = cx.platform_info().os == OperatingSystem::Mac;
        let width = self.sidebar_width;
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
                .child(Icon::new(icon).size_4())
                .w_full()
                .min_w_0()
                .h(rems(1.875))
                .when(expanded, |button| {
                    button
                        .child(div().flex_1().min_w_0().truncate().child(label.clone()))
                        .child(
                            div()
                                .w_7()
                                .flex()
                                .justify_end()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .when(count, |slot| {
                                    slot.child(crate::ui::count_badge(running, cx))
                                })
                                .when(!count, |slot| slot.child(shortcut.to_owned())),
                        )
                })
                .when(!expanded && count, |button| {
                    button.relative().child(
                        div()
                            .absolute()
                            .top_0()
                            .right_0()
                            .child(crate::ui::count_badge(running, cx)),
                    )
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
                    desktop.transfer_source = None;
                    desktop.show_section(area, transfers, window, cx)
                }))
        };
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
                        .h_10()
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
                    .py_1p5()
                    .gap_0p5()
                    .px_2()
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
                    .when(expanded, |body| body.child(self.quick_connections(cx)))
                    .when(!expanded, |body| {
                        body.child(div().h_px().my_2().bg(theme.sidebar_border))
                            .child(div().flex().justify_center().child(self.add_profile(cx)))
                            .child(div().flex_1())
                    })
                    .child(div().h_px().my_1().bg(theme.sidebar_border))
                    .child(nav(
                        "settings-view",
                        tr("settings-title"),
                        Glyph::Settings,
                        None,
                        false,
                        &ShowSettings,
                        if mac { "⌘," } else { "Ctrl ," },
                    )),
            )
            .when(expanded && Self::wide(window), |rail| {
                rail.relative().child(
                    div()
                        .id("sidebar-resize")
                        .absolute()
                        .right_0()
                        .w_1()
                        .h_full()
                        .cursor(CursorStyle::ResizeLeftRight)
                        .hover(|line| line.bg(theme.ring.opacity(0.4)))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.resizing_sidebar = true;
                                cx.stop_propagation();
                                cx.notify();
                            }),
                        ),
                )
            })
    }
}
