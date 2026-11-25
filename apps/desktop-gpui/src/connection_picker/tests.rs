use super::*;
use gpui_kit::{
    AnyWindowHandle, TestAppContext, WindowOptions,
    test::{TestQueryExt, TestWindowExt},
};
use iterm_core::ssh::Authentication;
use uuid::Uuid;

fn open(
    store: ConnectionStore,
    cx: &mut TestAppContext,
) -> (AnyWindowHandle, Entity<ConnectionPicker>) {
    cx.update(gpui_kit::init);
    let result = cx.update(|cx| {
        gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| ConnectionPicker::new(Ok(store), true, window, cx))
        })
        .unwrap()
    });
    cx.run_until_parked();
    result
}

fn profile(remember_password: bool) -> SavedConnection {
    SavedConnection {
        id: Uuid::new_v4(),
        host: "build.example".into(),
        port: 2200,
        username: "alice".into(),
        fingerprint: "SHA256:abcdefghijklmnopqrstuvwxyz0123456789ABCDEFG".into(),
        name: " Build server ".into(),
        private_key: None,
        remember_password,
    }
}

#[gpui_kit::test]
fn moving_through_profiles_only_connects_on_confirmation(cx: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let store = ConnectionStore::for_test(directory.path().join(".ITerm"));
    let profile = profile(true);
    store.save(&profile, Some("saved secret")).unwrap();
    let (window, picker) = open(store, cx);
    window
        .update(cx, |_, window, cx| {
            picker.update(cx, |picker, cx| picker.focus(window, cx));
            window.render_frame(cx);
            assert!(window.find_by_label(&profile.list_title()).visible());
            window.press("down", cx);
        })
        .unwrap();
    assert!(cx.update(|cx| picker.read(cx).request.is_none()));
    window
        .update(cx, |_, window, cx| window.press("enter", cx))
        .unwrap();
    cx.run_until_parked();
    cx.update(|cx| {
        let picker = picker.read(cx);
        assert_eq!(picker.display_name(cx), "Build server");
        let request = picker.request.as_ref().unwrap();
        assert_eq!(request.config.host, "build.example");
        assert!(
            matches!(&request.auth, Authentication::Password(secret) if secret == "saved secret")
        );
    });
}

#[gpui_kit::test]
fn cards_fit_a_narrow_picker_and_scroll_to_the_create_action(cx: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let store = ConnectionStore::for_test(directory.path().join(".ITerm"));
    let mut first = String::new();
    for index in 0..8 {
        let mut profile = profile(false);
        profile.host = format!("{index}.{}.example", "long-hostname".repeat(4));
        store.save(&profile, None).unwrap();
        if index == 0 {
            first = format!("profile-{}", profile.id);
        }
    }
    let (window, picker) = open(store, cx);
    cx.simulate_window_resize(
        window,
        gpui_kit::size(gpui_kit::px(260.), gpui_kit::px(300.)),
    );
    window
        .update(cx, |_, window, cx| {
            picker.update(cx, |picker, cx| picker.focus(window, cx));
            window.render_frame(cx);
            let pane = window.find("connection-picker").bounds();
            let card = window.find(first).bounds();
            assert!(card.left() > pane.left() && card.right() < pane.right());
            for _ in 0..9 {
                window.press("down", cx);
            }
            let create = window.find("create-connection").bounds();
            assert!(create.top() >= pane.top() && create.bottom() <= pane.bottom());
            assert!(!picker.read(cx).has_selection());
        })
        .unwrap();
}

#[gpui_kit::test]
fn selecting_a_profile_without_a_saved_password_prompts_in_place(cx: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let store = ConnectionStore::for_test(directory.path().join(".ITerm"));
    let profile = profile(false);
    store.save(&profile, None).unwrap();
    let (window, picker) = open(store.clone(), cx);
    let id = format!("profile-{}", profile.id);
    window
        .update(cx, |_, window, cx| {
            window.render_frame(cx);
            window.click(id, cx);
        })
        .unwrap();
    window
        .update(cx, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.find("picker-password").visible());
            assert!(picker.read(cx).request.is_none());
            let password = picker.read(cx).secret.clone();
            password.update(cx, |input, cx| input.set_value(" one-time ", window, cx));
            window.click("connect-profile", cx);
        })
        .unwrap();
    cx.update(|cx| {
        let picker = picker.read(cx);
        let request = picker.request.as_ref().unwrap();
        assert!(
            matches!(&request.auth, Authentication::Password(secret) if secret == " one-time ")
        );
        assert!(picker.secret.read(cx).value().is_empty());
    });
    assert_eq!(store.password(&profile).unwrap(), None);
}

#[gpui_kit::test]
fn key_profile_picker_prompts_for_an_optional_one_time_passphrase(cx: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let store = ConnectionStore::for_test(directory.path().join(".ITerm"));
    let mut profile = profile(false);
    let key_path = directory.path().join("build_key");
    profile.private_key = Some(key_path.to_str().unwrap().into());
    store.save(&profile, None).unwrap();
    let (window, picker) = open(store, cx);
    for passphrase in ["", " key secret "] {
        window
            .update(cx, |_, window, cx| {
                window.render_frame(cx);
                window.click(format!("profile-{}", profile.id), cx);
            })
            .unwrap();
        window
            .update(cx, |_, window, cx| {
                window.render_frame(cx);
                assert!(window.find("picker-passphrase").visible());
                assert!(window.try_find("picker-password").is_none());
                let input = picker.read(cx).secret.clone();
                input.update(cx, |field, cx| field.set_value(passphrase, window, cx));
                window.click("connect-profile", cx);
            })
            .unwrap();
        window
            .update(cx, |_, window, cx| {
                let request = picker.read(cx).request.as_ref().unwrap();
                let Authentication::PrivateKey {
                    path,
                    passphrase: value,
                } = &request.auth
                else {
                    panic!("expected the saved private key");
                };
                assert_eq!(path, &key_path);
                assert_eq!(
                    value.as_deref(),
                    (!passphrase.is_empty()).then_some(passphrase)
                );
                assert!(picker.read(cx).secret.read(cx).value().is_empty());
                picker.update(cx, |picker, cx| picker.dismiss(window, cx));
            })
            .unwrap();
    }
}

#[gpui_kit::test]
fn missing_keychain_entry_keeps_the_profile_available_for_retry(cx: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join(".ITerm");
    let profile = profile(true);
    ConnectionStore::for_test(path.clone())
        .save(&profile, Some("removed later"))
        .unwrap();
    let (window, picker) = open(ConnectionStore::for_test(path), cx);
    window
        .update(cx, |_, window, cx| {
            window.render_frame(cx);
            window.click(format!("profile-{}", profile.id), cx);
        })
        .unwrap();
    cx.run_until_parked();
    window
        .update(cx, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.find("picker-error").visible());
            assert!(window.find("picker-password").visible());
            assert!(window.find(format!("profile-{}", profile.id)).visible());
            assert!(!picker.read(cx).busy);
            assert!(picker.read(cx).request.is_none());
        })
        .unwrap();
}

#[gpui_kit::test]
fn escape_cancels_the_picker_before_submitting_anything(cx: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let store = ConnectionStore::for_test(directory.path().join(".ITerm"));
    let (window, picker) = open(store, cx);
    let cancelled = std::rc::Rc::new(std::cell::Cell::new(0));
    let observed = cancelled.clone();
    let _subscription = cx.update(|cx| {
        cx.subscribe(&picker, move |_, event, _| match event {
            DialogEvent::Submit => panic!("empty picker submitted a request"),
            DialogEvent::Cancel => observed.set(observed.get() + 1),
        })
    });
    window
        .update(cx, |_, window, cx| {
            picker.update(cx, |picker, cx| picker.focus(window, cx));
            window.render_frame(cx);
            window.press("escape", cx);
        })
        .unwrap();
    assert_eq!(cancelled.get(), 1);
}

#[gpui_kit::test]
fn saved_connection_host_key_actions_answer_the_pending_request(cx: &mut TestAppContext) {
    use iterm_core::ssh::{HostKeyDecision, HostKeyPrompt};

    let directory = tempfile::tempdir().unwrap();
    let store = ConnectionStore::for_test(directory.path().join(".ITerm"));
    let (window, picker) = open(store, cx);
    for (button, expected) in [
        ("reject-key", HostKeyDecision::Reject),
        ("accept-once", HostKeyDecision::AcceptOnce),
        ("save-key", HostKeyDecision::AcceptAndStore),
    ] {
        let (reply, result) = async_channel::bounded(1);
        window
            .update(cx, |_, window, cx| {
                picker.update(cx, |picker, cx| {
                    picker.busy = true;
                    picker.host_key = Some(HostKeyConfirmation {
                        key: HostKeyPrompt {
                            host: "build.example".into(),
                            port: 22,
                            algorithm: "ssh-ed25519".into(),
                            fingerprint: "SHA256:test".into(),
                        },
                        reply,
                    });
                    cx.notify();
                });
                window.render_frame(cx);
                window.click(button, cx);
            })
            .unwrap();
        assert_eq!(result.try_recv().unwrap(), expected);
        assert!(cx.update(|cx| picker.read(cx).host_key.is_none()));
    }
}
