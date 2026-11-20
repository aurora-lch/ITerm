use gpui_kit::{
    App, Context, Entity, EventEmitter, SharedString, Subscription, Task, Window,
    component::{
        Disableable, IndexPath, Sizable,
        button::{Button, ButtonVariants},
        checkbox::Checkbox,
        dialog::DialogFooter,
        input::{Input, InputEvent, InputState},
        select::{Select, SelectEvent, SelectItem, SelectState},
    },
    div,
    prelude::*,
    px, rgb,
};
use iterm_core::ssh::{HostKeyDecision, SshConfig};
use uuid::Uuid;

use crate::{
    connection::{ConnectRequest, ConnectionForm},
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
            title: "New connection".into(),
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
        let host = cx.new(|cx| InputState::new(window, cx).placeholder("Hostname or IP address"));
        let port = cx.new(|cx| InputState::new(window, cx).default_value("22"));
        let username = cx.new(|cx| InputState::new(window, cx).placeholder("Username"));
        let password = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .placeholder("Password")
        });
        let fingerprint =
            cx.new(|cx| InputState::new(window, cx).placeholder("SHA256:… (optional)"));
        let name =
            cx.new(|cx| InputState::new(window, cx).placeholder("Defaults to user@host:port"));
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
            "Saved if details match"
        } else {
            "Password"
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
                format!("{name} · {address}")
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
            self.finish_submission(Err("Enter a password.".into()), window, cx);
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
            self.finish_submission(Err("Saved connections are unavailable.".into()), window, cx);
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
                            format!(
                                "Could not use saved password. {error} Enter a password to retry."
                            )
                        })?
                        .ok_or("Saved password unavailable. Enter a password.")?;
                }
                if password.is_empty() {
                    return Err("Enter a password.".to_owned());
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
            let choice = |id: &'static str, label: &'static str, decision| {
                let form = form.clone();
                Button::new(id).label(label).on_click(move |_, _, cx| {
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
                    .child(choice("reject-key", "Reject", HostKeyDecision::Reject))
                    .child(choice(
                        "accept-once",
                        "Accept once",
                        HostKeyDecision::AcceptOnce,
                    ))
                    .child(choice(
                        "save-key",
                        "Accept and save",
                        HostKeyDecision::AcceptAndStore,
                    )),
            );
        }
        let busy = dialog.busy || dialog.preparing_connection.is_some();
        let connect_label = if dialog.busy {
            "Connecting…"
        } else if busy {
            "Preparing…"
        } else {
            "Connect"
        };
        let cancel = form.clone();
        let connect = form.clone();
        div()
            .flex()
            .flex_col()
            .gap_2()
            .when_some(dialog.error.clone(), |view, error| {
                view.child(div().text_sm().text_color(rgb(0xed8796)).child(error))
            })
            .child(
                DialogFooter::new()
                    .child(
                        Button::new("cancel-connection")
                            .label("Cancel")
                            .ghost()
                            .on_click(move |_, _, cx| {
                                cancel.update(cx, |_, cx| cx.emit(DialogEvent::Cancel));
                            }),
                    )
                    .child(
                        Button::new("connect-ssh")
                            .label(connect_label)
                            .primary()
                            .disabled(busy)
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

fn connection_address(username: &str, host: &str, port: u16) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("{username}@[{host}]:{port}")
    } else {
        format!("{username}@{host}:{port}")
    }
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
                .child("Verify this server’s host key")
                .child(format!("Host: {}   Port: {}", key.host, key.port))
                .child(format!("Algorithm: {}", key.algorithm))
                .child(key.fingerprint.clone())
                .child("Check this fingerprint with the server administrator. Accept and save adds the key to ~/.ssh/known_hosts.");
        }
        let field = |label: &'static str, input: &Entity<InputState>, index| {
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(div().text_sm().child(label))
                .child(
                    Input::new(input)
                        .small()
                        .aria_label(label)
                        .tab_index(index)
                        .disabled(busy),
                )
        };
        let hint = |text: &'static str| div().text_xs().text_color(rgb(0x9098aa)).child(text);
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .gap_3()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(div().text_sm().child("Saved connection"))
                            .child(
                                Select::new(&self.picker)
                                    .id("connection-profile")
                                    .accessibility_label("Saved connection")
                                    .small()
                                    .menu_max_h(px(160.))
                                    .disabled(self.busy || self.profiles.is_empty()),
                            ),
                    )
                    .when(self.save_connection, |row| {
                        row.child(div().flex_1().min_w_0().child(field("Display name", &self.name, 1)))
                    }),
            )
            .when_some(self.storage_error.clone(), |view, error| {
                view.child(div().text_xs().text_color(rgb(0xed8796)).child(error))
            })
            .child(
                div()
                    .flex()
                    .gap_3()
                    .child(div().flex_1().min_w_0().child(field("Host", &self.host, 2)))
                    .child(div().w(px(90.)).child(field("Port", &self.port, 3))),
            )
            .child(
                div()
                    .flex()
                    .gap_3()
                    .child(div().flex_1().min_w_0().child(field("Username", &self.username, 4)))
                    .child(div().flex_1().min_w_0().child(field("Password", &self.password, 5))),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(field("Host fingerprint", &self.fingerprint, 6))
                    .child(hint("Leave blank to verify with ~/.ssh/known_hosts. You will be asked to verify new host keys.")),
            )
            .child(
                div()
                    .flex()
                    .gap_4()
                    .child(
                        Checkbox::new("save-connection")
                            .label("Save connection")
                            .tab_index(7)
                            .small()
                            .checked(self.save_connection)
                            .disabled(busy || self.store.is_none() || self.loading_profiles.is_some())
                            .on_change(cx.listener(|this, checked, _, cx| {
                                this.save_connection = *checked;
                                cx.notify();
                            })),
                    )
                    .child(
                        Checkbox::new("remember-password")
                            .label("Remember password")
                            .tab_index(8)
                            .small()
                            .checked(self.save_connection && self.remember_password)
                            .disabled(busy || !self.save_connection)
                            .on_change(cx.listener(|this, checked, _, cx| {
                                this.remember_password = *checked;
                                cx.notify();
                            })),
                    ),
            )
            .when(self.save_connection, |view| {
                view.child(hint("Connect saves the profile before dialing. Remembered passwords go in macOS Keychain."))
            })
    }
}

#[cfg(test)]
mod tests;
