use super::*;

#[gpui_kit::test]
fn concurrent_connections_and_menu_commands_keep_the_requesting_pane(cx: &mut TestAppContext) {
    let app = Fixture::new(cx);
    let server = app.runtime.block_on(TestServer::start(Behavior::Normal));
    let first = app.add(Area::Terminal, "Original left", &server, cx);
    let second = app.add(Area::Terminal, "Original right", &server, cx);
    app.drag_tab_to_edge("Original left", second, 0.1, 0.5, cx);
    let (left, right) = cx.update(|cx| {
        let layout = &app.desktop.read(cx).groups[Area::Terminal as usize].split;
        (
            layout.pane_for(first).unwrap(),
            layout.pane_for(second).unwrap(),
        )
    });
    let trust = tempfile::tempdir().unwrap();
    let leaf = |pane: u64| ("session-leaf", pane as usize);
    for (pane, name) in [(left, "New left"), (right, "New right")] {
        app.window
            .update(cx, |_, window, cx| {
                window.render_frame(cx);
                window.within(leaf(pane)).click("new-tab", cx);
            })
            .unwrap();
        let mut connection = request(&server);
        connection.config.host_key = HostKeyPolicy::ConfirmUnknown(trust.path().join(name));
        app.start(Origin::Picker(Area::Terminal, pane), name, connection, cx);
    }
    app.wait_for(cx, "both local host-key prompts", |desktop, cx| {
        [left, right].into_iter().all(|pane| {
            desktop.groups[Area::Terminal as usize]
                .picker(pane)
                .is_some_and(|view| view.read(cx).host_key.is_some())
        })
    });
    app.window
        .update(cx, |_, window, cx| {
            window.render_frame(cx);
            window.within(leaf(left)).click("accept-once", cx);
            // Return to the other pane while the first SSH handshake is still completing.
            window.within(leaf(right)).click("new-tab", cx);
        })
        .unwrap();
    app.wait_for(cx, "left pane to finish in the background", |desktop, _| {
        desktop.groups[Area::Terminal as usize].tabs.len() == 3
    });
    cx.update(|cx| {
        let desktop = app.desktop.read(cx);
        let group = &desktop.groups[Area::Terminal as usize];
        assert_eq!(group.active_pane, right);
        assert_eq!(group.selected(), Some(second));
        assert!(group.showing_picker(right));
        assert!(group.picker(right).unwrap().read(cx).host_key.is_some());
        let new = group
            .tabs
            .iter()
            .find(|tab| tab.name == "New left")
            .unwrap();
        assert_eq!(group.split.active(left), Some(new.id));
    });
    app.window
        .update(cx, |_, window, cx| {
            window.render_frame(cx);
            window.within(leaf(right)).click("accept-once", cx);
        })
        .unwrap();
    app.wait_for(cx, "right pane to finish", |desktop, _| {
        desktop.groups[Area::Terminal as usize].tabs.len() == 4
    });

    app.press("cmd-n", cx);
    app.start(Origin::Dialog, "Menu shell", request(&server), cx);
    app.wait_for(
        cx,
        "menu shell to open in the focused pane",
        |desktop, _| {
            desktop.form.is_none() && desktop.groups[Area::Terminal as usize].tabs.len() == 5
        },
    );
    cx.update(|cx| {
        let desktop = app.desktop.read(cx);
        let terminal = &desktop.groups[Area::Terminal as usize];
        let menu = terminal
            .tabs
            .iter()
            .find(|tab| tab.name == "Menu shell")
            .unwrap();
        assert_eq!(terminal.split.pane_for(menu.id), Some(right));
        assert_eq!(terminal.split.active(right), Some(menu.id));
    });
}
