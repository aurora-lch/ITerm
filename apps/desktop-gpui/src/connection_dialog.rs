use gpui_kit::{
    App, Context, Entity, EventEmitter, SharedString, Subscription, Task, TestSupportExt, Window,
    component::{
        ActiveTheme, Disableable, IndexPath,
        button::ButtonVariants,
        checkbox::Checkbox,
        dialog::DialogFooter,
        form::{Field, Form},
        input::{Input, InputEvent, InputState},
        scroll::ScrollableElement,
        select::{Select, SelectEvent, SelectItem, SelectState},
    },
    div,
    prelude::*,
    rems,
};
use iterm_core::ssh::{HostKeyDecision, SshConfig};
use uuid::Uuid;

use crate::{
    connection::{ConnectRequest, ConnectionForm, connection_address},
    i18n::{tr, tr_args},
    saved_connections::{ConnectionStore, SavedConnection},
    session::HostKeyConfirmation,
};

pub enum DialogEvent {
    Submit,
    Cancel,
}

#[derive(Clone)]
struct ProfileChoice {
    id: Option<Uuid>,
    title: SharedString,
}

impl SelectItem for ProfileChoice {
    type Value = Option<Uuid>;

    fn render(&self, _: &mut Window, _: &mut App) -> impl IntoElement {
        div().w_full().cursor_pointer().child(self.title())
    }

    fn value(&self) -> &Self::Value {
        &self.id
    }

    fn title(&self) -> SharedString {
        self.title.clone()
    }
}

impl ProfileChoice {
    fn new_connection() -> Self {
        Self {
            id: None,
            title: tr("connection-new").into(),
        }
    }
}

pub struct ConnectionDialog {
    host: Entity<InputState>,
    port: Entity<InputState>,
    username: Entity<InputState>,
    password: Entity<InputState>,
    fingerprint: Entity<InputState>,
    name: Entity<InputState>,
    picker: Entity<SelectState<Vec<ProfileChoice>>>,
    store: Option<ConnectionStore>,
    profiles: Vec<SavedConnection>,
    selected: Option<Uuid>,
    save_connection: bool,
    remember_password: bool,
    storage_error: Option<String>,
    loading_profiles: Option<Task<()>>,
    preparing_connection: Option<Task<()>>,
    pub request: Option<ConnectRequest>,
    pub host_key: Option<HostKeyConfirmation>,
    pub busy: bool,
    pub error: Option<String>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<DialogEvent> for ConnectionDialog {}

impl ConnectionDialog {
    pub fn new(
        store: Result<ConnectionStore, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let host =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("connection-host-placeholder")));
        let port = cx.new(|cx| InputState::new(window, cx).default_value("22"));
        let username =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("connection-username")));
        let password = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .placeholder(tr("connection-password"))
        });
        let fingerprint = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr("connection-fingerprint-placeholder"))
        });
        let name =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("connection-name-placeholder")));
        let picker = cx.new(|cx| {
            SelectState::new(
                vec![ProfileChoice::new_connection()],
                Some(IndexPath::new(0)),
                window,
                cx,
            )
        });
        let mut subscriptions: Vec<_> = [&host, &port, &username, &password, &fingerprint, &name]
            .into_iter()
            .map(|field| {
                cx.subscribe_in(field, window, |this, _, event, window, cx| {
                    if matches!(event, InputEvent::PressEnter { .. }) {
                        this.submit(window, cx);
                    }
                })
            })
            .collect();
        subscriptions.push(
            cx.subscribe_in(&picker, window, |this, _, event, window, cx| {
                let SelectEvent::Confirm(id) = event;
                this.select_profile(id.flatten(), window, cx);
            }),
        );

        let (store, storage_error) = match store {
            Ok(store) => (Some(store), None),
            Err(error) => (None, Some(error)),
        };
        let loading_profiles = store.clone().map(|store| {
            cx.spawn_in(window, async move |this, cx| {
                let profiles = cx
                    .background_executor()
                    .spawn(async move { store.list() })
                    .await;
                let _ = cx.update(|window, cx| {
                    this.update(cx, |this, cx| {
                        this.loading_profiles = None;
                        match profiles {
                            Ok(profiles) => {
                                this.profiles = profiles;
                                this.update_picker(window, cx);
                            }
                            Err(error) => this.storage_error = Some(error),
                        }
                        cx.notify();
                    })
                });
            })
        });

        Self {
            host,
            port,
            username,
            password,
            fingerprint,
            name,
            picker,
            store,
            profiles: Vec::new(),
            selected: None,
            save_connection: false,
            remember_password: false,
            storage_error,
            loading_profiles,
            preparing_connection: None,
            request: None,
            host_key: None,
            busy: false,
            error: None,
            _subscriptions: subscriptions,
        }
    }

    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.host.update(cx, |field, cx| field.focus(window, cx));
    }

    fn clear_password(&self, window: &mut Window, cx: &mut Context<Self>) {
        // set_value also clears the input's undo history.
        self.password
            .update(cx, |field, cx| field.set_value("", window, cx));
    }

    pub fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.loading_profiles = None;
        self.preparing_connection = None;
        self.request = None;
        self.clear_password(window, cx);
    }

    fn select_profile(&mut self, id: Option<Uuid>, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || self.selected == id {
            return;
        }

        self.preparing_connection = None;
        self.clear_password(window, cx);
        self.selected = id;
        self.error = None;
        self.save_connection = self.selected_profile().is_some();
        let profile = self.selected_profile();
        let remember_password = profile.is_some_and(|profile| profile.remember_password);
        let fields = [
            (
                &self.host,
                profile.map_or("", |p| p.host.as_str()).to_owned(),
            ),
            (&self.port, profile.map_or(22, |p| p.port).to_string()),
            (
                &self.username,
                profile.map_or("", |p| p.username.as_str()).to_owned(),
            ),
            (
                &self.fingerprint,
                profile.map_or("", |p| p.fingerprint.as_str()).to_owned(),
            ),
            (
                &self.name,
                profile.map_or("", |p| p.name.as_str()).to_owned(),
            ),
        ];
        self.remember_password = remember_password;
        for (input, value) in fields {
            input.update(cx, |field, cx| field.set_value(value, window, cx));
        }
        self.update_password_hint(window, cx);
        cx.notify();
    }

    fn selected_profile(&self) -> Option<&SavedConnection> {
        self.selected
            .and_then(|id| self.profiles.iter().find(|profile| profile.id == id))
    }

    fn update_password_hint(&self, window: &mut Window, cx: &mut Context<Self>) {
        let placeholder = if self
            .selected_profile()
            .is_some_and(|profile| profile.remember_password)
        {
            tr("connection-saved-password-hint")
        } else {
            tr("connection-password")
        };
        self.password.update(cx, |field, cx| {
            field.set_placeholder(placeholder, window, cx)
        });
    }

    fn update_picker(&self, window: &mut Window, cx: &mut Context<Self>) {
        let mut options = vec![ProfileChoice::new_connection()];
        options.extend(self.profiles.iter().map(|profile| {
            let address = connection_address(&profile.username, &profile.host, profile.port);
            let name = profile.name.trim();
            let title = if name.is_empty() || name == address {
                address
            } else {
                tr_args(
                    "connection-profile-title",
                    &[("name", name), ("address", &address)],
                )
            };
            ProfileChoice {
                id: Some(profile.id),
                title: title.into(),
            }
        }));
        self.picker.update(cx, |picker, cx| {
            picker.set_items(options, window, cx);
            picker.set_selected_value(&self.selected, window, cx);
        });
    }

    pub fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || self.preparing_connection.is_some() {
            return;
        }
        let form = ConnectionForm {
            host: self.host.read(cx).value().to_string(),
            port: self.port.read(cx).value().to_string(),
            username: self.username.read(cx).value().to_string(),
            password: self.password.read(cx).value().to_string(),
            fingerprint: self.fingerprint.read(cx).value().to_string(),
        };
        let known_hosts = std::env::home_dir().map(|home| home.join(".ssh").join("known_hosts"));
        let selected = self.selected_profile();
        let lookup_password =
            form.password.is_empty() && selected.is_some_and(|profile| profile.remember_password);
        if !self.save_connection && !lookup_password {
            self.finish_submission(form.connect_request(known_hosts), window, cx);
            return;
        }

        let config = match form.ssh_config(known_hosts) {
            Ok(config) => config,
            Err(error) => {
                self.finish_submission(Err(error), window, cx);
                return;
            }
        };
        let fingerprint = form.fingerprint.trim();
        let same_target = selected.filter(|profile| match_target(profile, &config, fingerprint));
        let password_source = same_target.filter(|_| lookup_password).cloned();
        if form.password.is_empty() && password_source.is_none() {
            self.finish_submission(Err(tr("connection-enter-password")), window, cx);
            return;
        }

        let profile_to_save = if self.save_connection {
            let name = self.name.read(cx).value();
            let name = name.trim();
            let profile = SavedConnection {
                id: same_target.map_or_else(Uuid::new_v4, |profile| profile.id),
                name: if name.is_empty() {
                    connection_address(&config.username, &config.host, config.port)
                } else {
                    name.to_owned()
                },
                host: config.host.clone(),
                port: config.port,
                username: config.username.clone(),
                fingerprint: fingerprint.to_owned(),
                remember_password: self.remember_password,
            };
            // An unchanged profile needs a write only when the user supplied
            // a replacement for its remembered password.
            (same_target != Some(&profile)
                || (profile.remember_password && !form.password.is_empty()))
            .then_some(profile)
        } else {
            None
        };
        let Some(store) = self.store.clone() else {
            self.finish_submission(Err(tr("connection-storage-unavailable")), window, cx);
            return;
        };
        let previous = same_target.cloned();
        let password_was_typed = !form.password.is_empty();

        self.error = None;
        self.preparing_connection = Some(cx.spawn_in(window, async move |this, cx| {
            let prepared = async {
                let mut password = form.password;
                if let Some(source) = password_source {
                    let store = store.clone();
                    password = cx
                        .background_executor()
                        .spawn(async move { store.password(&source) })
                        .await
                        .map_err(|error| {
                            tr_args("connection-password-retry", &[("error", &error)])
                        })?
                        .ok_or_else(|| tr("connection-password-missing"))?;
                }
                if password.is_empty() {
                    return Err(tr("connection-enter-password"));
                }
                let (password, profile) = if let Some(profile) = profile_to_save {
                    cx.background_executor()
                        .spawn(async move {
                            let replacement = (profile.remember_password && password_was_typed)
                                .then_some(password.as_str());
                            store.save_edit(&profile, previous.as_ref(), replacement)?;
                            Ok::<_, String>((password, Some(profile)))
                        })
                        .await?
                } else {
                    (password, None)
                };
                let request = ConnectRequest::with_password(config, password)?;
                Ok((request, profile))
            }
            .await;

            let _ = cx.update(|window, cx| {
                this.update(cx, |this, cx| {
                    this.preparing_connection = None;
                    let request = prepared.map(|(request, profile)| {
                        if let Some(profile) = profile {
                            this.selected = Some(profile.id);
                            if let Some(saved) = this
                                .profiles
                                .iter_mut()
                                .find(|saved| saved.id == profile.id)
                            {
                                *saved = profile;
                            } else {
                                this.profiles.push(profile);
                            }
                            this.storage_error = None;
                            this.update_picker(window, cx);
                            this.update_password_hint(window, cx);
                        }
                        request
                    });
                    this.finish_submission(request, window, cx);
                })
            });
        }));
        cx.notify();
    }

    fn finish_submission(
        &mut self,
        request: Result<ConnectRequest, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match request {
            Ok(request) => {
                self.clear_password(window, cx);
                self.error = None;
                self.busy = true;
                self.request = Some(request);
                cx.emit(DialogEvent::Submit);
            }
            Err(error) => self.error = Some(error),
        }
        cx.notify();
    }

    pub fn footer(form: &Entity<Self>, cx: &App) -> impl IntoElement + use<> {
        let dialog = form.read(cx);
        if dialog.host_key.is_some() {
            let choice = |id: &'static str, label: String, decision| {
                let form = form.clone();
                crate::ui::button(id, true)
                    .label(label)
                    .on_click(move |_, _, cx| {
                        form.update(cx, |form, cx| {
                            if let Some(prompt) = form.host_key.take() {
                                let _ = prompt.reply.try_send(decision);
                                cx.notify();
                            }
                        });
                    })
            };
            return div().child(
                DialogFooter::new()
                    .child(choice(
                        "reject-key",
                        tr("connection-reject"),
                        HostKeyDecision::Reject,
                    ))
                    .child(choice(
                        "accept-once",
                        tr("connection-accept-once"),
                        HostKeyDecision::AcceptOnce,
                    ))
                    .child(choice(
                        "save-key",
                        tr("connection-accept-save"),
                        HostKeyDecision::AcceptAndStore,
                    )),
            );
        }
        let busy = dialog.busy || dialog.preparing_connection.is_some();
        let connect_label = if dialog.busy {
            tr("connection-connecting")
        } else if busy {
            tr("connection-preparing")
        } else {
            tr("connection-connect")
        };
        let cancel = form.clone();
        let connect = form.clone();
        div()
            .flex()
            .flex_col()
            .gap_2()
            .when_some(dialog.error.clone(), |view, error| {
                view.child(
                    div().h_auto().max_h_16().overflow_y_scrollbar().child(
                        div()
                            .id("connection-error")
                            .role(gpui_kit::Role::Alert)
                            .aria_label(error.clone())
                            .text_sm()
                            .text_color(cx.theme().danger)
                            .child(error)
                            .test_support(),
                    ),
                )
            })
            .child(
                DialogFooter::new()
                    .child(
                        crate::ui::button("cancel-connection", true)
                            .label(tr("connection-cancel"))
                            .ghost()
                            .on_click(move |_, _, cx| {
                                cancel.update(cx, |_, cx| cx.emit(DialogEvent::Cancel));
                            }),
                    )
                    .child(
                        crate::ui::button("connect-ssh", !busy)
                            .label(connect_label)
                            .primary()
                            .on_click(move |_, window, cx| {
                                connect.update(cx, |this, cx| this.submit(window, cx));
                            }),
                    ),
            )
    }
}

fn match_target(profile: &SavedConnection, config: &SshConfig, fingerprint: &str) -> bool {
    profile.host == config.host
        && profile.port == config.port
        && profile.username == config.username
        && profile.fingerprint == fingerprint
}

impl Render for ConnectionDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let busy = self.busy || self.preparing_connection.is_some();
        if let Some(prompt) = &self.host_key {
            let key = &prompt.key;
            return div()
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .child(tr("connection-verify-host")),
                )
                .child(tr_args(
                    "connection-server-address",
                    &[("host", &key.host), ("port", &key.port.to_string())],
                ))
                .child(tr_args(
                    "connection-key-algorithm",
                    &[("algorithm", &key.algorithm)],
                ))
                .child(
                    div()
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_sm()
                        .child(key.fingerprint.clone()),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(tr("connection-verify-hint")),
                );
        }
        let field = |id: &'static str, input: &Entity<InputState>| {
            let label = tr(id);
            Field::new()
                .label(label.clone())
                .min_w_0()
                .child(Input::new(input).id(id).aria_label(label).disabled(busy))
        };
        let profile_enabled = !self.busy && !self.profiles.is_empty();
        let can_save = !busy && self.store.is_some() && self.loading_profiles.is_none();
        let can_remember = !busy && self.save_connection;
        let profile = Field::new()
            .min_w_0()
            .label(tr("connection-saved-profile"))
            .col_span(if self.save_connection { 2 } else { 4 })
            .child(
                Select::new(&self.picker)
                    .id("connection-profile")
                    .accessibility_label(tr("connection-saved-profile"))
                    .menu_max_h(rems(10.))
                    .cursor(crate::ui::action_cursor(profile_enabled))
                    .disabled(!profile_enabled),
            )
            .when_some(self.storage_error.clone(), |field, error| {
                field.description_fn(move |_, cx| {
                    div()
                        .id("connection-storage-error")
                        .role(gpui_kit::Role::Alert)
                        .aria_label(error.clone())
                        .text_color(cx.theme().danger)
                        .child(error.clone())
                })
            });
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                Form::new()
                    .columns(4)
                    .gap_x_3()
                    .gap_y_2()
                    .child(profile)
                    .when(self.save_connection, |form| {
                        form.child(field("connection-display-name", &self.name).col_span(2))
                    })
                    .child(field("connection-host", &self.host).col_span(3))
                    .child(field("connection-port", &self.port))
                    .child(field("connection-username", &self.username).col_span(2))
                    .child(field("connection-password", &self.password).col_span(2))
                    .child(
                        field("connection-fingerprint", &self.fingerprint)
                            .col_span(4)
                            .description(tr("connection-known-hosts-hint")),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_x_4()
                    .gap_y_2()
                    .child(
                        Checkbox::new("save-connection")
                            .label(tr("connection-save"))
                            .checked(self.save_connection)
                            .cursor(crate::ui::action_cursor(can_save))
                            .disabled(!can_save)
                            .on_change(cx.listener(|this, checked, _, cx| {
                                this.save_connection = *checked;
                                cx.notify();
                            })),
                    )
                    .child(
                        Checkbox::new("remember-password")
                            .label(tr("connection-remember-password"))
                            .checked(self.save_connection && self.remember_password)
                            .cursor(crate::ui::action_cursor(can_remember))
                            .disabled(!can_remember)
                            .on_change(cx.listener(|this, checked, _, cx| {
                                this.remember_password = *checked;
                                cx.notify();
                            })),
                    ),
            )
            .when(self.save_connection, |view| {
                view.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(tr("connection-save-hint")),
                )
            })
    }
}

#[cfg(test)]
mod tests;
