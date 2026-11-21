use super::*;
use gpui_kit::{Hsla, test::TestQueryExt};

fn assert_color(actual: Hsla, expected: Hsla) {
    for (a, b) in [
        (actual.h, expected.h),
        (actual.s, expected.s),
        (actual.l, expected.l),
        (actual.a, expected.a),
    ] {
        assert!((a - b).abs() < 0.00001, "{actual:?} != {expected:?}");
    }
}

#[gpui_kit::test]
fn hover_and_selection_transition_independently_on_virtual_rows(cx: &mut TestAppContext) {
    let runtime = Builder::new_current_thread().enable_all().build().unwrap();
    let (_server, _session, handle, _view) = open(Behavior::Nested, &runtime, cx);
    let (folder, file, duration, hover, selected) = handle
        .update(cx, |_, window, cx| {
            window.render_frame(cx);
            let id = |label| window.find_by_label(label).path().last().unwrap().clone();
            let theme = cx.theme();
            (
                id("Folder nested"),
                id("File hello.bin"),
                theme.motion.duration_fast,
                theme.list_hover,
                theme.list_active,
            )
        })
        .unwrap();
    let background = |id: &ElementId, cx: &mut TestAppContext| {
        handle
            .update(cx, |_, window, cx| {
                window.render_frame(cx);
                let bounds = window
                    .find(id.clone())
                    .bounds()
                    .scale(window.scale_factor());
                window
                    .painted_quads()
                    .into_iter()
                    .find(|quad| quad.bounds == bounds)
                    .and_then(|quad| quad.background.as_solid())
                    .unwrap_or_default()
            })
            .unwrap()
    };
    let hover_row = |id: &ElementId, cx: &mut TestAppContext| {
        handle
            .update(cx, |_, w, cx| w.hover(id.clone(), cx))
            .unwrap();
        cx.run_until_parked();
    };
    let settle = |cx: &mut TestAppContext| cx.executor().advance_clock(duration);

    hover_row(&folder, cx);
    cx.executor().advance_clock(duration / 2);
    let midway: Hsla = background(&folder, cx);
    assert!(midway.a > 0. && midway.a < hover.a, "{midway:?}");
    settle(cx);
    assert_color(background(&folder, cx), hover);

    click(handle, folder.clone(), cx);
    cx.executor().advance_clock(duration / 2);
    let midway = background(&folder, cx);
    assert_ne!(midway, hover);
    assert_ne!(midway, selected);
    settle(cx);
    assert_color(background(&folder, cx), selected);
    hover_row(&file, cx);
    settle(cx);
    assert_color(background(&file, cx), hover);
    assert_color(background(&folder, cx), selected);

    cx.update(|cx| cx.set_reduce_motion(true));
    click(handle, file.clone(), cx);
    assert_color(background(&file, cx), selected);
    assert_eq!(background(&folder, cx).a, 0.);
}
