use super::*;
use gpui_kit::{TestAppContext, WindowOptions, test::TestWindowExt};

#[test]
fn defaults_follow_the_platform_then_the_home_downloads_folder() {
    let home = tempfile::tempdir().unwrap();
    let downloads = home.path().join("Redirected Downloads");
    let load = |preferred| Settings::load(Some(home.path().to_owned()), preferred);
    assert_eq!(load(Some(downloads.clone())).directory.unwrap(), downloads);
    assert_eq!(load(None).directory.unwrap(), home.path().join("Downloads"));
    assert!(Settings::load(None, None).directory.is_err());
    assert!(!home.path().join(".ITerm").exists());
}

#[gpui_kit::test]
fn choosing_a_folder_updates_both_windows_and_survives_restart(cx: &mut TestAppContext) {
    let home = tempfile::tempdir().unwrap();
    let default = home.path().join("Downloads");
    let selected = home.path().join("My 文件");
    fs::create_dir(&selected).unwrap();
    let load = || Settings::load(Some(home.path().to_owned()), Some(default.clone()));
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_global(load());
    });
    let open = || {
        cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| SettingsPage::new(window, cx))
            })
            .unwrap()
        })
    };
    let (first, page) = open();
    let (second, _) = open();
    cx.run_until_parked();
    first
        .update(cx, |_, window, cx| {
            window.focus(&page.focus_handle(cx), cx);
            window.press("enter", cx);
        })
        .unwrap();
    cx.simulate_path_prompt_response(|options| {
        assert!(options.directories && !options.files && !options.multiple);
        None
    });
    cx.run_until_parked();
    assert_eq!(cx.update(|cx| download_directory(cx)).unwrap(), default);
    assert!(!home.path().join(".ITerm").exists());

    first
        .update(cx, |_, window, cx| {
            window.click("settings-choose-download-directory", cx)
        })
        .unwrap();
    cx.simulate_path_prompt_response(|_| Some(vec![selected.clone()]));
    cx.run_until_parked();
    assert_eq!(cx.update(|cx| download_directory(cx)).unwrap(), selected);
    assert_eq!(load().directory.unwrap(), selected);
    second
        .update(cx, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(
                window.find("settings-current-directory").value(),
                selected.to_str()
            );
        })
        .unwrap();

    let file = home.path().join(".ITerm/settings.json");
    fs::remove_file(&file).unwrap();
    fs::create_dir(&file).unwrap();
    first
        .update(cx, |_, window, cx| {
            window.click("settings-choose-download-directory", cx)
        })
        .unwrap();
    cx.simulate_path_prompt_response(|_| Some(vec![home.path().to_owned()]));
    cx.run_until_parked();
    assert_eq!(cx.update(|cx| download_directory(cx)).unwrap(), selected);
    first
        .update(cx, |_, window, cx| {
            window.render_frame(cx);
            assert!(
                window
                    .find("settings-error")
                    .label()
                    .unwrap()
                    .contains("Couldn’t save")
            );
        })
        .unwrap();
}

#[gpui_kit::test]
fn language_selection_survives_restart_and_can_return_to_system(cx: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let load = || DesktopState::load(Some(directory.path().to_owned()));
    let state = load();
    state.save_theme(ThemePreference::Nord).unwrap();
    let (handle, _) = cx.update(|cx| {
        cx.set_global(state);
        crate::app::init_app(cx);
        gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| SettingsPage::new(window, cx))
        })
        .unwrap()
    });
    for language in LANGUAGES.iter().map(|&(tag, _)| Some(tag)).chain([None]) {
        handle
            .update(cx, |_, window, cx| {
                window.activate_window();
                window.render_frame(cx);
                window.within("settings-language").click("input", cx);
            })
            .unwrap();
        cx.run_until_parked();
        handle
            .update(cx, |_, window, cx| {
                window.render_frame(cx);
                if language.is_some() {
                    window.press("down", cx);
                } else {
                    for _ in LANGUAGES {
                        window.press("up", cx);
                    }
                }
                window.render_frame(cx);
                window.press("enter", cx);
            })
            .unwrap();
        cx.run_until_parked();
        handle
            .update(cx, |_, window, cx| {
                window.render_frame(cx);
                assert_eq!(cx.global::<DesktopState>().language(), language);
                assert_eq!(window.try_find("restart-now").is_some(), language.is_some());
            })
            .unwrap();
        let restored = load();
        assert_eq!(restored.language(), language);
        assert_eq!(restored.theme(), ThemePreference::Nord);
    }
}

#[gpui_kit::test]
fn choosing_a_theme_updates_the_desktop_and_survives_restart(cx: &mut TestAppContext) {
    use crate::app::{DesktopState, init_app};
    use gpui_kit::component::ThemeMode;

    let directory = tempfile::tempdir().unwrap();
    let load = || DesktopState::load(Some(directory.path().to_owned()));
    let (handle, _) = cx.update(|cx| {
        cx.set_global(load());
        init_app(cx);
        gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| SettingsPage::new(window, cx))
        })
        .unwrap()
    });
    handle
        .update(cx, |_, window, cx| {
            window.render_frame(cx);
            let mut options = window.within("settings-theme");
            let nord = options.find_by_label("Nord");
            options.click(nord.path().last().unwrap().clone(), cx);
        })
        .unwrap();
    cx.update(|cx| {
        assert_eq!(cx.theme().mode, ThemeMode::Dark);
        assert_eq!(cx.theme().background, gpui_kit::rgb(0x2e3440).into());
    });
    let state: serde_json::Value =
        serde_json::from_slice(&fs::read(directory.path().join("state.json")).unwrap()).unwrap();
    assert_eq!(state["theme"], "nord");
    assert!(!directory.path().join("settings.json").exists());

    let restarted = cx.new_app();
    restarted.update(|cx| {
        cx.set_global(load());
        init_app(cx);
        gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
            ThemePreference::sync_system(window, cx);
            assert_eq!(cx.theme().background, gpui_kit::rgb(0x2e3440).into());
            cx.new(|cx| SettingsPage::new(window, cx))
        })
        .unwrap();
    });

    handle
        .update(cx, |_, window, cx| {
            window.render_frame(cx);
            let mut options = window.within("settings-theme");
            assert_eq!(options.find_by_label("Nord").checked(), Some(true));
            let system = options.find_by_label(&tr("settings-theme-system"));
            options.click(system.path().last().unwrap().clone(), cx);
            assert_eq!(cx.theme().mode, ThemeMode::from(window.appearance()));
            assert_ne!(cx.theme().background, gpui_kit::rgb(0x2e3440).into());
        })
        .unwrap();
    assert_eq!(load().theme(), ThemePreference::System);
}
