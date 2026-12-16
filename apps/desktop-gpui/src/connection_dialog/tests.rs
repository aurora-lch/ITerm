use super::*;
use gpui_kit::{
    AnyWindowHandle, TestAppContext, WindowBounds, WindowOptions, px, size,
    test::{TestQueryExt, TestWindowExt},
};
use iterm_core::ssh::Authentication;

struct EmptyWindow;

impl Render for EmptyWindow {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full()
    }
}

fn open_dialog(
    store: Result<ConnectionStore, String>,
    cx: &mut TestAppContext,
) -> (AnyWindowHandle, Entity<ConnectionDialog>) {
    cx.update(gpui_kit::init);
    let (handle, _) = cx.update(|cx| {
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::centered(None, size(px(640.), px(480.)), cx)),
            ..Default::default()
        };
        gpui_kit::open_window(options, cx, |_, cx| cx.new(|_| EmptyWindow)).unwrap()
    });
    let form = handle
        .update(cx, |_, window, cx| {
            let form = cx.new(|cx| ConnectionDialog::new(store, window, cx));
            let view = form.clone();
            crate::ui::open_dialog(window, cx, "Connect to SSH", move |dialog, _, cx| {
                dialog
                    .centered()
                    .width(px(480.))
                    .child(view.clone())
                    .footer(ConnectionDialog::footer(&view, cx))
            });
            form
        })
        .unwrap();
    cx.run_until_parked();
    (handle, form)
}

fn test_profile(name: &str, host: &str, remember_password: bool) -> SavedConnection {
    SavedConnection {
        id: Uuid::new_v4(),
        name: name.into(),
        host: host.into(),
        port: 2200,
        username: "alice".into(),
        fingerprint: "SHA256:abcdefghijklmnopqrstuvwxyz0123456789ABCDEFG".into(),
        private_key: None,
        remember_password,
    }
}

#[gpui_kit::test]
fn dialog_fades_in_place_on_open_and_close(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_reduce_motion(false));
    let (handle, _) = open_dialog(Err("No saved connections".into()), cx);
    let duration = cx.update(|cx| cx.theme().motion.duration_normal);
    let sample = |cx: &mut TestAppContext| {
        handle
            .update(cx, |_, window, cx| {
                window.render_frame(cx);
                let bounds = window.find("surface").bounds();
                let scaled = bounds.scale(window.scale_factor());
                let opacity = window
                    .painted_quads()
                    .into_iter()
                    .filter(|quad| quad.bounds == scaled)
                    .filter_map(|quad| quad.background.as_solid().map(|color| color.a))
                    .fold(0.0_f32, f32::max);
                (bounds, opacity)
            })
            .unwrap()
    };
    let (bounds, opening) = sample(cx);
    cx.executor().advance_clock(duration / 2);
    let (mid_open, fading_in) = sample(cx);
    assert_eq!(mid_open, bounds);
    assert!(
        opening < fading_in && fading_in < 1.,
        "{opening} -> {fading_in}"
    );
    cx.executor().advance_clock(duration);
    assert_eq!(sample(cx), (bounds, 1.));

    handle
        .update(cx, |_, window, cx| window.click("close", cx))
        .unwrap();
    assert_eq!(sample(cx), (bounds, 1.));
    cx.executor().advance_clock(duration / 2);
    let (mid_close, fading_out) = sample(cx);
    assert_eq!(mid_close, bounds);
    assert!(0. < fading_out && fading_out < 1., "{fading_out}");
    cx.executor().advance_clock(duration);
    cx.run_until_parked();
    handle
        .update(cx, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("surface").is_none());
        })
        .unwrap();
}

#[gpui_kit::test]
fn save_options_and_host_key_verification_expand_independently(cx: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let store = ConnectionStore::for_test(directory.path().to_owned());
    let (handle, _form) = open_dialog(Ok(store), cx);
    cx.simulate_window_resize(handle, size(px(1080.), px(900.)));
    cx.run_until_parked();
    handle
        .update(cx, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("connection-fingerprint").is_none());
            assert!(window.try_find("connection-display-name").is_none());
            assert!(window.try_find("remember-password").is_none());
            let host = window.find("connection-host").bounds();
            window.click("save-connection", cx);
            window.render_frame(cx);
            assert!(window.find("connection-display-name").visible());
            assert!(window.find("remember-password").visible());
            assert_eq!(window.find("connection-host").bounds().left(), host.left());
            window.click("host-verification", cx);
            window.render_frame(cx);
            assert!(window.find("connection-fingerprint").visible());
            window.click("save-connection", cx);
            window.render_frame(cx);
            assert!(window.try_find("remember-password").is_none());
            assert!(window.find("connection-fingerprint").visible());
        })
        .unwrap();
}

#[gpui_kit::test]
fn tab_follows_the_form_from_host_to_the_footer(cx: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let store = ConnectionStore::for_test(directory.path().join(".ITerm"));
    let (handle, form) = open_dialog(Ok(store), cx);
    handle
        .update(cx, |_, window, cx| {
            form.update(cx, |form, cx| form.focus(window, cx));
            window.render_frame(cx);
            for label in [
                "Port",
                "Username",
                "Use password",
                "Use public key",
                "Password",
                "Save connection",
                "Host key verification",
                "Cancel",
                "Connect",
            ] {
                window.press("tab", cx);
                window.render_frame(cx);
                assert_eq!(window.find_by_label(label).focused(), Some(true), "{label}");
            }
        })
        .unwrap();
}

#[gpui_kit::test]
fn long_connection_errors_keep_the_form_and_actions_reachable(cx: &mut TestAppContext) {
    let (handle, form) = open_dialog(Err("Saved connections are unavailable.".into()), cx);
    handle
        .update(cx, |_, window, cx| {
            let error = "The server returned a detailed connection error. ".repeat(120);
            form.update(cx, |form, cx| {
                form.error = Some(error.clone());
                cx.notify();
            });
            window.render_frame(cx);
            let cancel = window.find("cancel-connection");
            let connect = window.find("connect-ssh");
            assert!(cancel.visible() && connect.visible());
            assert!(connect.bounds().bottom() <= window.viewport_size().height);
            assert!(window.find("connection-storage-error").visible());
            let feedback = window.find("connection-error");
            assert_eq!(feedback.label(), Some(error.as_str()));
            window.dispatch_event(
                gpui_kit::PlatformInput::Scroll(gpui_kit::ScrollEvent {
                    position: feedback.bounds().origin + gpui_kit::point(px(4.), px(4.)),
                    delta: gpui_kit::ScrollDelta::Lines(gpui_kit::point(0., -4.)),
                    ..Default::default()
                }),
                cx,
            );
            window.render_frame(cx);
            assert!(window.find("connection-error").bounds().top() < feedback.bounds().top());
            assert_eq!(window.find("connect-ssh").bounds(), connect.bounds());
        })
        .unwrap();
}

#[gpui_kit::test]
fn switching_profiles_populates_fields_and_clears_typed_password(cx: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let store = ConnectionStore::for_test(directory.path().join(".ITerm"));
    let first = test_profile("Build server", "build.example", true);
    let second = test_profile("Staging", "staging.example", false);
    store.save(&first, Some("first secret")).unwrap();
    store.save(&second, None).unwrap();
    let (handle, form) = open_dialog(Ok(store), cx);

    handle
        .update(cx, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("connection-profile").is_none());
            let input = form.read(cx).secret.clone();
            input.update(cx, |field, cx| {
                field.set_value("one-off secret", window, cx)
            });
            select(&form, first.id, window, cx);
        })
        .unwrap();

    handle
        .update(cx, |_, window, cx| {
            window.render_frame(cx);
            let fields = form.read(cx);
            assert_eq!(fields.host.read(cx).value().as_ref(), "build.example");
            assert_eq!(fields.port.read(cx).value().as_ref(), "2200");
            assert_eq!(fields.username.read(cx).value().as_ref(), "alice");
            assert_eq!(
                fields.fingerprint.read(cx).value().as_ref(),
                first.fingerprint
            );
            assert_eq!(fields.name.read(cx).value().as_ref(), "Build server");
            assert!(fields.secret.read(cx).value().is_empty());
            assert_eq!(window.find("save-connection").checked(), Some(true));
            assert_eq!(window.find("remember-password").checked(), Some(true));
            assert!(window.find("connect-ssh").visible());
            select(&form, second.id, window, cx);
        })
        .unwrap();
    cx.update(|cx| {
        let form = form.read(cx);
        assert_eq!(form.host.read(cx).value().as_ref(), "staging.example");
        assert!(!form.remember_password);
        assert!(form.secret.read(cx).value().is_empty());
    });
}

#[gpui_kit::test]
fn opting_out_uses_the_saved_password_once_and_then_forgets_it(cx: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let store = ConnectionStore::for_test(directory.path().join(".ITerm"));
    let profile = test_profile("Build server", "build.example", true);
    store.save(&profile, Some("stored secret")).unwrap();
    let (handle, form) = open_dialog(Ok(store.clone()), cx);

    handle
        .update(cx, |_, window, cx| {
            select(&form, profile.id, window, cx);
            window.render_frame(cx);
            window.click("remember-password", cx);
            window.click("connect-ssh", cx);
        })
        .unwrap();
    cx.run_until_parked();

    assert_eq!(store.password(&profile).unwrap(), None);
    assert!(!store.list().unwrap()[0].remember_password);
    cx.update(|cx| {
        let request = form.read(cx).request.as_ref().unwrap();
        assert!(
            matches!(&request.auth, Authentication::Password(value) if value == "stored secret")
        );
    });
}

#[gpui_kit::test]
fn an_edited_target_requires_a_password_and_saves_under_a_new_id(cx: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let store = ConnectionStore::for_test(directory.path().join(".ITerm"));
    let profile = test_profile("Build server", "build.example", true);
    store.save(&profile, Some("stored secret")).unwrap();
    let (handle, form) = open_dialog(Ok(store.clone()), cx);
    handle
        .update(cx, |_, window, cx| {
            select(&form, profile.id, window, cx);
            form.update(cx, |form, cx| {
                form.port
                    .update(cx, |field, cx| field.set_value("2201", window, cx));
                form.submit(window, cx);
                assert_eq!(form.error.as_deref(), Some("Enter a password."));
                assert!(form.request.is_none());
                form.secret
                    .update(cx, |field, cx| field.set_value("new secret", window, cx));
                form.submit(window, cx);
            });
        })
        .unwrap();
    cx.run_until_parked();

    let profiles = store.list().unwrap();
    assert_eq!(profiles.len(), 2);
    assert_eq!(
        store.password(&profile).unwrap().as_deref(),
        Some("stored secret")
    );
    let saved = profiles.iter().find(|saved| saved.port == 2201).unwrap();
    assert_ne!(saved.id, profile.id);
    assert_eq!(
        store.password(saved).unwrap().as_deref(),
        Some("new secret")
    );
}

#[gpui_kit::test]
fn missing_saved_password_can_be_replaced_manually(cx: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join(".ITerm");
    let profile = test_profile("Build server", "build.example", true);
    ConnectionStore::for_test(path.clone())
        .save(&profile, Some("previously stored"))
        .unwrap();
    let store = ConnectionStore::for_test(path);
    let (handle, form) = open_dialog(Ok(store.clone()), cx);
    handle
        .update(cx, |_, window, cx| {
            select(&form, profile.id, window, cx);
            form.update(cx, |form, cx| form.submit(window, cx));
        })
        .unwrap();
    cx.run_until_parked();

    handle
        .update(cx, |_, window, cx| {
            form.update(cx, |form, cx| {
                assert!(form.error.as_deref().unwrap().contains("Enter a password"));
                assert!(form.request.is_none());
                form.secret
                    .update(cx, |field, cx| field.set_value("replacement", window, cx));
                form.submit(window, cx);
            });
        })
        .unwrap();
    cx.run_until_parked();

    assert_eq!(
        store.password(&profile).unwrap().as_deref(),
        Some("replacement")
    );
    cx.update(|cx| {
        let request = form.read(cx).request.as_ref().unwrap();
        assert!(matches!(&request.auth, Authentication::Password(value) if value == "replacement"));
    });
}

#[gpui_kit::test]
fn switching_profiles_discards_the_pending_connection_request(cx: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let store = ConnectionStore::for_test(directory.path().join(".ITerm"));
    let first = test_profile("Build server", "build.example", true);
    let second = test_profile("Staging", "staging.example", false);
    store.save(&first, Some("first secret")).unwrap();
    store.save(&second, None).unwrap();
    let (handle, form) = open_dialog(Ok(store), cx);
    handle
        .update(cx, |_, window, cx| {
            form.update(cx, |form, cx| {
                form.select_profile(Some(first.id), window, cx);
                form.submit(window, cx);
                assert!(form.preparing_connection.is_some());
                form.select_profile(Some(second.id), window, cx);
            });
        })
        .unwrap();
    cx.run_until_parked();
    cx.update(|cx| {
        let form = form.read(cx);
        assert_eq!(form.selected, Some(second.id));
        assert!(form.request.is_none());
        assert!(!form.busy);
    });
}

#[gpui_kit::test]
fn saving_can_be_retried_after_a_storage_error(cx: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join(".ITerm");
    let store = ConnectionStore::for_test(path.clone());
    let (handle, form) = open_dialog(Ok(store.clone()), cx);
    std::fs::write(&path, b"blocks creating the profile directory").unwrap();

    handle
        .update(cx, |_, window, cx| {
            form.update(cx, |form, cx| {
                for (field, value) in [
                    (&form.host, "dev.example"),
                    (&form.username, "alice"),
                    (&form.secret, "typed secret"),
                    (
                        &form.fingerprint,
                        "SHA256:abcdefghijklmnopqrstuvwxyz0123456789ABCDEFG",
                    ),
                ] {
                    field.update(cx, |field, cx| field.set_value(value, window, cx));
                }
            });
            window.render_frame(cx);
            window.click("save-connection", cx);
            window.click("connect-ssh", cx);
        })
        .unwrap();
    cx.run_until_parked();
    std::fs::remove_file(&path).unwrap();

    handle
        .update(cx, |_, window, cx| {
            let form = form.read(cx);
            assert!(
                form.error
                    .as_deref()
                    .unwrap()
                    .contains("lock saved connections")
            );
            assert!(form.request.is_none());
            window.render_frame(cx);
            window.click("connect-ssh", cx);
        })
        .unwrap();
    cx.run_until_parked();

    let profiles = store.list().unwrap();
    assert_eq!(profiles.len(), 1);
    assert_eq!(profiles[0].name, "alice@dev.example:22");
    assert!(!profiles[0].remember_password);
    cx.update(|cx| {
        let request = form.read(cx).request.as_ref().unwrap();
        assert!(
            matches!(&request.auth, Authentication::Password(value) if value == "typed secret")
        );
    });
}

#[gpui_kit::test]
fn unavailable_profile_storage_still_allows_one_off_connections(cx: &mut TestAppContext) {
    let (handle, form) = open_dialog(Err("Cannot locate your home directory.".into()), cx);
    handle
        .update(cx, |_, window, cx| {
            form.update(cx, |form, cx| {
                for (field, value) in [
                    (&form.host, "build.example"),
                    (&form.username, "alice"),
                    (&form.secret, "typed secret"),
                    (
                        &form.fingerprint,
                        "SHA256:abcdefghijklmnopqrstuvwxyz0123456789ABCDEFG",
                    ),
                ] {
                    field.update(cx, |field, cx| field.set_value(value, window, cx));
                }
            });
            window.render_frame(cx);
            assert_eq!(window.find("save-connection").disabled(), Some(true));
            window.click("connect-ssh", cx);
        })
        .unwrap();
    cx.update(|cx| {
        let request = form.read(cx).request.as_ref().unwrap();
        assert_eq!(request.config.host, "build.example");
        assert!(
            matches!(&request.auth, Authentication::Password(value) if value == "typed secret")
        );
    });
}

#[gpui_kit::test]
fn switching_to_a_key_clears_credentials_and_saves_only_the_key_path(cx: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let key_path = directory.path().join("build key");
    std::fs::write(&key_path, "fake private key contents").unwrap();
    let profiles_dir = directory.path().join(".ITerm");
    let store = ConnectionStore::for_test(profiles_dir.clone());
    let password_profile = test_profile("Build server", "build.example", true);
    store
        .save(&password_profile, Some("stored password"))
        .unwrap();
    let (handle, form) = open_dialog(Ok(store.clone()), cx);

    handle
        .update(cx, |_, window, cx| {
            select(&form, password_profile.id, window, cx);
            let input = form.read(cx).secret.clone();
            input.update(cx, |field, cx| {
                field.set_value("typed password", window, cx)
            });
            window.render_frame(cx);
            window.click("connection-use-private-key", cx);
            window.render_frame(cx);
            assert!(form.read(cx).secret.read(cx).value().is_empty());
            assert!(window.try_find("connection-password").is_none());
            assert!(window.try_find("remember-password").is_none());
            window.click("connection-choose-private-key", cx);
        })
        .unwrap();
    cx.simulate_path_prompt_response(|options| {
        assert!(options.files && !options.directories && !options.multiple);
        Some(vec![key_path.clone()])
    });
    cx.run_until_parked();

    handle
        .update(cx, |_, window, cx| {
            assert_eq!(
                form.read(cx).private_key.read(cx).value().as_ref(),
                key_path.to_str().unwrap()
            );
            let input = form.read(cx).secret.clone();
            input.update(cx, |field, cx| {
                field.set_value(" key passphrase ", window, cx)
            });
            window.render_frame(cx);
            window.click("connect-ssh", cx);
        })
        .unwrap();
    cx.run_until_parked();

    cx.update(|cx| {
        let form = form.read(cx);
        assert!(matches!(&form.request.as_ref().unwrap().auth,
            Authentication::PrivateKey { path, passphrase } if path == &key_path && passphrase.as_deref() == Some(" key passphrase ")));
        assert!(form.secret.read(cx).value().is_empty());
    });
    let saved = store.list().unwrap();
    assert_eq!(saved.len(), 1);
    let key_profile = &saved[0];
    assert_eq!(key_profile.id, password_profile.id);
    assert_eq!(key_profile.private_key.as_deref(), key_path.to_str());
    assert!(!key_profile.remember_password);
    assert_eq!(store.password(&password_profile).unwrap(), None);
    let json = std::fs::read_to_string(profiles_dir.join("connections.json")).unwrap();
    assert!(!json.contains("key passphrase") && !json.contains("fake private key contents"));

    let (handle, form) = open_dialog(Ok(store.clone()), cx);
    handle
        .update(cx, |_, window, cx| {
            select(&form, key_profile.id, window, cx);
            window.render_frame(cx);
            assert_eq!(
                window.find("connection-use-private-key").checked(),
                Some(true)
            );
            assert_eq!(
                form.read(cx).private_key.read(cx).value().as_ref(),
                key_path.to_str().unwrap()
            );
            assert!(form.read(cx).secret.read(cx).value().is_empty());
            let input = form.read(cx).secret.clone();
            input.update(cx, |field, cx| {
                field.set_value("another passphrase", window, cx)
            });
            form.update(cx, |form, cx| {
                form.set_use_private_key(false, window, cx);
                form.submit(window, cx);
                assert_eq!(form.error.as_deref(), Some("Enter a password."));
                form.set_use_private_key(true, window, cx);
                form.private_key.update(cx, |field, cx| {
                    field.set_value("~/.ssh/rotated", window, cx)
                });
                form.submit(window, cx);
            });
        })
        .unwrap();
    cx.run_until_parked();
    let mut rotated = key_profile.clone();
    rotated.private_key = Some("~/.ssh/rotated".into());
    assert_eq!(store.list().unwrap(), [rotated]);
    cx.update(|cx| {
        let request = form.read(cx).request.as_ref().unwrap();
        assert!(
            matches!(&request.auth, Authentication::PrivateKey { path, passphrase: None }
            if path == &std::env::home_dir().unwrap().join(".ssh/rotated"))
        );
    });
}

fn select(form: &Entity<ConnectionDialog>, id: Uuid, window: &mut Window, cx: &mut gpui_kit::App) {
    form.update(cx, |form, cx| form.select_profile(Some(id), window, cx));
}
