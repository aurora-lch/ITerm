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
            gpui_kit::open_window(WindowOptions::default(), cx, |_, cx| {
                cx.new(SettingsPage::new)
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
