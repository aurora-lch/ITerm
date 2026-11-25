use gpui_kit::{
    App, Context, Entity, EventEmitter, PathPromptOptions, SharedString, Subscription, Task,
    TestSupportExt, Window,
    component::{
        ActiveTheme, Disableable, IndexPath,
        button::ButtonVariants,
        checkbox::Checkbox,
        form::{Field, Form},
        input::{Input, InputEvent, InputState},
        scroll::ScrollableElement,
        select::{Select, SelectEvent, SelectItem, SelectState},
    },
    div,
    prelude::*,
    rems,
};
use iterm_core::ssh::{Authentication, HostKeyDecision, SshConfig};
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
    secret: Entity<InputState>,
    private_key: Entity<InputState>,
    use_private_key: bool,
    choosing_key: Option<Task<()>>,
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
        let secret = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .placeholder(tr("connection-password"))
        });
        let private_key = cx.new(|cx| InputState::new(window, cx));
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
        let mut subscriptions: Vec<_> = [
            &host,
            &port,
            &username,
            &secret,
            &private_key,
            &fingerprint,
            &name,
        ]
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
            secret,
            private_key,
            use_private_key: false,
            choosing_key: None,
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

    pub fn display_name(&self, cx: &App) -> String {
        self.name.read(cx).value().trim().to_owned()
    }

    fn clear_secret(&self, window: &mut Window, cx: &mut Context<Self>) {
        // set_value also clears the input's undo history.
        self.secret
            .update(cx, |field, cx| field.set_value("", window, cx));
    }

    pub fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.loading_profiles = None;
        self.choosing_key = None;
        self.preparing_connection = None;
        self.request = None;
        self.clear_secret(window, cx);
    }

    fn select_profile(&mut self, id: Option<Uuid>, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || self.selected == id {
            return;
        }

        self.choosing_key = None;
        self.preparing_connection = None;
        self.clear_secret(window, cx);
        self.selected = id;
        self.error = None;
        self.save_connection = self.selected_profile().is_some();
        let profile = self.selected_profile();
        let remember_password = profile.is_some_and(SavedConnection::remembers_password);
        let use_private_key = profile.is_some_and(|profile| profile.private_key.is_some());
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
                &self.private_key,
                profile
                    .and_then(|p| p.private_key.clone())
                    .unwrap_or_default(),
            ),
            (
                &self.name,
                profile.map_or("", |p| p.name.as_str()).to_owned(),
            ),
        ];
        self.use_private_key = use_private_key;
        self.remember_password = remember_password;
        for (input, value) in fields {
            input.update(cx, |field, cx| field.set_value(value, window, cx));
        }
        self.update_secret_hint(window, cx);
        cx.notify();
    }

    fn selected_profile(&self) -> Option<&SavedConnection> {
        self.selected
            .and_then(|id| self.profiles.iter().find(|profile| profile.id == id))
    }

    fn update_secret_hint(&self, window: &mut Window, cx: &mut Context<Self>) {
        let placeholder = if self.use_private_key {
            tr("connection-passphrase")
        } else if self
            .selected_profile()
            .is_some_and(SavedConnection::remembers_password)
        {
            tr("connection-saved-password-hint")
        } else {
            tr("connection-password")
        };
        self.secret.update(cx, |field, cx| {
            field.set_placeholder(placeholder, window, cx)
        });
    }

    fn set_use_private_key(&mut self, enabled: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.use_private_key = enabled;
        self.choosing_key = None;
        self.error = None;
        self.clear_secret(window, cx);
        self.update_secret_hint(window, cx);
        cx.notify();
    }

    fn choose_private_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(tr("connection-choose-private-key").into()),
        });
        self.choosing_key = Some(cx.spawn_in(window, async move |this, cx| {
            let selection = picker.await.unwrap_or_else(|error| Err(error.into()));
            let _ = this.update_in(cx, |this, window, cx| {
                this.choosing_key = None;
                match selection {
                    Ok(paths) => {
                        if let Some(path) = paths.and_then(|paths| paths.into_iter().next()) {
                            if let Some(path) = path.to_str() {
                                this.private_key.update(cx, |input, cx| {
                                    input.set_value(path.to_owned(), window, cx)
                                });
                                this.error = None;
                            } else {
                                this.error = Some(tr("connection-private-key-encoding"));
                            }
                        }
                    }
                    Err(error) => {
                        this.error = Some(tr_args(
                            "connection-key-picker-error",
                            &[("error", &error.to_string())],
                        ))
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn update_picker(&self, window: &mut Window, cx: &mut Context<Self>) {
        let mut options = vec![ProfileChoice::new_connection()];
        options.extend(self.profiles.iter().map(|profile| ProfileChoice {
            id: Some(profile.id),
            title: profile.list_title().into(),
        }));
        self.picker.update(cx, |picker, cx| {
            picker.set_items(options, window, cx);
            picker.set_selected_value(&self.selected, window, cx);
        });
    }

    fn pending(&self) -> bool {
        self.busy || self.preparing_connection.is_some() || self.choosing_key.is_some()
    }

    pub fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.pending() {
            return;
        }
        let form = ConnectionForm {
            host: self.host.read(cx).value().to_string(),
            port: self.port.read(cx).value().to_string(),
            username: self.username.read(cx).value().to_string(),
            secret: self.secret.read(cx).value().to_string(),
            private_key: self
                .use_private_key
                .then(|| self.private_key.read(cx).value().to_string()),
            fingerprint: self.fingerprint.read(cx).value().to_string(),
        };
        let known_hosts = crate::connection::known_hosts();
        let selected = self.selected_profile();
        let lookup_password = form.private_key.is_none()
            && form.secret.is_empty()
            && selected.is_some_and(SavedConnection::remembers_password);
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
        if form.private_key.is_none() && form.secret.is_empty() && password_source.is_none() {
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
                private_key: form.private_key.clone(),
                remember_password: !self.use_private_key && self.remember_password,
            };
            // An unchanged profile needs a write only when the user supplied
            // a replacement for its remembered password.
            (same_target != Some(&profile)
                || (profile.remember_password && !form.secret.is_empty()))
            .then_some(profile)
        } else {
            None
        };
        let Some(store) = self.store.clone() else {
            self.finish_submission(Err(tr("connection-storage-unavailable")), window, cx);
            return;
        };
        let previous = same_target.cloned();
        let password_was_typed = !form.secret.is_empty();

        self.error = None;
        self.preparing_connection = Some(cx.spawn_in(window, async move |this, cx| {
            let prepared = cx
                .background_executor()
                .spawn(async move {
                    let secret = match password_source {
                        Some(source) => store.connection_password(&source)?,
                        None => form.secret,
                    };
                    let request = ConnectRequest::new(config, form.private_key.as_deref(), secret)?;
                    if let Some(profile) = &profile_to_save {
                        let replacement = match &request.auth {
                            Authentication::Password(password)
                                if profile.remembers_password() && password_was_typed =>
                            {
                                Some(password.as_str())
                            }
                            _ => None,
                        };
                        store.save_edit(profile, previous.as_ref(), replacement)?;
                    }
                    Ok::<_, String>((request, profile_to_save))
                })
                .await;

            let _ = cx.update(|window, cx| {
                this.update(cx, |this, cx| {
                    this.preparing_connection = None;
                    let request = prepared.map(|(request, profile)| {
                        if let Some(profile) = profile {
                            this.selected = Some(profile.id);
                            this.remember_password = profile.remembers_password();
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
                            this.update_secret_hint(window, cx);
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
                self.clear_secret(window, cx);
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
            return div().child(host_key_actions(form, |form| form.host_key.take()));
        }
        let busy = dialog.pending();
        let connect_label = if dialog.busy {
            tr("connection-connecting")
        } else if dialog.preparing_connection.is_some() {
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
            .child(crate::ui::dialog_footer([
                crate::ui::button("cancel-connection", true)
                    .label(tr("connection-cancel"))
                    .ghost()
                    .on_click(move |_, _, cx| {
                        cancel.update(cx, |_, cx| cx.emit(DialogEvent::Cancel));
                    }),
                crate::ui::button("connect-ssh", !busy)
                    .label(connect_label)
                    .primary()
                    .on_click(move |_, window, cx| {
                        connect.update(cx, |this, cx| this.submit(window, cx));
                    }),
            ]))
    }
}

pub(crate) fn host_key_details(prompt: &HostKeyConfirmation, cx: &App) -> gpui_kit::Div {
    let key = &prompt.key;
    div()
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
        )
}

pub(crate) fn host_key_actions<V: 'static>(
    view: &Entity<V>,
    take: fn(&mut V) -> Option<HostKeyConfirmation>,
) -> impl IntoElement + use<V> {
    let choice = |id: &'static str, label: String, decision| {
        let view = view.clone();
        crate::ui::button(id, true)
            .label(label)
            .on_click(move |_, _, cx| {
                view.update(cx, |view, cx| {
                    if let Some(prompt) = take(view) {
                        let _ = prompt.reply.try_send(decision);
                        cx.notify();
                    }
                });
            })
    };
    crate::ui::dialog_footer([
        choice(
            "reject-key",
            tr("connection-reject"),
            HostKeyDecision::Reject,
        ),
        choice(
            "accept-once",
            tr("connection-accept-once"),
            HostKeyDecision::AcceptOnce,
        ),
        choice(
            "save-key",
            tr("connection-accept-save"),
            HostKeyDecision::AcceptAndStore,
        ),
    ])
}

fn match_target(profile: &SavedConnection, config: &SshConfig, fingerprint: &str) -> bool {
    profile.host == config.host
        && profile.port == config.port
        && profile.username == config.username
        && profile.fingerprint == fingerprint
}

impl Render for ConnectionDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let busy = self.pending();
        if let Some(prompt) = &self.host_key {
            return host_key_details(prompt, cx);
        }
        let input = |id: &'static str, state: &Entity<InputState>| {
            Input::new(state).id(id).aria_label(tr(id)).disabled(busy)
        };
        let field = |id: &'static str, state: &Entity<InputState>| {
            Field::new().min_w_0().label(tr(id)).child(input(id, state))
        };
        let private_key_field = || {
            let choose = crate::ui::button("connection-choose-private-key", !busy)
                .label(tr("connection-choose-private-key"))
                .on_click(cx.listener(|this, _, window, cx| this.choose_private_key(window, cx)));
            let path = input("connection-private-key", &self.private_key);
            Field::new()
                .min_w_0()
                .col_span(4)
                .label(tr("connection-private-key"))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(div().min_w_0().flex_1().child(path))
                        .child(choose),
                )
        };
        let secret_label = if self.use_private_key {
            "connection-passphrase"
        } else {
            "connection-password"
        };
        let form = cx.entity();
        let use_private_key = self.use_private_key;
        let credential = field(secret_label, &self.secret)
            .col_span(2)
            .label_fn(move |_, _| {
                let form = form.clone();
                let toggle = Checkbox::new("connection-use-private-key")
                    .gap_1()
                    .label(tr("connection-use-private-key"))
                    .checked(use_private_key)
                    .cursor(crate::ui::action_cursor(!busy))
                    .disabled(busy)
                    .on_change(move |checked, window, cx| {
                        form.update(cx, |form, cx| {
                            form.set_use_private_key(*checked, window, cx)
                        });
                    });
                div()
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .gap_x_1()
                    .child(tr(secret_label))
                    .child(toggle)
            });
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
                    .child(credential)
                    .when(self.use_private_key, |form| form.child(private_key_field()))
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
                    .when(!self.use_private_key, |view| {
                        view.child(
                            Checkbox::new("remember-password")
                                .label(tr("connection-remember-password"))
                                .checked(self.save_connection && self.remember_password)
                                .cursor(crate::ui::action_cursor(can_remember))
                                .disabled(!can_remember)
                                .on_change(cx.listener(|this, checked, _, cx| {
                                    this.remember_password = *checked;
                                    cx.notify();
                                })),
                        )
                    }),
            )
            .when(self.save_connection, |view| {
                view.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(tr(if self.use_private_key {
                            "connection-save-key-hint"
                        } else if cfg!(windows) {
                            "connection-save-hint-windows"
                        } else {
                            "connection-save-hint"
                        })),
                )
            })
    }
}

#[cfg(test)]
mod tests;
