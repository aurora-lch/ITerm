use std::path::PathBuf;

use gpui_kit::{
    Context, Entity, EventEmitter, Subscription, Window,
    component::{
        Disableable,
        button::{Button, ButtonVariants},
        input::{Input, InputEvent, InputState},
    },
    div,
    prelude::*,
    px, rgb,
};

use crate::connection::{ConnectRequest, ConnectionForm};

pub enum DialogEvent {
    Submit,
    Cancel,
}

pub struct ConnectionDialog {
    host: Entity<InputState>,
    port: Entity<InputState>,
    username: Entity<InputState>,
    password: Entity<InputState>,
    fingerprint: Entity<InputState>,
    pub request: Option<ConnectRequest>,
    pub busy: bool,
    pub error: Option<String>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<DialogEvent> for ConnectionDialog {}

impl ConnectionDialog {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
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
        let subscriptions = [&host, &port, &username, &password, &fingerprint]
            .into_iter()
            .map(|field| {
                cx.subscribe_in(field, window, |this, _, event, window, cx| {
                    if matches!(event, InputEvent::PressEnter { .. }) {
                        this.submit(window, cx);
                    }
                })
            })
            .collect();
        Self {
            host,
            port,
            username,
            password,
            fingerprint,
            request: None,
            busy: false,
            error: None,
            _subscriptions: subscriptions,
        }
    }

    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.host.update(cx, |field, cx| field.focus(window, cx));
    }

    pub fn clear_password(&self, window: &mut Window, cx: &mut Context<Self>) {
        // set_value also clears the input's undo history.
        self.password
            .update(cx, |field, cx| field.set_value("", window, cx));
    }

    pub fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let form = ConnectionForm {
            host: self.host.read(cx).value().to_string(),
            port: self.port.read(cx).value().to_string(),
            username: self.username.read(cx).value().to_string(),
            password: self.password.read(cx).value().to_string(),
            fingerprint: self.fingerprint.read(cx).value().to_string(),
        };
        let known_hosts =
            std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".ssh/known_hosts"));
        match form.connect_request(known_hosts) {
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
}

impl Render for ConnectionDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let field = |label: &'static str, input: &Entity<InputState>, index| {
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(div().text_sm().child(label))
                .child(
                    Input::new(input)
                        .aria_label(label)
                        .tab_index(index)
                        .disabled(self.busy),
                )
        };
        div().flex().flex_col().gap_4()
            .child(div().text_sm().text_color(rgb(0x9098aa)).child("Open a remote shell. Connection details are never saved."))
            .child(div().flex().gap_3()
                .child(div().flex_1().min_w_0().child(field("Host", &self.host, 0)))
                .child(div().w(px(90.)).child(field("Port", &self.port, 1))))
            .child(field("Username", &self.username, 2))
            .child(field("Password", &self.password, 3))
            .child(field("Host fingerprint", &self.fingerprint, 4))
            .child(div().text_xs().text_color(rgb(0x9098aa)).child("Leave blank to verify with ~/.ssh/known_hosts. Unknown or changed host keys are rejected."))
            .when_some(self.error.clone(), |view, error| view.child(div().text_sm().text_color(rgb(0xed8796)).child(error)))
            .child(div().mt_2().flex().justify_end().gap_2()
                .child(Button::new("cancel-connection").label("Cancel").ghost().on_click(cx.listener(|_, _, _, cx| cx.emit(DialogEvent::Cancel))))
                .child(Button::new("connect-ssh").label(if self.busy { "Connecting…" } else { "Connect" }).primary().disabled(self.busy).on_click(cx.listener(|this, _, window, cx| this.submit(window, cx)))))
    }
}
