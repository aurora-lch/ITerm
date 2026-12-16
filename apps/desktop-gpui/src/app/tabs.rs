use super::*;
use crate::icons::Glyph;
use crate::ui::confirm_destructive;
use gpui_kit::{
    AnyElement, Focusable, KeyDownEvent, TestSupportExt,
    component::{
        Icon, Placement, Sizable,
        button::ButtonVariants,
        menu::{DropdownMenu, PopupMenuItem},
        tab::{Tab, TabBar},
    },
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Area {
    Terminal,
    Files,
}

pub(super) enum TabView {
    Terminal(Entity<TerminalView>),
    Files(Entity<FilesWindow>),
}

impl TabView {
    pub(super) fn endpoint<'a>(&self, cx: &'a App) -> Option<&'a str> {
        match self {
            Self::Terminal(view) => view.read(cx).endpoint(),
            Self::Files(view) => Some(view.read(cx).endpoint()),
        }
    }

    pub(super) fn online(&self, cx: &App) -> bool {
        match self {
            Self::Terminal(view) => view.read(cx).is_connected(),
            Self::Files(view) => view.read(cx).connected(),
        }
    }

    pub(super) fn element(&self, cx: &App) -> AnyElement {
        match self {
            Self::Terminal(view) => {
                let terminal = view.read(cx);
                let grid = terminal.grid_size();
                let canvas = crate::terminal_palette::TerminalPalette::active(cx).background;
                div()
                    .flex()
                    .flex_col()
                    .size_full()
                    .bg(gpui_kit::rgb(canvas))
                    .child(
                        div().flex_1().min_h_0().pl_4().pt_3().pb_2().child(
                            view.clone()
                                .cached(gpui_kit::StyleRefinement::default().size_full()),
                        ),
                    )
                    .map(|pane| {
                        pane.child(
                            crate::ui::status_bar(cx)
                                .id("terminal-status")
                                .test_support()
                                .child(if let Some(endpoint) = terminal.endpoint() {
                                    crate::ui::endpoint_status(
                                        endpoint,
                                        terminal.is_connected(),
                                        cx,
                                    )
                                } else {
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .min_w_0()
                                        .flex_1()
                                        .truncate()
                                        .text_color(cx.theme().foreground)
                                        .child(Icon::new(Glyph::Desktop).small())
                                        .child(tr("local-terminal-title"))
                                })
                                .child("UTF-8")
                                .child(
                                    div()
                                        .pl_3()
                                        .border_l_1()
                                        .border_color(cx.theme().border)
                                        .font_family(cx.theme().mono_font_family.clone())
                                        .child(format!("{} × {}", grid.columns, grid.rows)),
                                ),
                        )
                    })
                    .into_any_element()
            }
            Self::Files(view) => view.clone().into_any_element(),
        }
    }

    fn operation(&self, cx: &App) -> Option<String> {
        match self {
            Self::Files(view) => view.read(cx).busy_operation(),
            Self::Terminal(_) => None,
        }
    }
}

pub(super) struct SessionTab {
    pub(super) target: Option<SavedConnection>,
    pub(super) id: u64,
    pub(super) profile_id: Option<uuid::Uuid>,
    pub(super) name: String,
    pub(super) view: TabView,
    pub(super) _subscription: Subscription,
}

pub(super) struct PickerTab {
    pub(super) _profiles: Subscription,
    pub(super) view: Entity<ConnectionPicker>,
    pub(super) _subscription: Subscription,
    pub(super) visible: bool,
}

#[derive(Default)]
pub(super) struct Group {
    pub(super) maximized: bool,
    pub(super) tabs: Vec<SessionTab>,
    pub(super) split: SplitLayout,
    pub(super) active_pane: u64,
    pub(super) pickers: HashMap<u64, PickerTab>,
}

impl Group {
    pub(super) fn picker(&self, pane: u64) -> Option<&Entity<ConnectionPicker>> {
        self.pickers.get(&pane).map(|slot| &slot.view)
    }

    pub(super) fn showing_picker(&self, pane: u64) -> bool {
        self.pickers.get(&pane).is_some_and(|slot| slot.visible)
    }

    pub(super) fn selected(&self) -> Option<u64> {
        self.split.active(self.active_pane)
    }

    fn active(&self) -> Option<&SessionTab> {
        if self.showing_picker(self.active_pane) {
            return None;
        }
        let selected = self.selected()?;
        self.tabs.iter().find(|tab| tab.id == selected)
    }

    pub(super) fn unique_name(&self, base: String) -> String {
        let mut name = base.clone();
        let mut suffix = 2;
        while self.tabs.iter().any(|tab| tab.name == name) {
            name = format!("{base} ({suffix})");
            suffix += 1;
        }
        name
    }
}

impl Desktop {
    pub(super) fn cancel_drag(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.area
            .is_some_and(|area| self.groups[area as usize].split.cancel_drag(window, cx))
    }

    fn prune_pickers(&mut self, area: Area) {
        let group = &mut self.groups[area as usize];
        group.pickers.retain(|pane, _| group.split.has_pane(*pane));
        self.pending.retain(|_, pending| match pending.origin {
            Origin::Picker(origin, pane) if origin == area => group.split.has_pane(pane),
            _ => true,
        });
    }

    pub(super) fn remember_pane(
        &mut self,
        area: Area,
        pane: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let group = &mut self.groups[area as usize];
        if group.active_pane != pane {
            group.active_pane = pane;
            self.update_title(window, cx);
            cx.notify();
        }
    }

    pub(super) fn activate_tab(
        &mut self,
        area: Area,
        id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let group = &mut self.groups[area as usize];
        let Some(pane) = group.split.pane_for(id) else {
            return;
        };
        if group.active_pane != pane {
            group.maximized = false;
        }
        group.split.select(id);
        group.active_pane = pane;
        if let Some(slot) = group.pickers.get_mut(&pane) {
            slot.visible = false;
        }
        self.prune_pickers(area);
        self.focus_active(window, cx);
        self.update_title(window, cx);
        cx.notify();
    }

    pub(super) fn show(&mut self, area: Option<Area>, window: &mut Window, cx: &mut Context<Self>) {
        self.show_section(area, false, window, cx);
    }

    pub(super) fn show_section(
        &mut self,
        area: Option<Area>,
        transfers: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cancel_drag(window, cx);
        self.sidebar_open = false;
        self.showing_transfers = transfers;
        self.area = area;
        if let Some(area) = area.filter(|_| !transfers) {
            let group = &self.groups[area as usize];
            let pane = group.active_pane;
            if group.tabs.is_empty() && group.picker(pane).is_none() {
                self.open_picker(area, window, cx);
            } else if group.showing_picker(pane)
                && let Some(picker) = group.picker(pane)
                && !picker.read(cx).busy
            {
                picker.update(cx, |picker, cx| picker.refresh(window, cx));
            }
        }
        self.focus_active(window, cx);
        self.update_title(window, cx);
        cx.notify();
    }

    pub(super) fn sync_transfer_views(&self, cx: &mut Context<Self>) {
        let group = &self.groups[Area::Files as usize];
        for tab in &group.tabs {
            if let TabView::Files(panel) = &tab.view {
                panel.update(cx, |panel, cx| {
                    panel.set_tasks_visible(self.showing_transfers, cx)
                });
            }
        }
    }

    pub(super) fn focus_active(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_transfer_views(cx);
        if self.form.is_some() {
            return;
        }
        if self.showing_transfers {
            self.transfers_focus.focus(window, cx);
            return;
        }
        let Some(area) = self.area else {
            cx.focus_view(&self.settings, window);
            return;
        };
        let group = &self.groups[area as usize];
        let pane = group.active_pane;
        if let Some(tab) = group.active() {
            match &tab.view {
                TabView::Terminal(view) => cx.focus_view(view, window),
                TabView::Files(view) => cx.focus_view(view, window),
            }
        } else if let Some(picker) = group.picker(pane) {
            picker.update(cx, |picker, cx| picker.focus(window, cx));
        }
    }

    fn window_title(&self, cx: &App) -> String {
        if self.showing_transfers {
            return tr_args(
                "terminal-window-title",
                &[("title", &tr("sidebar-transfers"))],
            );
        }
        if self.area.is_none() {
            return tr_args("terminal-window-title", &[("title", &tr("settings-title"))]);
        }
        let title = self
            .area
            .and_then(|area| self.groups[area as usize].active())
            .map(|tab| match &tab.view {
                TabView::Terminal(term) => term.read(cx).shell_title().unwrap_or(&tab.name),
                TabView::Files(_) => &tab.name,
            })
            .map(str::to_owned)
            .unwrap_or_else(|| tr("tab-new"));
        tr_args("terminal-window-title", &[("title", &title)])
    }

    pub(super) fn update_title(&self, window: &mut Window, cx: &App) {
        window.set_window_title(&self.window_title(cx));
    }

    pub(super) fn remove(
        &mut self,
        area: Area,
        id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let group = &mut self.groups[area as usize];
        let Some(index) = group.tabs.iter().position(|tab| tab.id == id) else {
            return;
        };
        let removing_active = group.selected() == Some(id);
        let removed = group.tabs.remove(index);
        if let TabView::Files(files) = removed.view {
            files.update(cx, |files, _| files.cancel_pending());
        }
        group.split.end_resize(cx);
        let neighbour = group.split.remove(id);
        if !group.split.has_pane(group.active_pane) {
            group.active_pane = neighbour
                .and_then(|id| group.split.pane_for(id))
                .unwrap_or_else(|| group.split.first_pane());
        }
        if !group.split.is_split() {
            group.maximized = false;
        }
        self.prune_pickers(area);
        if self.groups[area as usize].tabs.is_empty() {
            self.open_picker(area, window, cx);
        } else if removing_active && self.area == Some(area) {
            self.focus_active(window, cx);
        }
        self.update_title(window, cx);
        cx.notify();
    }

    pub(super) fn request_tab_close(
        &mut self,
        area: Area,
        id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.groups[area as usize]
            .tabs
            .iter()
            .find(|tab| tab.id == id)
        else {
            return;
        };
        if !tab.view.online(cx) {
            self.remove(area, id, window, cx);
            return;
        }
        if self.confirming_tab.is_some() || self.confirming_window {
            return;
        }
        let busy = tab.view.operation(cx);
        let detail = busy
            .as_deref()
            .map(|operation| tr_args("tab-close-operation", &[("operation", operation)]));
        let close = if busy.is_some() {
            "tab-stop-close"
        } else {
            "tab-close"
        };
        let answer = confirm_destructive(
            window,
            &tr_args("tab-confirm-close", &[("name", &tab.name)]),
            detail.as_deref(),
            tr("tab-keep"),
            tr(close),
            cx,
        );
        self.confirming_tab = Some(id);
        cx.spawn_in(window, async move |desktop, cx| {
            let close = answer.await;
            let _ = cx.update(|window, cx| {
                desktop.update(cx, |desktop, cx| {
                    desktop.confirming_tab = None;
                    if close {
                        desktop.remove(area, id, window, cx);
                    }
                })
            });
        })
        .detach();
    }

    pub(super) fn can_close_window(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.confirming_window || self.confirming_tab.is_some() {
            return false;
        }
        let busy: Vec<_> = self.groups[Area::Files as usize]
            .tabs
            .iter()
            .filter_map(|tab| {
                tab.view
                    .operation(cx)
                    .map(|operation| format!("{} — {operation}", tab.name))
            })
            .collect();
        if busy.is_empty() {
            return true;
        }
        let answer = confirm_destructive(
            window,
            &tr("window-stop-operations"),
            Some(&busy.join("\n")),
            tr("connection-cancel"),
            tr("tab-stop-close"),
            cx,
        );
        self.confirming_window = true;
        cx.spawn_in(window, async move |desktop, cx| {
            let close = answer.await;
            let _ = cx.update(|window, cx| {
                desktop.update(cx, |desktop, cx| {
                    desktop.confirming_window = false;
                    if close {
                        for tab in &desktop.groups[Area::Files as usize].tabs {
                            if let TabView::Files(view) = &tab.view {
                                view.update(cx, |view, _| view.cancel_pending());
                            }
                        }
                        window.remove_window();
                    }
                })
            });
        })
        .detach();
        false
    }

    pub(super) fn render_tab_group<'a>(
        &self,
        area: Area,
        pane: u64,
        sessions: impl Iterator<Item = &'a SessionTab>,
        content: Option<AnyElement>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let group = &self.groups[area as usize];
        let active = group.split.active(pane);
        let primary = cx.theme().primary;
        let focused_tab = |tab: Tab| {
            tab.shadow(vec![gpui_kit::BoxShadow {
                color: primary,
                offset: gpui_kit::point(gpui_kit::px(0.), gpui_kit::px(2.)),
                blur_radius: gpui_kit::px(0.),
                spread_radius: gpui_kit::px(0.),
                inset: true,
            }])
            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
        };
        let mut bar = TabBar::new(("session-tabs", pane as usize))
            .rounded_none()
            .h_10()
            .px_0()
            .w_full()
            .bg(cx.theme().tokens.tab_bar)
            .border_b_1()
            .border_color(cx.theme().border)
            .max_width(cx.theme().font_size * 15.);
        let mut targets = Vec::new();
        for tab in sessions {
            let id = tab.id;
            let online = tab.view.online(cx);
            let starting =
                matches!(&tab.view, TabView::Terminal(view) if view.read(cx).is_starting());
            let label = if online || starting {
                tab.name.clone()
            } else {
                tr_args("tab-disconnected", &[("name", &tab.name)])
            };
            let close = crate::ui::button(("close-session", id as usize), true)
                .xsmall()
                .ghost()
                .icon(Glyph::Close)
                .accessibility_label(tr_args("tab-confirm-close", &[("name", &tab.name)]))
                .on_click(cx.listener(move |desktop, _, window, cx| {
                    cx.stop_propagation();
                    desktop.request_tab_close(area, id, window, cx);
                }));
            targets.push(Some(id));
            let local = tab.view.endpoint(cx).is_none();
            let selected = active == Some(id) && !group.showing_picker(pane);
            bar = bar.child(
                Tab::new()
                    .h_10()
                    .rounded_none()
                    .when(selected, |tab| tab.bg(cx.theme().background))
                    .when(selected && group.active_pane == pane, focused_tab)
                    .label(tab.name.clone())
                    .aria_label(label)
                    .prefix(
                        div()
                            .size_4()
                            .flex()
                            .items_center()
                            .justify_center()
                            .when(local, |slot| slot.child(Icon::new(Glyph::Desktop).small()))
                            .when(!local, |slot| slot.child(crate::ui::status_dot(online, cx))),
                    )
                    .suffix(close)
                    .map(|element| match &tab.view {
                        TabView::Files(panel) => {
                            FilesWindow::upload_drop_target(element, panel.downgrade())
                        }
                        TabView::Terminal(_) => element,
                    })
                    .map(|tab_element| {
                        let tab_element =
                            super::split::drop_on_tab(tab_element, area, pane, id, cx);
                        super::split::draggable_tab(tab_element, area, id, &tab.name, cx)
                    }),
            );
        }
        if group.picker(pane).is_some() {
            targets.push(None);
            bar = bar.child(
                Tab::new()
                    .h_10()
                    .rounded_none()
                    .when(group.showing_picker(pane), |tab| {
                        tab.bg(cx.theme().background)
                    })
                    .when(
                        group.showing_picker(pane) && group.active_pane == pane,
                        focused_tab,
                    )
                    .prefix(Icon::new(Glyph::Plus).small())
                    .label(tr("tab-new"))
                    .when(active.is_some(), |tab| {
                        tab.suffix(
                            crate::ui::button(("close-picker", pane as usize), true)
                                .ghost()
                                .xsmall()
                                .icon(Glyph::Close)
                                .accessibility_label(tr("tab-close"))
                                .on_click(cx.listener(move |desktop, _, window, cx| {
                                    cx.stop_propagation();
                                    desktop.cancel(Origin::Picker(area, pane), window, cx);
                                })),
                        )
                    }),
            );
        }
        let mut tools = div().flex().items_center().flex_shrink_0();
        if !group.showing_picker(pane)
            && let Some(id) = active
        {
            let session = group.tabs.iter().find(|t| t.id == id);
            if let Some(SessionTab {
                view: TabView::Terminal(term),
                ..
            }) = session
                && term.read(cx).endpoint().is_some()
                && term.read(cx).is_connected()
            {
                let focus = term.focus_handle(cx);
                tools = tools.child(
                    crate::ui::button("tab-open-sftp", true)
                        .small()
                        .ghost()
                        .icon(Glyph::Sftp)
                        .when(!group.split.is_split() || group.maximized, |b| {
                            b.label(tr("tab-open-sftp"))
                        })
                        .accessibility_label(tr("terminal-open-files-here"))
                        .tooltip(tr("terminal-open-files-here"))
                        .on_click(move |_, window, cx| {
                            focus.dispatch_action(&crate::terminal_view::OpenFilesHere, window, cx)
                        }),
                );
            }
        }
        let owner = cx.weak_entity();
        let split_available = !group.showing_picker(pane) && targets.iter().flatten().count() > 1;
        let split = crate::ui::button("split-menu", split_available)
            .small()
            .ghost()
            .icon(Glyph::Split)
            .child(Icon::new(Glyph::ChevronDown).xsmall())
            .accessibility_label(tr("pane-split"))
            .tooltip(tr("pane-split"));
        tools = if let Some(id) = active.filter(|_| split_available) {
            tools.child(split.dropdown_menu(move |mut menu, _, _| {
                for (key, icon, edge) in [
                    ("split-right", Glyph::Split, Placement::Right),
                    ("split-bottom", Glyph::Stack, Placement::Bottom),
                ] {
                    let owner = owner.clone();
                    menu = menu.item(PopupMenuItem::new(tr(key)).icon(icon).on_click(
                        move |_, window, cx| {
                            let _ = owner.update(cx, |desktop, cx| {
                                let group = &mut desktop.groups[area as usize];
                                group.split.end_resize(cx);
                                if group.split.place(id, pane, edge, cx) {
                                    group.maximized = false;
                                    desktop.activate_tab(area, id, window, cx);
                                }
                            });
                        },
                    ));
                }
                menu
            }))
        } else {
            tools.child(split)
        };
        if group.split.is_split() {
            let label = tr(if group.maximized {
                "pane-restore"
            } else {
                "pane-expand"
            });
            tools = tools.child(
                crate::ui::button("pane-expand", true)
                    .ghost()
                    .small()
                    .icon(if group.maximized {
                        Glyph::Split
                    } else {
                        Glyph::Expand
                    })
                    .accessibility_label(label.clone())
                    .tooltip(label)
                    .on_click(cx.listener(move |desktop, _, window, cx| {
                        let group = &mut desktop.groups[area as usize];
                        group.split.end_resize(cx);
                        group.active_pane = pane;
                        group.maximized = !group.maximized;
                        desktop.focus_active(window, cx);
                        desktop.update_title(window, cx);
                        cx.notify();
                    })),
            );
        }
        let selected = targets
            .iter()
            .position(|id| {
                *id == if group.showing_picker(pane) {
                    None
                } else {
                    active
                }
            })
            .unwrap_or(0);
        let owner = cx.weak_entity();
        let bar = bar
            .menu(targets.len() > 1)
            .suffix(tools)
            .selected_index(selected)
            .on_click(cx.listener(move |desktop, index: &usize, window, cx| {
                if let Some(&target) = targets.get(*index) {
                    let group = &mut desktop.groups[area as usize];
                    group.split.end_resize(cx);
                    if let Some(id) = target {
                        desktop.activate_tab(area, id, window, cx);
                        return;
                    }
                    if let Some(slot) = group.pickers.get_mut(&pane) {
                        slot.visible = true;
                    }
                    desktop.remember_pane(area, pane, window, cx);
                    desktop.focus_active(window, cx);
                    desktop.update_title(window, cx);
                    cx.notify();
                }
            }))
            .last_empty_space(
                div()
                    .flex()
                    .items_center()
                    .flex_shrink_0()
                    .child(
                        crate::ui::button("new-tab", true)
                            .small()
                            .ghost()
                            .icon(Glyph::Plus)
                            .accessibility_label(tr("tab-new"))
                            .tooltip(tr("tab-new"))
                            .on_click(cx.listener(move |desktop, _, window, cx| {
                                desktop.open_pane_picker(area, pane, window, cx)
                            })),
                    )
                    .child(
                        crate::ui::button("new-tab-options", true)
                            .small()
                            .ghost()
                            .px_0()
                            .icon(Glyph::ChevronDown)
                            .accessibility_label(tr("tab-new"))
                            .tooltip(tr("tab-new"))
                            .dropdown_menu(move |menu, _, _| {
                                let ssh = owner.clone();
                                let local = owner.clone();
                                let files = owner.clone();
                                menu.item(
                                    PopupMenuItem::new(tr("dialog-connect-title"))
                                        .icon(Glyph::Server)
                                        .on_click(move |_, window, cx| {
                                            let _ = ssh.update(cx, |desktop, cx| {
                                                if area == Area::Terminal {
                                                    desktop.remember_pane(area, pane, window, cx);
                                                }
                                                desktop.open_connection(window, cx);
                                            });
                                        }),
                                )
                                .item(
                                    PopupMenuItem::new(tr("local-terminal-title"))
                                        .icon(Glyph::Desktop)
                                        .on_click(move |_, window, cx| {
                                            let _ = local.update(cx, |desktop, cx| {
                                                let target = if area == Area::Terminal {
                                                    pane
                                                } else {
                                                    desktop.groups[Area::Terminal as usize]
                                                        .active_pane
                                                };
                                                desktop.open_local_terminal(target, window, cx);
                                            });
                                        }),
                                )
                                .item(
                                    PopupMenuItem::new(tr("sidebar-files"))
                                        .icon(Glyph::Sftp)
                                        .on_click(move |_, window, cx| {
                                            let _ = files.update(cx, |desktop, cx| {
                                                let target = if area == Area::Files {
                                                    pane
                                                } else {
                                                    desktop.groups[Area::Files as usize].active_pane
                                                };
                                                desktop.show(Some(Area::Files), window, cx);
                                                desktop.open_pane_picker(
                                                    Area::Files,
                                                    target,
                                                    window,
                                                    cx,
                                                );
                                            });
                                        }),
                                )
                            }),
                    ),
            );
        let bar = super::split::drop_tab_bar(bar, area, pane, cx);
        let content = if group.showing_picker(pane) {
            group
                .picker(pane)
                .map(|view| view.clone().into_any_element())
        } else {
            content
        };
        div()
            .flex()
            .flex_col()
            .size_full()
            .when(area == Area::Terminal, |leaf| {
                leaf.on_action(cx.listener(move |desktop, _: &NewConnection, window, cx| {
                    desktop.remember_pane(area, pane, window, cx);
                    desktop.open_connection(window, cx);
                }))
            })
            .on_action(cx.listener(
                move |desktop, _: &crate::terminal_view::Reconnect, window, cx| {
                    if let Some(id) = active {
                        desktop.reconnect(area, id, window, cx);
                    }
                },
            ))
            .child(bar)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .capture_any_mouse_down(cx.listener(move |desktop, _, window, cx| {
                        desktop.remember_pane(area, pane, window, cx);
                    }))
                    .children(content),
            )
            .into_any_element()
    }
}

impl Render for Desktop {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let counts = self.profile_counts(cx);
        for slot in self.groups.iter().flat_map(|group| group.pickers.values()) {
            slot.view
                .update(cx, |picker, cx| picker.set_open(&counts, cx));
        }
        let overlay = !Self::wide(window) && self.sidebar_open;
        let mac_rail =
            cx.platform_info().os == OperatingSystem::Mac && self.expanded(window) && !overlay;
        let content = match self.area {
            _ if self.showing_transfers => {
                let panels = self.groups[Area::Files as usize]
                    .tabs
                    .iter()
                    .filter_map(|tab| match &tab.view {
                        TabView::Files(panel) => Some((tab.name.clone(), panel.clone())),
                        TabView::Terminal(_) => None,
                    })
                    .collect();
                crate::files_window::TransferList::new(panels, self.transfers_focus.clone())
                    .for_source(self.transfer_source)
                    .into_any_element()
            }
            Some(area) => self.groups[area as usize]
                .split
                .render(area, self, window, cx),
            None => self.settings.clone().into_any_element(),
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .font_family(cx.theme().font_family.clone())
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .key_context("SshWorkspace")
            .on_action(cx.listener(|desktop, _: &FilterConnections, window, cx| {
                desktop.focus_filter(window, cx)
            }))
            .when(self.resizing_sidebar, |body| {
                body.on_mouse_move(cx.listener(
                    |desktop, event: &gpui_kit::MouseMoveEvent, window, cx| {
                        desktop.sidebar_width =
                            (event.position.x / window.rem_size()).clamp(12., 18.);
                        cx.notify();
                    },
                ))
                .on_mouse_up(
                    gpui_kit::MouseButton::Left,
                    cx.listener(|desktop, _, _, cx| {
                        desktop.resizing_sidebar = false;
                        if let Some(state) = cx.try_global::<DesktopState>() {
                            state.set_sidebar_width(desktop.sidebar_width);
                        }
                        cx.notify();
                    }),
                )
            })
            .capture_key_down(cx.listener(|desktop, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape"
                    && desktop.filter.focus_handle(cx).is_focused(window)
                {
                    desktop
                        .filter
                        .update(cx, |input, cx| input.set_value("", window, cx));
                    desktop.sidebar_open = false;
                    desktop.focus_active(window, cx);
                    cx.stop_propagation();
                    cx.notify();
                } else if event.keystroke.key == "escape"
                    && (desktop.cancel_drag(window, cx) || desktop.sidebar_open)
                {
                    desktop.sidebar_open = false;
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .on_action(
                cx.listener(|this, _: &NewConnection, window, cx| this.open_connection(window, cx)),
            )
            .on_action(cx.listener(|this, _: &Restart, window, cx| {
                if this.groups.iter().all(|group| group.tabs.is_empty()) && this.pending.is_empty()
                {
                    cx.restart();
                } else {
                    let answer = confirm_destructive(
                        window,
                        &tr("settings-restart-confirm"),
                        None,
                        tr("connection-cancel"),
                        tr("settings-restart"),
                        cx,
                    );
                    cx.spawn(async move |_, cx| {
                        if answer.await {
                            cx.update(|cx| cx.restart());
                        }
                    })
                    .detach();
                }
            }))
            .on_action(cx.listener(|this, action: &EditConnection, window, cx| {
                this.open_profile(Some(action.0), window, cx);
            }))
            .on_action(cx.listener(|this, _: &NewLocalTerminal, window, cx| {
                let pane = this.groups[Area::Terminal as usize].active_pane;
                this.open_local_terminal(pane, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ShowTerminal, window, cx| {
                this.show(Some(Area::Terminal), window, cx)
            }))
            .on_action(cx.listener(|this, action: &ReconnectFiles, window, cx| {
                if let Some(tab) = this.groups[Area::Files as usize]
                    .tabs
                    .iter()
                    .find(|tab| matches!(&tab.view,TabView::Files(f) if f.entity_id()==action.0))
                {
                    this.reconnect(Area::Files, tab.id, window, cx);
                }
            }))
            .on_action(
                cx.listener(|this, action: &ShowTransferFolder, window, cx| {
                    if let Some(id) = this.groups[Area::Files as usize]
                        .tabs
                        .iter()
                        .find(
                            |tab| matches!(&tab.view,TabView::Files(f) if f.entity_id()==action.0),
                        )
                        .map(|tab| tab.id)
                    {
                        this.show(Some(Area::Files), window, cx);
                        this.activate_tab(Area::Files, id, window, cx);
                    }
                }),
            )
            .on_action(cx.listener(|this, action: &TransfersFor, window, cx| {
                this.transfer_source = Some(action.0);
                this.show_section(Some(Area::Files), true, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ShowTransfers, window, cx| {
                this.transfer_source = None;
                this.show_section(Some(Area::Files), true, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ShowFiles, window, cx| {
                this.show(Some(Area::Files), window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &ShowSettings, window, cx| this.show(None, window, cx)),
            )
            .when(!mac_rail, |body| {
                body.child(
                    TitleBar::new().bg(cx.theme().tokens.title_bar).child(
                        div()
                            .flex()
                            .flex_1()
                            .items_center()
                            .gap_2()
                            .min_w_0()
                            .child(self.sidebar_toggle(cx))
                            .when_some(self.menu_bar.clone(), |bar, menu| {
                                bar.child(crate::icons::logo().size_5()).child(menu)
                            })
                            .when(self.menu_bar.is_none(), |bar| {
                                bar.child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_center()
                                        .text_sm()
                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                        .child(self.window_title(cx)),
                                )
                            }),
                    ),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .relative()
                    .when(!overlay, |body| body.child(self.sidebar(window, cx)))
                    .when(overlay, |body| body.child(div().w_12().flex_none()))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .when(self.sidebar_open, |workspace| {
                                workspace.capture_any_mouse_down(cx.listener(|this, _, _, cx| {
                                    this.sidebar_open = false;
                                    cx.notify();
                                }))
                            })
                            .child(content),
                    )
                    .when(overlay, |body| {
                        body.child(
                            div()
                                .absolute()
                                .left_0()
                                .top_0()
                                .h_full()
                                .occlude()
                                .shadow_lg()
                                .child(self.sidebar(window, cx)),
                        )
                    }),
            )
    }
}
