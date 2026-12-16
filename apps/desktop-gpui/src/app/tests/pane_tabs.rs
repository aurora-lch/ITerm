use super::*;

fn leaf(pane: u64) -> (&'static str, usize) {
    ("session-leaf", pane as usize)
}

fn tab_target(pane: u64) -> (&'static str, usize) {
    ("session-tab-target", pane as usize)
}

fn click_tab(app: &Fixture, pane: u64, name: &str, cx: &mut TestAppContext) {
    app.window
        .update(cx, |_, window, cx| {
            window.render_frame(cx);
            let mut bar = window.within(tab_target(pane));
            let button = bar.find_by_label(name);
            bar.click(button.path().last().unwrap().clone(), cx);
        })
        .unwrap();
    cx.run_until_parked();
}

fn assert_pane(
    app: &Fixture,
    pane: u64,
    active: u64,
    tabs: &[(&str, bool)],
    cx: &mut TestAppContext,
) {
    app.window
        .update(cx, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.within(leaf(pane)).find(pane_id(active)).visible());
            let bar = window.within(tab_target(pane));
            for tab in &app.desktop.read(cx).groups[Area::Terminal as usize].tabs {
                let selected = tabs
                    .iter()
                    .find(|(name, _)| *name == tab.name)
                    .map(|(_, selected)| *selected);
                let observed = bar
                    .try_find_by_label(&tab.name)
                    .and_then(|item| item.selected());
                assert_eq!(observed, selected, "tab {:?} in pane {pane}", tab.name);
            }
        })
        .unwrap();
}

#[gpui_kit::test]
fn split_expand_and_restore_keep_both_shells_and_the_divider(cx: &mut TestAppContext) {
    let app = Fixture::new(cx);
    cx.simulate_window_resize(app.window, size(px(1160.), px(752.)));
    let server = app.runtime.block_on(TestServer::start(Behavior::Normal));
    let first = app.add(Area::Terminal, "Editor", &server, cx);
    let second = app.add(Area::Terminal, "Logs", &server, cx);
    app.menu_command("split-menu", &tr("split-right"), cx);
    cx.run_until_parked();
    let right = cx.update(|cx| app.desktop.read(cx).groups[Area::Terminal as usize].active_pane);
    let left_bounds = app.terminal_pane_bounds(first, cx);
    let right_bounds = app.terminal_pane_bounds(second, cx);
    assert!(left_bounds.right() <= right_bounds.left());
    for expanded in [true, false] {
        app.window
            .update(cx, |_, window, cx| {
                window.render_frame(cx);
                window.within(leaf(right)).click("pane-expand", cx);
            })
            .unwrap();
        cx.run_until_parked();
        app.window
            .update(cx, |_, window, cx| {
                window.render_frame(cx);
                assert_eq!(window.try_find(pane_id(first)).is_none(), expanded);
                assert!(window.find(pane_id(second)).visible());
                assert!(window.within(leaf(right)).find("terminal-status").visible());
            })
            .unwrap();
    }
    assert_eq!(left_bounds, app.terminal_pane_bounds(first, cx));
    assert_eq!(right_bounds, app.terminal_pane_bounds(second, cx));
    assert_eq!(server.connections.load(Ordering::SeqCst), 1);
}

#[gpui_kit::test]
fn dragging_tabs_between_pane_bars_preserves_shells_and_collapses_the_empty_pane(
    cx: &mut TestAppContext,
) {
    let app = Fixture::new(cx);
    cx.simulate_window_resize(app.window, size(px(1080.), px(720.)));
    let first_host = app.runtime.block_on(TestServer::start(Behavior::Normal));
    let second_host = app.runtime.block_on(TestServer::start(Behavior::Normal));
    let editor = app.add(Area::Terminal, "Editor", &first_host, cx);
    let build = app.add(Area::Terminal, "Build", &second_host, cx);
    let logs = app.add(Area::Terminal, "Logs", &first_host, cx);
    let full_bounds = app.terminal_pane_bounds(logs, cx);
    let entities = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            app.desktop.read(cx).groups[Area::Terminal as usize]
                .tabs
                .iter()
                .map(|tab| {
                    let TabView::Terminal(view) = &tab.view else {
                        panic!("expected shell")
                    };
                    assert!(view.read(cx).is_connected());
                    (tab.id, view.entity_id())
                })
                .collect::<std::collections::BTreeMap<_, _>>()
        })
    };
    let original = entities(cx);
    app.drag_tab_to_edge("Build", logs, 0.08, 0.5, cx);
    let (left, right) = cx.update(|cx| {
        let layout = &app.desktop.read(cx).groups[Area::Terminal as usize].split;
        (
            layout.pane_for(build).unwrap(),
            layout.pane_for(logs).unwrap(),
        )
    });
    assert_ne!(left, right);
    assert_pane(&app, left, build, &[("Build", true)], cx);
    assert_pane(&app, right, logs, &[("Editor", false), ("Logs", true)], cx);

    click_tab(&app, right, "Editor", cx);
    assert_pane(&app, left, build, &[("Build", true)], cx);
    assert_pane(
        &app,
        right,
        editor,
        &[("Editor", true), ("Logs", false)],
        cx,
    );
    app.drag_tab("Logs", tab_target(left), 0.8, 0.5, cx);
    assert_pane(&app, left, logs, &[("Build", false), ("Logs", true)], cx);
    assert_pane(&app, right, editor, &[("Editor", true)], cx);
    assert_eq!(entities(cx), original);
    click_tab(&app, left, "Build", cx);
    assert_pane(&app, right, editor, &[("Editor", true)], cx);
    assert_pane(&app, left, build, &[("Build", true), ("Logs", false)], cx);

    // Dropping directly on a destination tab inserts before it.
    let drop_x = app
        .window
        .update(cx, |_, window, cx| {
            window.render_frame(cx);
            let bar = window.find(tab_target(left)).bounds();
            let target = window
                .within(tab_target(left))
                .find_by_label("Build")
                .bounds()
                .center();
            (target.x - bar.left()) / bar.size.width
        })
        .unwrap();
    app.drag_tab("Editor", tab_target(left), drop_x, 0.5, cx);
    assert_pane(
        &app,
        left,
        editor,
        &[("Editor", true), ("Build", false), ("Logs", false)],
        cx,
    );
    app.window
        .update(cx, |_, window, _| {
            assert!(window.try_find(leaf(right)).is_none());
            let bar = window.within(tab_target(left));
            assert!(
                bar.find_by_label("Editor").bounds().right()
                    <= bar.find_by_label("Build").bounds().left()
            );
        })
        .unwrap();
    assert_eq!(app.terminal_pane_bounds(editor, cx), full_bounds);
    assert_eq!(entities(cx), original);
    assert_eq!(first_host.connections.load(Ordering::SeqCst), 1);
    assert_eq!(second_host.connections.load(Ordering::SeqCst), 1);
}

#[gpui_kit::test]
fn new_terminal_tab_opens_in_the_requesting_pane(cx: &mut TestAppContext) {
    check_pane_picker(Area::Terminal, "ssh-view", cx);
}

#[gpui_kit::test]
fn new_sftp_tab_opens_in_the_requesting_pane(cx: &mut TestAppContext) {
    check_pane_picker(Area::Files, "remote-files", cx);
}

fn check_pane_picker(area: Area, section: &str, cx: &mut TestAppContext) {
    let app = Fixture::new(cx);
    let server = app.runtime.block_on(TestServer::start(Behavior::Normal));
    let row = app.save_profile(&server, "Additional session");
    app.click_when_visible(section, cx);
    for count in 1..=2 {
        // Reopen the saved list to include the profile added after app startup.
        app.click_when_visible("new-tab", cx);
        app.click_when_visible(&row, cx);
        app.wait_for(cx, "initial saved session", |desktop, _| {
            desktop.groups[area as usize].tabs.len() == count
        });
    }
    let (left, right) = cx.update(|cx| {
        let tabs = &app.desktop.read(cx).groups[area as usize].tabs;
        (tabs[0].id, tabs[1].id)
    });
    app.drag_tab_to_edge("Additional session", right, 0.08, 0.5, cx);
    let (left_pane, right_pane) = cx.update(|cx| {
        let layout = &app.desktop.read(cx).groups[area as usize].split;
        (
            layout.pane_for(left).unwrap(),
            layout.pane_for(right).unwrap(),
        )
    });

    let mut other_session = left;
    for (target, other, count) in [(right_pane, left_pane, 3), (left_pane, right_pane, 4)] {
        app.window
            .update(cx, |_, window, cx| {
                window.render_frame(cx);
                window.within(leaf(target)).click("new-tab", cx);
                window.render_frame(cx);
                assert!(
                    window
                        .within(leaf(target))
                        .find("connection-picker")
                        .visible()
                );
                assert!(
                    window
                        .within(leaf(other))
                        .try_find("connection-picker")
                        .is_none()
                );
                assert!(
                    window
                        .within(leaf(other))
                        .find(pane_id(other_session))
                        .visible()
                );
            })
            .unwrap();
        app.click_when_visible(&row, cx);
        app.wait_for(
            cx,
            "the originating pane to open the saved session",
            |desktop, _| {
                let group = &desktop.groups[area as usize];
                group.tabs.len() == count && !group.showing_picker(target)
            },
        );
        let created = cx.update(|cx| {
            let desktop = app.desktop.read(cx);
            let group = &desktop.groups[area as usize];
            let tab = group.tabs.last().unwrap();
            assert_eq!(group.split.pane_for(tab.id), Some(target));
            tab.id
        });
        app.window
            .update(cx, |_, window, cx| {
                window.render_frame(cx);
                assert!(window.within(leaf(target)).find(pane_id(created)).visible());
                assert!(
                    window
                        .within(leaf(other))
                        .find(pane_id(other_session))
                        .visible()
                );
            })
            .unwrap();
        other_session = created;
    }
    assert_eq!(server.connections.load(Ordering::SeqCst), 1);
}

#[gpui_kit::test]
fn sftp_tabs_split_and_keep_their_file_selection_across_views(cx: &mut TestAppContext) {
    let app = Fixture::new(cx);
    cx.simulate_window_resize(app.window, size(px(1080.), px(720.)));
    let server = app.runtime.block_on(TestServer::start(Behavior::Nested));
    let source = app.add(Area::Files, "Source", &server, cx);
    app.click_when_visible("/nested", cx);
    let destination = app.add(Area::Files, "Destination", &server, cx);
    app.click_when_visible("/nested", cx);
    app.window
        .update(cx, |_, window, cx| window.double_click("/nested", cx))
        .unwrap();
    app.click_when_visible("/nested/inside.bin", cx);
    app.drag_tab("Source", "files-list-surface", 0.05, 0.5, cx);

    let check_panes = |cx: &mut TestAppContext| {
        app.window
            .update(cx, |_, window, cx| {
                window.render_frame(cx);
                assert_eq!(window.find_all("files-list-surface").len(), 2);
                assert!(
                    window.find(pane_id(source)).bounds().right()
                        <= window.find(pane_id(destination)).bounds().left()
                );
                assert_eq!(
                    window.within(pane_id(source)).find("/nested").selected(),
                    Some(true)
                );
                assert_eq!(
                    window
                        .within(pane_id(destination))
                        .find("/nested/inside.bin")
                        .selected(),
                    Some(true)
                );
            })
            .unwrap();
    };
    check_panes(cx);

    app.window
        .update(cx, |_, window, cx| {
            window.activate_window();
            window.render_frame(cx);
            for _ in 0..40 {
                window.focus_next(cx);
                window.render_frame(cx);
                if window
                    .within(pane_id(destination))
                    .find("files-path")
                    .focused()
                    == Some(true)
                {
                    return;
                }
            }
            panic!("keyboard navigation did not reach the destination path");
        })
        .unwrap();
    cx.run_until_parked();

    app.click_when_visible("transfer-tasks", cx);
    app.window
        .update(cx, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.find("files-transfers").visible());
            assert!(window.try_find("new-tab").is_none());
            assert!(window.try_find(("session-tabs", 0usize)).is_none());
            assert!(window.try_find("files-list-surface").is_none());
        })
        .unwrap();
    app.click_when_visible("remote-files", cx);
    check_panes(cx);

    cx.simulate_window_resize(app.window, size(px(640.), px(480.)));
    app.window
        .update(cx, |_, window, cx| {
            window.render_frame(cx);
            for row in ["/nested", "/nested/inside.bin"] {
                assert!(
                    window.within(row).find("entry-name").bounds().size.width >= px(40.),
                    "filename in {row} needs usable space"
                );
            }
        })
        .unwrap();

    app.close(Area::Files, destination, cx);
    cx.simulate_prompt_answer(&tr("tab-close"));
    app.wait_for(cx, "empty file pane to collapse", |desktop, _| {
        desktop.groups[Area::Files as usize].tabs.len() == 1
    });
    app.window
        .update(cx, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(window.find_all("files-list-surface").len(), 1);
            assert_eq!(window.find("/nested").selected(), Some(true));
        })
        .unwrap();
    assert_eq!(server.connections.load(Ordering::SeqCst), 1);
}
