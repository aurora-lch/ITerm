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

    fn element(&self) -> AnyElement {
        match self {
            Self::Terminal(view) => view.clone().into_any_element(),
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
    pub(super) _subscriptions: Vec<Subscription>,
}

#[derive(Default)]
pub(super) struct Group {
    pub(super) tabs: Vec<SessionTab>,
    pub(super) selected: Option<u64>,
    pub(super) picker: Option<(Entity<ConnectionPicker>, Subscription)>,
    pub(super) show_picker: bool,
}

impl Group {
    fn active(&self) -> Option<&SessionTab> {
        self.tabs
            .iter()
            .find(|tab| Some(tab.id) == self.selected && !self.show_picker)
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
    pub(super) fn show(&mut self, area: Option<Area>, window: &mut Window, cx: &mut Context<Self>) {
        self.split.end_resize(window, cx);
        self.area = area;
        if let Some(area) = area {
            let group = &self.groups[area as usize];
            if group.tabs.is_empty() && group.picker.is_none() {
                self.open_picker(area, window, cx);
            } else if group.show_picker
                && let Some((picker, _)) = &group.picker
                && !picker.read(cx).busy
            {
                picker.update(cx, |picker, cx| picker.refresh(window, cx));
            }
        }
        self.focus_active(window, cx);
        self.update_title(window, cx);
        cx.notify();
    }

    pub(super) fn focus_active(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.form.is_some() {
            return;
        }
        let Some(area) = self.area else {
            cx.focus_view(&self.settings, window);
            return;
        };
        let group = &self.groups[area as usize];
        if let Some(tab) = group.active() {
            match &tab.view {
                TabView::Terminal(view) => cx.focus_view(view, window),
                TabView::Files(view) => cx.focus_view(view, window),
            }
        } else if let Some((picker, _)) = &group.picker {
            picker.update(cx, |picker, cx| picker.focus(window, cx));
        }
    }

    pub(super) fn update_title(&self, window: &mut Window, cx: &App) {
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
        let neighbour = if area == Area::Terminal {
            self.split.end_resize(window, cx);
            self.split.remove(id)
        } else {
            None
        };
        let removed = group.tabs.remove(index);
        if let TabView::Files(files) = removed.view {
            files.update(cx, |files, _| files.cancel_pending());
        }
        let removing_active = group.selected == Some(id);
        if removing_active {
            group.selected = neighbour.or_else(|| {
                group
                    .tabs
                    .get(index)
                    .or_else(|| group.tabs.last())
                    .map(|tab| tab.id)
            });
        }
        if group.tabs.is_empty() {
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

    fn render_group(&self, area: Area, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let group = &self.groups[area as usize];
        let mut bar = TabBar::new(match area {
            Area::Terminal => "terminal-tabs",
            Area::Files => "sftp-tabs",
        })
        .folder()
        .menu(true)
        .max_width(px(240.));
        let mut targets = Vec::new();
        for tab in &group.tabs {
            let id = tab.id;
            let online = tab.view.online(cx);
            let label = if online {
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
                .when(!online, |suffix| {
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
                    .when(area == Area::Terminal, |tab_element| {
                        super::split::draggable_tab(tab_element, id, &tab.name, cx)
                    }),
            );
        }
        if group.picker.is_some() {
            targets.push(None);
            bar = bar.child(Tab::new().cursor_pointer().label(tr("picker-title")));
        }
        let selected = targets
            .iter()
            .position(|id| {
                *id == if group.show_picker {
                    None
                } else {
                    group.selected
                }
            })
            .unwrap_or(0);
        let bar = bar
            .selected_index(selected)
            .on_click(cx.listener(move |desktop, index: &usize, window, cx| {
                if let Some(&target) = targets.get(*index) {
                    desktop.split.end_resize(window, cx);
                    let group = &mut desktop.groups[area as usize];
                    group.show_picker = target.is_none();
                    if target.is_some() {
                        group.selected = target;
                    }
                    desktop.focus_active(window, cx);
                    desktop.update_title(window, cx);
                    cx.notify();
                }
            }))
            .last_empty_space(
                crate::ui::button("new-tab", true)
                    .small()
                    .ghost()
                    .icon(IconName::Plus)
                    .accessibility_label(tr("tab-new"))
                    .tooltip(tr("tab-new"))
                    .on_click(cx.listener(move |desktop, _, window, cx| {
                        desktop.open_picker(area, window, cx)
                    })),
            );
        let content = group
            .active()
            .map(|tab| match area {
                Area::Terminal => self.split.render(tab.id, &group.tabs, window, cx),
                Area::Files => tab.view.element(),
            })
            .or_else(|| {
                group
                    .picker
                    .as_ref()
                    .map(|(view, _)| view.clone().into_any_element())
            });
        div()
            .flex()
            .flex_col()
            .size_full()
            .child(bar)
            .child(div().flex_1().min_h_0().min_w_0().children(content))
            .into_any_element()
    }
}

impl Render for Desktop {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let nav = |id: &'static str,
                   label: String,
                   icon: Icon,
                   area: Option<Area>,
                   action: &dyn Action| {
            crate::ui::button(id, true)
                .ghost()
                .icon(icon)
                .selected(self.area == area)
                .toggled(self.area == area)
                .accessibility_label(label.clone())
                .tooltip_with_action(label, action, Some("SshWorkspace"))
                .tooltip_placement(Placement::Right)
                .on_click(cx.listener(move |desktop, _, window, cx| desktop.show(area, window, cx)))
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
                &ShowTerminal,
            ))
            .child(nav(
                "remote-files",
                tr("sidebar-files"),
                Icon::default().data(include_bytes!("../../assets/icons/sftp.svg")),
                Some(Area::Files),
                &ShowFiles,
            ))
            .child(div().flex_1())
            .child(nav(
                "settings-view",
                tr("settings-title"),
                Icon::new(IconName::Settings),
                None,
                &ShowSettings,
            ));
        let content = match self.area {
            Some(area) => self.render_group(area, window, cx),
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
                if event.keystroke.key == "escape" && desktop.split.cancel_drag(window, cx) {
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .on_action(
                cx.listener(|this, _: &NewConnection, window, cx| this.open_connection(window, cx)),
            )
            .on_action(cx.listener(|this, _: &ShowTerminal, window, cx| {
                this.show(Some(Area::Terminal), window, cx)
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
