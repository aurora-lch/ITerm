use super::*;
use gpui_kit::{Hsla, component::scroll::Scrollbar, test::TestQueryExt};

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
    cx.update(|cx| {
        gpui_kit::component::Theme::update(cx, |theme| {
            theme.list_hover = gpui_kit::rgba(0x80808080).into();
            theme.list_active = gpui_kit::rgba(0x0000ff40).into();
        })
    });
    let (folder, file, duration, hover, selected) = handle
        .update(cx, |_, window, cx| {
            window.render_frame(cx);
            let id = |label| window.find_by_label(label).path().last().unwrap().clone();
            let theme = cx.theme();
            (
                id("Folder nested"),
                id("File hello.bin"),
                theme.motion.duration_slow,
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
                let track_width = Scrollbar::width().scale(window.scale_factor());
                window
                    .painted_quads()
                    .into_iter()
                    .find(|quad| {
                        quad.bounds.top() == bounds.top()
                            && quad.bounds.size.height == bounds.size.height
                            && quad.bounds.left() >= bounds.left()
                            && quad.bounds.right() <= bounds.right()
                            // GPUI paints the interior and rounded edges with separate masks.
                            && quad.content_mask.bounds.contains(&quad.bounds.origin)
                    })
                    .and_then(|quad| {
                        let color = quad.background.as_solid()?;
                        if color.a > 0. {
                            assert!(
                                quad.bounds.left() > bounds.left(),
                                "highlight touches the list edge"
                            );
                            assert!(
                                quad.bounds.right() < bounds.right() - track_width,
                                "highlight overlaps the scrollbar track"
                            );
                            let corners = quad.corner_radii;
                            for radius in [
                                corners.top_left,
                                corners.top_right,
                                corners.bottom_left,
                                corners.bottom_right,
                            ] {
                                assert!(radius.0 > 0., "highlight must have rounded corners");
                            }
                        }
                        Some(color)
                    })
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
    // Gray and blue contribute equally to red and green throughout a crossfade.
    let rgb = midway.to_rgb();
    assert!(
        (rgb.r - rgb.g).abs() < 0.00001 && rgb.b > rgb.r,
        "{midway:?}"
    );
    assert!(selected.a < midway.a && midway.a < hover.a);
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
