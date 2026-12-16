use gpui_kit::{
    App, Context, Div, Entity, EventEmitter, FocusHandle, Focusable, KeyDownEvent, ListAlignment,
    ListState, OperatingSystem, Role, Subscription, Task, TestSupportExt, Window,
    component::{
        ActiveTheme, Icon, Sizable, StyledExt,
        button::ButtonVariants,
        checkbox::Checkbox,
        input::{Input, InputEvent, InputState},
        list::ListItem,
        menu::{ContextMenuExt, PopupMenuItem},
        scroll::ScrollableElement,
        spinner::Spinner,
    },
    div, list,
    prelude::*,
    rems,
};

use crate::{
    app::{EditConnection, NewConnection, NewLocalTerminal},
    connection::{ConnectRequest, known_hosts},
    connection_dialog::{DialogEvent, host_key_actions, host_key_details},
    i18n::{tr, tr_args},
    icons::Glyph,
    saved_connections::{ConnectionStore, SavedConnection},
    session::HostKeyConfirmation,
};

use std::collections::HashMap;
use uuid::Uuid;

pub(crate) struct ConnectionPicker {
    allow_local: bool,
    queued_profile: Option<uuid::Uuid>,
    // The credential form changes one row's height. GPUI's variable-height list
    // preserves the other rows and scroll anchor as the form opens.
    rows: ListState,
    search: Entity<InputState>,
    saved: Vec<SavedConnection>,
    visible: Vec<usize>,
    highlighted: Option<Uuid>,
    open: HashMap<Uuid, usize>,
    remember: bool,
    pub(crate) replacing: Option<u64>,
    secret: Entity<InputState>,
    store: Result<ConnectionStore, String>,
    selected: Option<SavedConnection>,
    loading: Option<Task<()>>,
    preparing: Option<Task<()>>,
    storage_error: Option<String>,
    cancellable: bool,
    pub(crate) reject_focus: FocusHandle,
    focus: FocusHandle,
    create_focus: FocusHandle,
    pub request: Option<ConnectRequest>,
    pub host_key: Option<HostKeyConfirmation>,
    pub busy: bool,
    pub error: Option<String>,
    _subscriptions: [Subscription; 2],
}

impl EventEmitter<DialogEvent> for ConnectionPicker {}

impl ConnectionPicker {
    pub fn new(
        store: Result<ConnectionStore, String>,
        cancellable: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(tr("picker-search")));
        let secret = cx.new(|cx| InputState::new(window, cx).masked(true));
        // Programmatic clears (Escape) do not emit InputEvent::Change.
        let mut query = gpui_kit::SharedString::default();
        let list_events = cx.observe(&search, move |this, search, cx| {
            let next = search.read(cx).value();
            if next != query {
                query = next;
                this.filter(cx);
            }
        });
        let input_events = cx.subscribe_in(&secret, window, |this, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.submit_secret(window, cx);
            }
        });
        let mut picker = Self {
            allow_local: false,
            queued_profile: None,
            search,
            saved: Vec::new(),
            visible: Vec::new(),
            highlighted: None,
            open: HashMap::new(),
            rows: ListState::new(0, ListAlignment::Top, window.rem_size() * 6.),
            remember: false,
            replacing: None,
            secret,
            store,
            selected: None,
            loading: None,
            preparing: None,
            storage_error: None,
            cancellable,
            reject_focus: cx.focus_handle().tab_stop(true),
            focus: cx.focus_handle(),
            create_focus: cx.focus_handle(),
            request: None,
            host_key: None,
            busy: false,
            error: None,
            _subscriptions: [list_events, input_events],
        };
        picker.refresh(window, cx);
        picker
    }

    pub(crate) fn with_local_terminal(mut self, allow: bool) -> Self {
        self.allow_local = allow;
        self
    }

    pub(crate) fn profiles(&self) -> Option<&[SavedConnection]> {
        (self.loading.is_none() && self.replacing.is_none()).then_some(&self.saved)
    }

    pub(crate) fn reconnect(
        &mut self,
        id: u64,
        profile: SavedConnection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.loading = None;
        self.replacing = Some(id);
        self.saved = vec![profile.clone()];
        self.visible.clear();
        self.queued_profile = None;
        self.choose(profile, window, cx);
        self.focus(window, cx);
    }

    pub(crate) fn set_open(&mut self, open: &HashMap<Uuid, usize>, cx: &mut Context<Self>) {
        if self.open != *open {
            self.open.clone_from(open);
            self.filter(cx);
        }
    }

    fn filter(&mut self, cx: &mut Context<Self>) {
        let query = self.search.read(cx).value().trim().to_lowercase();
        self.visible = self
            .saved
            .iter()
            .enumerate()
            .filter_map(|(ix, p)| {
                (self.profile_id() == Some(p.id)
                    || query.is_empty()
                    || p.name.to_lowercase().contains(&query)
                    || p.address().to_lowercase().contains(&query))
                .then_some(ix)
            })
            .collect();
        self.visible.sort_by_key(|&ix| {
            self.open
                .get(&self.saved[ix].id)
                .copied()
                .unwrap_or_default()
                == 0
        });
        self.rows.reset(self.visible.len());
        if !self
            .visible
            .iter()
            .any(|&ix| Some(self.saved[ix].id) == self.highlighted)
        {
            self.highlighted = self.visible.first().map(|&ix| self.saved[ix].id);
        }
        self.reveal();
        cx.notify();
    }

    fn reveal(&self) {
        if let Some(ix) = self
            .visible
            .iter()
            .position(|&i| Some(self.saved[i].id) == self.highlighted)
        {
            self.rows.scroll_to_reveal_item(ix);
        }
    }

    pub(crate) fn choose_id(
        &mut self,
        id: uuid::Uuid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.selected.is_some() {
            return;
        }
        if self.loading.is_some() {
            self.queued_profile = Some(id);
        } else if let Some(profile) = self.saved.iter().find(|p| p.id == id).cloned() {
            self.choose(profile, window, cx);
        } else if self.storage_error.is_none() {
            self.error = Some(tr("connection-profile-changed"));
        }
    }

    pub fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected.is_some() || self.loading.is_some() {
            return;
        }
        let store = match &self.store {
            Ok(store) => store.clone(),
            Err(error) => {
                self.storage_error = Some(error.clone());
                return;
            }
        };
        self.storage_error = None;
        if self.focus.contains_focused(window, cx) {
            self.focus.focus(window, cx);
        }
        self.loading = Some(cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { store.list() })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.loading = None;
                let profiles = result.unwrap_or_else(|error| {
                    this.storage_error = Some(error);
                    Vec::new()
                });
                this.saved = profiles;
                this.filter(cx);
                if let Some(id) = this.queued_profile.take() {
                    this.choose_id(id, window, cx);
                }
                if this.focus.is_focused(window) {
                    this.focus(window, cx);
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_handle(cx).focus(window, cx);
    }

    pub(crate) fn set_cancellable(&mut self, value: bool, cx: &mut Context<Self>) {
        if self.cancellable != value {
            self.cancellable = value;
            cx.notify();
        }
    }

    pub(crate) fn profile_id(&self) -> Option<uuid::Uuid> {
        self.selected.as_ref().map(|profile| profile.id)
    }

    pub fn has_selection(&self) -> bool {
        self.selected.is_some()
    }

    pub fn display_name(&self, _: &App) -> String {
        self.selected
            .as_ref()
            .map(|profile| profile.name.trim().to_owned())
            .unwrap_or_default()
    }

    pub fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.queued_profile = None;
        self.preparing = None;
        self.request = None;
        self.host_key = None;
        self.busy = false;
        self.error = None;
        self.selected = None;
        self.clear_secret(window, cx);
        self.filter(cx);
    }

    fn clear_secret(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.secret
            .update(cx, |input, cx| input.set_value("", window, cx));
    }

    fn choose(&mut self, profile: SavedConnection, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || self.preparing.is_some() || self.loading.is_some() {
            return;
        }
        self.clear_secret(window, cx);
        self.selected = Some(profile.clone());
        self.highlighted = Some(profile.id);
        self.remember = profile.remembers_password();
        if !self
            .visible
            .iter()
            .any(|&ix| self.saved[ix].id == profile.id)
        {
            self.filter(cx);
        }
        self.reveal();
        cx.on_next_frame(window, |this, _, cx| {
            this.reveal();
            cx.notify();
        });
        self.error = None;
        if profile.remembers_password() {
            let Ok(store) = self.store.clone() else {
                return;
            };
            self.preparing = Some(cx.spawn_in(window, async move |this, cx| {
                let result = cx
                    .background_executor()
                    .spawn(async move {
                        profile
                            .form(store.connection_password(&profile)?)
                            .connect_request(known_hosts())
                    })
                    .await;
                let _ = this.update_in(cx, |this, window, cx| {
                    this.preparing = None;
                    this.finish(result, window, cx);
                });
            }));
        }
        if self.focus.contains_focused(window, cx) {
            self.focus(window, cx);
        }
        cx.notify();
    }

    fn submit_secret(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || self.preparing.is_some() {
            return;
        }
        let Some(profile) = &self.selected else {
            return;
        };
        let secret = self.secret.read(cx).value().to_string();
        let request = profile.form(secret).connect_request(known_hosts());
        if self.replacing.is_none()
            && profile.private_key.is_none()
            && (self.remember || profile.remembers_password())
            && let Ok(request) = request
        {
            let Ok(store) = self.store.clone() else {
                return;
            };
            let previous = profile.clone();
            let mut saved = previous.clone();
            saved.remember_password = self.remember;
            self.preparing = Some(cx.spawn_in(window, async move |this, cx| {
                let result = cx
                    .background_executor()
                    .spawn(async move {
                        let password = match &request.auth {
                            iterm_core::ssh::Authentication::Password(value)
                                if saved.remember_password =>
                            {
                                Some(value.as_str())
                            }
                            _ => None,
                        };
                        store
                            .save_edit(&saved, Some(&previous), password)
                            .map(|()| (request, saved))
                    })
                    .await;
                let _ = this.update_in(cx, |this, window, cx| {
                    this.preparing = None;
                    let request = result.map(|(request, saved)| {
                        if let Some(p) = this.saved.iter_mut().find(|p| p.id == saved.id) {
                            *p = saved.clone();
                        }
                        this.selected = Some(saved);
                        request
                    });
                    this.finish(request, window, cx);
                });
            }));
            cx.notify();
        } else {
            self.finish(request, window, cx);
        }
    }

    fn finish(
        &mut self,
        result: Result<ConnectRequest, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok(request) => {
                self.busy = true;
                self.error = None;
                self.request = Some(request);
                cx.emit(DialogEvent::Submit);
            }
            Err(error) => self.error = Some(error),
        }
        // A lookup may finish after the user switched to a different tab.
        if self.focus.contains_focused(window, cx) {
            self.focus(window, cx);
        }
        cx.notify();
    }
}

impl Focusable for ConnectionPicker {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        if self.host_key.is_some() {
            self.reject_focus.clone()
        } else if self.busy || self.preparing.is_some() || self.loading.is_some() {
            self.focus.clone()
        } else if self.selected.is_some() {
            self.secret.focus_handle(cx)
        } else if self.saved.is_empty() {
            self.create_focus.clone()
        } else {
            self.search.focus_handle(cx)
        }
    }
}

impl ConnectionPicker {
    fn delete(&mut self, id: Uuid, window: &mut Window, cx: &mut Context<Self>) {
        let Some(profile) = self.saved.iter().find(|p| p.id == id).cloned() else {
            return;
        };
        let Ok(store) = self.store.clone() else {
            return;
        };
        if self.has_selection() || self.loading.is_some() {
            return;
        }
        let confirm = crate::ui::confirm_destructive(
            window,
            &tr_args("picker-delete-confirm", &[("name", &profile.list_title())]),
            None,
            tr("connection-cancel"),
            tr("files-action-delete"),
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if !confirm.await {
                return;
            }
            let result = cx
                .background_executor()
                .spawn(async move { store.delete(&profile) })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                match result {
                    Ok(()) => this.refresh(window, cx),
                    Err(error) => this.storage_error = Some(error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let stroke = &event.keystroke;
        let mac = cx.platform_info().os == OperatingSystem::Mac;
        let command = if mac {
            stroke.modifiers.platform
        } else {
            stroke.modifiers.control
        };
        if stroke.key == "escape" {
            if self.selected.is_none() && !self.search.read(cx).value().is_empty() {
                self.search
                    .update(cx, |input, cx| input.set_value("", window, cx));
            } else if self.cancellable || self.has_selection() {
                cx.emit(DialogEvent::Cancel);
            }
            cx.stop_propagation();
            return;
        }
        if self.has_selection()
            || self.visible.is_empty()
            || !self.search.focus_handle(cx).is_focused(window)
        {
            return;
        }
        let pos = self
            .visible
            .iter()
            .position(|&ix| Some(self.saved[ix].id) == self.highlighted)
            .unwrap_or_default();
        let id = self.saved[self.visible[pos]].id;
        match stroke.key.as_str() {
            "up" | "down" => {
                let next = if stroke.key == "up" {
                    pos.saturating_sub(1)
                } else {
                    (pos + 1).min(self.visible.len() - 1)
                };
                self.highlighted = Some(self.saved[self.visible[next]].id);
                self.reveal();
                cx.notify();
            }
            "enter" => self.choose_id(id, window, cx),
            "e" if command => window.dispatch_action(Box::new(EditConnection(id)), cx),
            "backspace" if mac && command => self.delete(id, window, cx),
            "delete" if !mac && command => self.delete(id, window, cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    fn credentials(&self, profile: &SavedConnection, cx: &Context<Self>) -> Div {
        let pending = self.busy || self.preparing.is_some();
        let key = profile.private_key.is_some();
        let (id, label) = if key {
            ("picker-passphrase", tr("connection-passphrase"))
        } else {
            ("picker-password", tr("connection-password"))
        };
        let cancel = crate::ui::button("cancel-picker", true)
            .ghost()
            .label(tr("connection-cancel"))
            .on_click(cx.listener(|_, _, _, cx| cx.emit(DialogEvent::Cancel)));
        let body = div().flex().flex_col().gap_1().px_3().pb_3().text_sm();
        if pending {
            return body.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(Spinner::new().small())
                    .child(div().flex_1().child(tr(if self.busy {
                        "connection-connecting"
                    } else {
                        "connection-preparing"
                    })))
                    .child(cancel),
            );
        }
        let theme = cx.theme();
        body.pl(rems(3.5))
            .child(label.clone())
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        div().flex_1().min_w_32().child(
                            Input::new(&self.secret)
                                .id(id)
                                .aria_label(label)
                                .when(self.error.is_some(), |input| {
                                    input.border_color(theme.danger)
                                }),
                        ),
                    )
                    .child(
                        div().flex().items_center().gap_1().child(cancel).child(
                            crate::ui::button("connect-profile", true)
                                .primary()
                                .label(tr("connection-connect"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.submit_secret(window, cx)
                                })),
                        ),
                    ),
            )
            .when_some(self.error.clone(), |body, error| {
                body.child(picker_error(error, cx))
            })
            .when(!key && self.replacing.is_none(), |body| {
                body.child(
                    Checkbox::new("picker-remember")
                        .checked(self.remember)
                        .label(crate::ui::remember_password_label())
                        .on_change(cx.listener(|this, checked, _, cx| {
                            this.remember = *checked;
                            cx.notify();
                        })),
                )
            })
    }

    fn render_row(&self, ix: usize, window: &Window, cx: &Context<Self>) -> gpui_kit::AnyElement {
        let Some(&index) = self.visible.get(ix) else {
            return div().into_any_element();
        };
        let p = &self.saved[index];
        let id = p.id;
        let expanded = self.profile_id() == Some(id);
        let highlighted = self.highlighted == Some(id);
        let theme = cx.theme();
        let count = self.open.get(&id).copied().unwrap_or_default();
        let open = count > 0;
        let first = ix == 0
            || (!open
                && self
                    .open
                    .get(&self.saved[self.visible[ix - 1]].id)
                    .is_some_and(|n| *n > 0));
        let narrow = window.viewport_size().width / window.rem_size() < 35.;
        let address = p.address();
        let named = !p.name.trim().is_empty() && p.name != address;
        let owner = cx.weak_entity();
        let disabled = self.busy || self.preparing.is_some();
        let reconnecting = self.replacing.is_some();
        let row = ListItem::new(format!("profile-{id}"))
            .accessibility_label(p.list_title())
            .h_12()
            .px_3()
            .rounded(theme.radius)
            .text_sm()
            .when(highlighted && !expanded, |row| row.bg(theme.list_hover))
            .on_click(cx.listener(move |this, _, window, cx| {
                if this.profile_id() != Some(id) && !disabled && this.replacing.is_none() {
                    this.choose_id(id, window, cx);
                    this.focus(window, cx);
                }
            }))
            .child(
                div()
                    .flex()
                    .w_full()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .size_8()
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(theme.radius)
                            .bg(theme.muted)
                            .text_color(theme.muted_foreground)
                            .child(Icon::new(Glyph::for_profile(&p.name)).small()),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .when(named, |d| {
                                d.child(div().font_semibold().truncate().child(p.name.clone()))
                            })
                            .child(
                                div()
                                    .truncate()
                                    .font_family(theme.mono_font_family.clone())
                                    .when(named, |d| d.text_xs().text_color(theme.muted_foreground))
                                    .child(address),
                            ),
                    )
                    .when(!narrow, |d| {
                        d.child(
                            div().w_24().flex().child(
                                div()
                                    .rounded_sm()
                                    .border_1()
                                    .border_color(theme.border)
                                    .px_1()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(tr(if p.private_key.is_some() {
                                        "connection-key-label"
                                    } else {
                                        "connection-password"
                                    })),
                            ),
                        )
                    })
                    .when(open || !narrow, |d| {
                        d.child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .when(!narrow, |slot| slot.w_24())
                                .when(open, |slot| {
                                    slot.child(crate::ui::status_dot(true, cx)).child(tr_args(
                                        "picker-tab-count",
                                        &[("count", &count.to_string())],
                                    ))
                                }),
                        )
                    })
                    .child(
                        div()
                            .size_6()
                            .when(!highlighted && !expanded, |slot| {
                                slot.opacity(0.)
                                    .group_hover("connection-row", |s| s.opacity(1.))
                            })
                            .when(!disabled && self.replacing.is_none(), |slot| {
                                slot.child(
                                    crate::ui::button(format!("edit-{id}"), true)
                                        .ghost()
                                        .small()
                                        .icon(Glyph::Pencil)
                                        .accessibility_label(tr("connection-edit"))
                                        .tooltip(tr("connection-edit"))
                                        .on_click(move |_, window, cx| {
                                            cx.stop_propagation();
                                            window
                                                .dispatch_action(Box::new(EditConnection(id)), cx);
                                        }),
                                )
                            }),
                    ),
            );
        let mut body = div().flex().flex_col().w_full().px_1();
        if first {
            let opened = self
                .visible
                .partition_point(|&i| self.open.get(&self.saved[i].id).is_some_and(|n| *n > 0));
            body = body.child(
                div()
                    .h_7()
                    .px_3()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(tr(if open {
                        "picker-open-here"
                    } else {
                        "sidebar-saved"
                    }))
                    .child(
                        if open {
                            opened
                        } else {
                            self.visible.len() - opened
                        }
                        .to_string(),
                    ),
            );
        }
        body.child(
            div()
                .flex()
                .flex_col()
                .rounded(theme.radius)
                .when(expanded, |d| d.border_1().border_color(theme.primary))
                .child(
                    div()
                        .id(format!("profile-actions-{id}"))
                        .group("connection-row")
                        .child(row)
                        .context_menu(move |menu, _, _| {
                            let owner = owner.clone();
                            menu.item(
                                PopupMenuItem::new(tr("connection-edit"))
                                    .icon(Glyph::Pencil)
                                    .disabled(disabled || reconnecting)
                                    .action(Box::new(EditConnection(id))),
                            )
                            .item(
                                PopupMenuItem::new(tr("files-menu-delete"))
                                    .danger()
                                    .disabled(disabled || expanded)
                                    .on_click(move |_, window, cx| {
                                        let _ = owner
                                            .update(cx, |this, cx| this.delete(id, window, cx));
                                    }),
                            )
                        }),
                )
                .when(expanded, |d| d.child(self.credentials(p, cx))),
        )
        .into_any_element()
    }
}

fn picker_error(error: String, cx: &App) -> impl IntoElement + use<> {
    div()
        .id("picker-error")
        .test_support()
        .role(Role::Alert)
        .aria_label(error.clone())
        .text_xs()
        .text_color(cx.theme().danger)
        .child(error)
}

impl Render for ConnectionPicker {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut view = crate::ui::content_surface(cx)
            .id("connection-picker")
            .test_support()
            .track_focus(&self.focus)
            .aria_label(tr("picker-title"))
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .p_4()
            .gap_2()
            .capture_key_down(cx.listener(Self::key_down));
        if let Some(prompt) = &self.host_key {
            return view
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .max_w(rems(34.))
                        .overflow_y_scrollbar()
                        .child(host_key_details(prompt, cx)),
                )
                .child(div().w_full().max_w(rems(34.)).child(host_key_actions(
                    &cx.entity(),
                    &self.reject_focus,
                    |picker| picker.host_key.take(),
                )));
        }
        if self.loading.is_some() {
            return view.child(tr("picker-loading"));
        }
        if let Some(error) = self
            .storage_error
            .clone()
            .or_else(|| self.error.clone().filter(|_| !self.has_selection()))
        {
            view = view
                .child(picker_error(error, cx))
                .when(self.store.is_ok(), |v| {
                    v.child(
                        crate::ui::button("reload-profiles", true)
                            .label(tr("picker-reload"))
                            .on_click(cx.listener(|this, _, window, cx| this.refresh(window, cx))),
                    )
                });
        }
        let enabled = !self.busy && self.preparing.is_none();
        let local = self.allow_local.then(|| {
            let focus = self.focus.clone();
            crate::ui::button("picker-local", enabled)
                .ghost()
                .icon(Glyph::Desktop)
                .label(tr("local-terminal-title"))
                .on_click(move |_, window, cx| focus.dispatch_action(&NewLocalTerminal, window, cx))
        });
        let create = crate::ui::button("create-connection", enabled)
            .icon(Glyph::Plus)
            .label(tr("connection-new"))
            .track_focus(&self.create_focus)
            .on_click(cx.listener(|this, _, window, cx| {
                this.focus.dispatch_action(&NewConnection, window, cx)
            }));
        if self.saved.is_empty() {
            return view
                .justify_center()
                .child(
                    div()
                        .h_12()
                        .flex()
                        .items_end()
                        .text_lg()
                        .font_semibold()
                        .child(tr(if self.allow_local {
                            "dialog-connect-title"
                        } else {
                            "sidebar-files"
                        })),
                )
                .child(create.primary())
                .child(div().h_12().children(local));
        }
        let owner = cx.entity();
        let theme = cx.theme();
        let mac = cx.platform_info().os == OperatingSystem::Mac;
        view.child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .w_full()
                .max_w(rems(49.))
                .gap_2()
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(div().text_lg().font_semibold().child(tr("picker-title")))
                                .child(crate::ui::count_badge(self.saved.len(), cx)),
                        )
                        .child(div().flex_1())
                        .children(local)
                        .child(create),
                )
                .child(
                    Input::new(&self.search)
                        .id("picker-search")
                        .aria_label(tr("picker-search"))
                        .disabled(self.has_selection())
                        .prefix(Icon::new(Glyph::Search).small())
                        .cleanable(true),
                )
                .when(self.visible.is_empty(), |body| {
                    body.child(
                        div()
                            .id("picker-no-matches")
                            .test_support()
                            .role(Role::Status)
                            .aria_label(tr("picker-no-matches"))
                            .p_3()
                            .text_sm()
                            .text_color(theme.muted_foreground)
                            .child(tr("picker-no-matches")),
                    )
                })
                .child(
                    crate::scroll_area::with_vertical_scrollbar(
                        "picker-scroll",
                        &self.rows,
                        list(self.rows.clone(), move |ix, window, cx| {
                            owner.update(cx, |this, cx| this.render_row(ix, window, cx))
                        })
                        .flex_1()
                        .min_h_0(),
                    )
                    .flex_1(),
                ),
        )
        .child(
            div()
                .w_full()
                .border_t_1()
                .border_color(theme.border)
                .pt_2()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_center()
                .gap_2()
                .text_xs()
                .text_color(theme.muted_foreground)
                .children(
                    [
                        ("↑ ↓", "picker-select"),
                        ("↵", "connection-connect"),
                        (if mac { "⌘E" } else { "Ctrl E" }, "connection-edit"),
                        (if mac { "⌘⌫" } else { "Ctrl Del" }, "files-menu-delete"),
                        ("Esc", "picker-clear-close"),
                    ]
                    .map(|(key, action)| {
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(
                                div()
                                    .border_1()
                                    .border_color(theme.border)
                                    .px_1()
                                    .rounded_sm()
                                    .child(key),
                            )
                            .child(tr(action))
                    }),
                ),
        )
    }
}

#[cfg(test)]
mod tests;
