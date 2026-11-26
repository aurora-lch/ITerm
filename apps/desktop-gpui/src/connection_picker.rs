use gpui_kit::{
    App, Context, Entity, EventEmitter, FocusHandle, Focusable, KeyDownEvent, Role, Subscription,
    Task, TestSupportExt, Window,
    assets::IconName,
    component::{
        ActiveTheme, Icon, IndexPath, Sizable, StyledExt,
        button::ButtonVariants,
        input::{Input, InputEvent, InputState},
        list::{List, ListDelegate, ListEvent, ListItem, ListState},
        scroll::ScrollableElement,
    },
    div,
    prelude::*,
    rems,
};

use crate::{
    app::NewConnection,
    connection::{ConnectRequest, known_hosts},
    connection_dialog::{DialogEvent, host_key_actions, host_key_details},
    i18n::tr,
    saved_connections::{ConnectionStore, SavedConnection},
    session::HostKeyConfirmation,
};

const CARD_HEIGHT_REM: f32 = 4.25;
const CARD_GAP_REM: f32 = 0.5;

#[derive(Default)]
struct Profiles {
    saved: Vec<SavedConnection>,
    visible: Vec<usize>,
    query: String,
}

impl Profiles {
    fn filter(&mut self) {
        self.visible = self
            .saved
            .iter()
            .enumerate()
            .filter_map(|(index, profile)| {
                (self.query.is_empty()
                    || profile.name.to_lowercase().contains(&self.query)
                    || profile.address().to_lowercase().contains(&self.query))
                .then_some(index)
            })
            .collect();
    }

    fn profile(&self, row: usize) -> Option<&SavedConnection> {
        self.visible.get(row).map(|&index| &self.saved[index])
    }
}

impl ListDelegate for Profiles {
    type Item = ListItem;

    fn items_count(&self, _: usize, _: &App) -> usize {
        self.visible.len()
    }

    fn perform_search(
        &mut self,
        query: &str,
        window: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) -> Task<()> {
        self.query = query.trim().to_lowercase();
        self.filter();
        // ListState selects from the previous frame's rows. When a typo is
        // corrected, that frame can be empty even though the query now matches.
        cx.defer_in(window, |list, window, cx| {
            if list.selected_index().is_none() && !list.delegate().visible.is_empty() {
                list.set_selected_index(Some(IndexPath::default()), window, cx);
                cx.notify();
            }
        });
        Task::ready(())
    }

    fn render_empty(
        &mut self,
        _: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) -> impl IntoElement {
        let message = tr("picker-no-matches");
        div()
            .id("picker-no-matches")
            .test_support()
            .role(Role::Status)
            .aria_label(message.clone())
            .p_3()
            .text_sm()
            .text_color(cx.theme().muted_foreground)
            .child(message)
    }

    fn set_selected_index(
        &mut self,
        _: Option<IndexPath>,
        _: &mut Window,
        _: &mut Context<ListState<Self>>,
    ) {
    }

    fn render_item(
        &mut self,
        ix: IndexPath,
        _: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) -> Option<ListItem> {
        let theme = cx.theme();
        let profile = self.profile(ix.row)?;
        let address = profile.address();
        let name = profile.name.trim();
        let named = !name.is_empty() && name != address;
        let details = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .when(named, |details| {
                details.child(div().font_semibold().truncate().child(name.to_owned()))
            })
            .child(
                div()
                    .truncate()
                    .when(named, |address| {
                        address.text_sm().text_color(theme.muted_foreground)
                    })
                    .child(address),
            );
        Some(
            ListItem::new(format!("profile-{}", profile.id))
                .accessibility_label(profile.list_title())
                .cursor_pointer()
                .h(rems(CARD_HEIGHT_REM))
                .my(rems(CARD_GAP_REM / 2.))
                .px_4()
                .rounded(theme.radius_lg)
                .border_1()
                .border_color(theme.border)
                .bg(theme.group_box)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_3()
                        .child(
                            div()
                                .size_9()
                                .flex_none()
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(theme.radius)
                                .bg(theme.muted)
                                .child(Icon::new(IconName::Server).small()),
                        )
                        .child(details)
                        .child(
                            Icon::new(IconName::ChevronRight)
                                .xsmall()
                                .text_color(theme.muted_foreground),
                        ),
                ),
        )
    }
}

pub(crate) struct ConnectionPicker {
    list: Entity<ListState<Profiles>>,
    secret: Entity<InputState>,
    store: Result<ConnectionStore, String>,
    selected: Option<SavedConnection>,
    loading: Option<Task<()>>,
    preparing: Option<Task<()>>,
    storage_error: Option<String>,
    cancellable: bool,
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
        let list = cx.new(|cx| ListState::new(Profiles::default(), window, cx).searchable(true));
        let secret = cx.new(|cx| InputState::new(window, cx).masked(true));
        let list_events = cx.subscribe_in(&list, window, |this, list, event, window, cx| {
            if let ListEvent::Confirm(ix) = event
                && let Some(profile) = list.read(cx).delegate().profile(ix.row)
            {
                this.choose(profile.clone(), window, cx);
            }
        });
        let input_events = cx.subscribe_in(&secret, window, |this, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.submit_secret(window, cx);
            }
        });
        let mut picker = Self {
            list,
            secret,
            store,
            selected: None,
            loading: None,
            preparing: None,
            storage_error: None,
            cancellable,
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
                this.list.update(cx, |list, cx| {
                    let delegate = list.delegate_mut();
                    delegate.saved = profiles;
                    delegate.filter();
                    list.set_selected_index(None, window, cx);
                    cx.notify();
                });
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
        self.preparing = None;
        self.request = None;
        self.host_key = None;
        self.busy = false;
        self.error = None;
        self.selected = None;
        self.clear_secret(window, cx);
        self.list.update(cx, |list, cx| {
            list.set_selected_index(None, window, cx);
            cx.notify();
        });
        cx.notify();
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
        self.focus(window, cx);
        cx.notify();
    }

    fn submit_secret(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || self.preparing.is_some() {
            return;
        }
        let Some(profile) = &self.selected else {
            return;
        };
        let form = profile.form(self.secret.read(cx).value().to_string());
        self.finish(form.connect_request(known_hosts()), window, cx);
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
                self.clear_secret(window, cx);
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
        if self.busy || self.preparing.is_some() || self.loading.is_some() {
            self.focus.clone()
        } else if self.selected.is_some() {
            self.secret.focus_handle(cx)
        } else if self.list.read(cx).delegate().saved.is_empty() {
            self.create_focus.clone()
        } else {
            self.list.focus_handle(cx)
        }
    }
}

impl Render for ConnectionPicker {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let preparing = self.preparing.is_some();
        let pending = self.busy || preparing;
        let can_cancel = self.cancellable || self.selected.is_some();
        let mut view = div()
            .id("connection-picker")
            .test_support()
            .track_focus(&self.focus)
            .aria_label(tr("picker-title"))
            .size_full()
            .min_h_0()
            .min_w_0()
            .flex()
            .flex_col()
            .p_4()
            .gap_3()
            .when(can_cancel, |view| {
                view.capture_key_down(cx.listener(|_, event: &KeyDownEvent, _, cx| {
                    if event.keystroke.key == "escape" {
                        cx.stop_propagation();
                        cx.emit(DialogEvent::Cancel);
                    }
                }))
            });
        if let Some(prompt) = &self.host_key {
            return view
                .child(host_key_details(prompt, cx))
                .child(host_key_actions(&cx.entity(), |picker| {
                    picker.host_key.take()
                }));
        }
        let status = if self.busy {
            Some(tr("connection-connecting"))
        } else if preparing {
            Some(tr("connection-preparing"))
        } else if self.loading.is_some() {
            Some(tr("picker-loading"))
        } else {
            None
        };
        view = view.when_some(status, |view, status| {
            view.child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(status),
            )
        });
        if let Some(error) = self.error.as_ref().or(self.storage_error.as_ref()) {
            view = view.child(
                div().max_h_24().overflow_y_scrollbar().child(
                    div()
                        .id("picker-error")
                        .role(Role::Alert)
                        .test_support()
                        .aria_label(error.clone())
                        .text_sm()
                        .text_color(cx.theme().danger)
                        .child(error.clone()),
                ),
            );
        }
        if self.storage_error.is_some() && self.store.is_ok() {
            view = view.child(
                crate::ui::button("reload-profiles", true)
                    .self_start()
                    .label(tr("picker-reload"))
                    .on_click(cx.listener(|this, _, window, cx| this.refresh(window, cx))),
            );
        }
        if !pending && self.loading.is_none() {
            let has_profiles = !self.list.read(cx).delegate().saved.is_empty();
            let create = crate::ui::button("create-connection", true)
                .icon(IconName::Plus)
                .label(tr("connection-new"))
                .track_focus(&self.create_focus)
                .on_click(cx.listener(|this, _, window, cx| {
                    this.focus.dispatch_action(&NewConnection, window, cx)
                }));
            view = view.child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .items_center()
                    .when(!has_profiles, |body| body.justify_center())
                    .child(if has_profiles {
                        div()
                            .w_full()
                            .max_w(rems(28.))
                            .h_full()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .child(div().font_semibold().child(tr("picker-title")))
                                    .child(create),
                            )
                            .child(div().flex_1().min_h_0().child(
                                List::new(&self.list).search_placeholder(tr("picker-search")),
                            ))
                    } else {
                        div().child(create.primary())
                    }),
            );
        }
        if let Some(profile) = self.selected.as_ref().filter(|_| !pending) {
            let (id, label) = if profile.private_key.is_some() {
                ("picker-passphrase", tr("connection-passphrase"))
            } else {
                ("picker-password", tr("connection-password"))
            };
            view = view.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(profile.list_title())
                    .child(div().text_sm().child(label.clone()))
                    .child(Input::new(&self.secret).id(id).aria_label(label)),
            );
        }
        if can_cancel {
            view = view.child(
                div()
                    .flex()
                    .flex_wrap()
                    .justify_end()
                    .gap_2()
                    .child(
                        crate::ui::button("cancel-picker", true)
                            .ghost()
                            .label(tr("connection-cancel"))
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(DialogEvent::Cancel))),
                    )
                    .when(self.selected.is_some() && !pending, |actions| {
                        actions.child(
                            crate::ui::button("connect-profile", true)
                                .primary()
                                .label(tr("connection-connect"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.submit_secret(window, cx)
                                })),
                        )
                    }),
            );
        }
        view
    }
}

#[cfg(test)]
mod tests;
