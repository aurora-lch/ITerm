use super::*;
use gpui_kit::{
    Action, AnyElement, KeyDownEvent,
    assets::IconName,
    component::{
        Icon, Placement, Selectable, Sizable,
        button::ButtonVariants,
        tab::{Tab, TabBar},
    },
    rems,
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
    fn online(&self, cx: &App) -> bool {
        match self {
            Self::Terminal(view) => view.read(cx).is_connected(),
            Self::Files(view) => view.read(cx).connected(),
        }
    }

    pub(super) fn element(&self) -> AnyElement {
        match self {
            Self::Terminal(view) => view
                .clone()
                .cached(gpui_kit::StyleRefinement::default().size_full())
                .into_any_element(),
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
    pub(super) id: u64,
    pub(super) name: String,
    pub(super) view: TabView,
    pub(super) _subscription: Subscription,
}

pub(super) struct PickerTab {
    pub(super) view: Entity<ConnectionPicker>,
    pub(super) _subscription: Subscription,
    pub(super) visible: bool,
}

#[derive(Default)]
pub(super) struct Group {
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

    fn show_section(
        &mut self,
        area: Option<Area>,
        transfers: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cancel_drag(window, cx);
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

    pub(super) fn update_title(&self, window: &mut Window, cx: &App) {
        if self.showing_transfers {
            window.set_window_title(&tr_args(
                "terminal-window-title",
                &[("title", &tr("sidebar-transfers"))],
            ));
            return;
        }
        let title = self
            .area
            .and_then(|area| self.groups[area as usize].active())
            .map(|tab| match &tab.view {
                TabView::Terminal(term) => term.read(cx).shell_title().unwrap_or(&tab.name),
                TabView::Files(_) => &tab.name,
            })
            .unwrap_or("SSH");
        window.set_window_title(&tr_args("terminal-window-title", &[("title", title)]));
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
        let answer = window.prompt(
            PromptLevel::Warning,
            &tr_args("tab-confirm-close", &[("name", &tab.name)]),
            detail.as_deref(),
            &[
                PromptButton::cancel(tr("tab-keep")),
                PromptButton::new(tr(close)),
            ],
            cx,
        );
        self.confirming_tab = Some(id);
        cx.spawn_in(window, async move |desktop, cx| {
            let close = matches!(answer.await, Ok(1));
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
        let answer = window.prompt(
            PromptLevel::Warning,
            &tr("window-stop-operations"),
            Some(&busy.join("\n")),
            &[
                PromptButton::cancel(tr("connection-cancel")),
                PromptButton::new(tr("tab-stop-close")),
            ],
            cx,
        );
        self.confirming_window = true;
        cx.spawn_in(window, async move |desktop, cx| {
            let close = matches!(answer.await, Ok(1));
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
        let mut bar = TabBar::new(("session-tabs", pane as usize))
            .folder()
            .menu(true)
            .max_width(px(240.));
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
                .icon(IconName::Close)
                .accessibility_label(tr_args("tab-confirm-close", &[("name", &tab.name)]))
                .on_click(cx.listener(move |desktop, _, window, cx| {
                    cx.stop_propagation();
                    desktop.request_tab_close(area, id, window, cx);
                }));
            targets.push(Some(id));
            // Keep the connection state visible even when a long profile name is truncated.
            let suffix = div()
                .flex()
                .gap_1()
                .items_center()
                .when(!online && !starting, |suffix| {
                    suffix.child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(tr("session-disconnected")),
                    )
                })
                .child(close);
            bar = bar.child(
                Tab::new()
                    .cursor_pointer()
                    .label(tab.name.clone())
                    .aria_label(label)
                    .suffix(suffix)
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
            bar = bar.child(Tab::new().cursor_pointer().label(tr("picker-title")));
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
        let bar = bar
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
                    .child(
                        crate::ui::button("new-tab", true)
                            .small()
                            .ghost()
                            .icon(IconName::Plus)
                            .accessibility_label(tr("tab-new"))
                            .tooltip(tr("tab-new"))
                            .on_click(cx.listener(move |desktop, _, window, cx| {
                                desktop.open_pane_picker(area, pane, window, cx)
                            })),
                    )
                    .when(area == Area::Terminal, |actions| {
                        actions.child(
                            crate::ui::button("new-local-terminal", true)
                                .small()
                                .ghost()
                                .label(tr("local-terminal-new"))
                                .on_click(cx.listener(move |desktop, _, window, cx| {
                                    desktop.open_local_terminal(pane, window, cx);
                                })),
                        )
                    }),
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
        let nav = |id: &'static str,
                   label: String,
                   icon: Icon,
                   area: Option<Area>,
                   transfers: bool,
                   action: &dyn Action| {
            crate::ui::button(id, true)
                .ghost()
                .icon(icon)
                .selected(self.area == area && self.showing_transfers == transfers)
                .toggled(self.area == area && self.showing_transfers == transfers)
                .accessibility_label(label.clone())
                .tooltip_with_action(label, action, Some("SshWorkspace"))
                .tooltip_placement(Placement::Right)
                .on_click(cx.listener(move |desktop, _, window, cx| {
                    desktop.show_section(area, transfers, window, cx)
                }))
        };
        let sidebar = div()
            .w(rems(3.25))
            .h_full()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .items_center()
            .py_2()
            .gap_1()
            .bg(cx.theme().sidebar)
            .border_r_1()
            .border_color(cx.theme().sidebar_border)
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
            .child(nav(
                "settings-view",
                tr("settings-title"),
                Icon::new(IconName::Settings),
                None,
                false,
                &ShowSettings,
            ));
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
            .capture_key_down(cx.listener(|desktop, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" && desktop.cancel_drag(window, cx) {
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .on_action(
                cx.listener(|this, _: &NewConnection, window, cx| this.open_connection(window, cx)),
            )
            .on_action(cx.listener(|this, _: &NewLocalTerminal, window, cx| {
                let pane = this.groups[Area::Terminal as usize].active_pane;
                this.open_local_terminal(pane, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ShowTerminal, window, cx| {
                this.show(Some(Area::Terminal), window, cx)
            }))
            .on_action(cx.listener(|this, _: &ShowTransfers, window, cx| {
                this.show_section(Some(Area::Files), true, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ShowFiles, window, cx| {
                this.show(Some(Area::Files), window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &ShowSettings, window, cx| this.show(None, window, cx)),
            )
            .children(self.menu_bar.iter().map(|bar| {
                div()
                    .h_8()
                    .flex_shrink_0()
                    .bg(cx.theme().background)
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(bar.clone())
            }))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .child(sidebar)
                    .child(div().flex_1().min_w_0().h_full().child(content)),
            )
    }
}
