use std::{cell::Cell, rc::Rc};

use gpui_kit::{
    App, Bounds, HitboxBehavior, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels,
    TestSupportExt, Window, canvas, component::ActiveTheme, div, fill, point, prelude::*, px, size,
};

const OVERLAY_WIDTH: f32 = 12.;
const MIN_THUMB_HEIGHT: f32 = 24.;

#[derive(Clone, Copy)]
struct Track {
    history: usize,
    thumb_height: f32,
    travel: f32,
}

impl Track {
    fn new(height: f32, history: usize, rows: usize) -> Self {
        let rows = rows.max(1) as f32;
        let proportional_height = height * rows / (history as f32 + rows);
        let thumb_height = proportional_height.max(MIN_THUMB_HEIGHT.min(height / 2.));
        Self {
            history,
            thumb_height,
            travel: height - thumb_height,
        }
    }

    fn top(self, offset: usize) -> f32 {
        self.travel * (1. - offset.min(self.history) as f32 / self.history as f32)
    }

    fn offset(self, top: f32) -> usize {
        let from_bottom = (1. - top / self.travel).clamp(0., 1.);
        (from_bottom * self.history as f32).round() as usize
    }
}

#[derive(Clone, Copy)]
struct Grab {
    fraction: f32,
    last_y: Pixels,
}

pub(super) fn render(
    history: usize,
    display_offset: usize,
    rows: usize,
    on_scroll: impl Fn(usize, &mut Window, &mut App) + 'static,
) -> Option<impl IntoElement + InteractiveElement> {
    if history == 0 {
        return None;
    }
    let on_scroll = Rc::new(on_scroll);
    let overlay = div()
        .id("terminal-scrollbar")
        .test_support()
        .absolute()
        .right_0()
        .top_0()
        .w(px(OVERLAY_WIDTH))
        .h_full()
        .child(
            canvas(
                |bounds, window, cx| {
                    let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
                    let grab = window.use_state(cx, |_, _| Cell::new(None::<Grab>));
                    (hitbox, grab)
                },
                move |bounds, (hitbox, grab), window, cx| {
                    let track = Track::new(f32::from(bounds.size.height), history, rows);
                    if track.travel <= 0. {
                        grab.read(cx).set(None);
                        return;
                    }
                    let top = track.top(display_offset);
                    let thumb = Bounds::new(
                        bounds.origin + point(px(3.), px(top)),
                        size(px(OVERLAY_WIDTH - 6.), px(track.thumb_height)),
                    );
                    let color = if hitbox.is_hovered(window) || grab.read(cx).get().is_some() {
                        cx.theme().scrollbar_thumb_hover
                    } else {
                        cx.theme().scrollbar_thumb
                    };
                    window.paint_quad(fill(thumb, color).corner_radii(px(3.)));
                    window.on_mouse_event({
                        let grab = grab.clone();
                        let on_scroll = on_scroll.clone();
                        move |event: &MouseDownEvent, phase, window, cx| {
                            if !phase.bubble()
                                || event.button != MouseButton::Left
                                || !hitbox.is_hovered(window)
                            {
                                return;
                            }
                            let y = f32::from(event.position.y - bounds.top());
                            let thumb_top = if (top..=top + track.thumb_height).contains(&y) {
                                top
                            } else {
                                let offset = track.offset(y - track.thumb_height / 2.);
                                on_scroll(offset, window, cx);
                                track.top(offset)
                            };
                            grab.read(cx).set(Some(Grab {
                                fraction: ((y - thumb_top) / track.thumb_height).clamp(0., 1.),
                                last_y: event.position.y,
                            }));
                            window.prevent_default();
                            cx.stop_propagation();
                        }
                    });

                    // These window-level handlers retain a drag across repaints and
                    // follow the pointer even over the terminal or outside the track.
                    let move_thumb =
                        move |grab: Grab, y: Pixels, window: &mut Window, cx: &mut App| {
                            if y != grab.last_y {
                                let top = f32::from(y - bounds.top())
                                    - grab.fraction * track.thumb_height;
                                on_scroll(track.offset(top), window, cx);
                            }
                        };
                    window.on_mouse_event({
                        let grab = grab.clone();
                        let move_thumb = move_thumb.clone();
                        move |event: &MouseMoveEvent, phase, window, cx| {
                            if phase.capture()
                                && let Some(active) = grab.read(cx).get()
                            {
                                if event.pressed_button != Some(MouseButton::Left) {
                                    grab.read(cx).set(None);
                                    return;
                                }
                                move_thumb(active, event.position.y, window, cx);
                                grab.read(cx).set(Some(Grab {
                                    last_y: event.position.y,
                                    ..active
                                }));
                                cx.stop_propagation();
                            }
                        }
                    });
                    window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                        if phase.capture()
                            && event.button == MouseButton::Left
                            && let Some(active) = grab.read(cx).take()
                        {
                            move_thumb(active, event.position.y, window, cx);
                            cx.stop_propagation();
                        }
                    });
                },
            )
            .size_full(),
        );
    Some(overlay)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{Context, Modifiers, MouseButton, TestAppContext, point};

    struct Pane {
        history: usize,
        offset: usize,
    }

    impl Render for Pane {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let view = cx.entity();
            div().relative().size(px(200.)).children(render(
                self.history,
                self.offset,
                100,
                move |offset, _, cx| {
                    view.update(cx, |pane, cx| {
                        pane.offset = offset;
                        cx.notify();
                    });
                },
            ))
        }
    }

    #[gpui_kit::test]
    fn thumb_retains_grab_point_outside_overlay_until_release(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (pane, cx) = cx.add_window_view(|_, _| Pane {
            history: 100,
            offset: 0,
        });
        let at = |x, y| point(px(x), px(y));
        let mods = Modifiers::default();
        // The newest content occupies the bottom half of this track.
        cx.simulate_mouse_down(at(194., 125.), MouseButton::Left, mods);
        cx.simulate_mouse_move(at(60., 75.), MouseButton::Left, mods);
        assert_eq!(cx.update(|_, cx| pane.read(cx).offset), 50);
        cx.simulate_mouse_up(at(60., 5.), MouseButton::Left, mods);
        assert_eq!(cx.update(|_, cx| pane.read(cx).offset), 100);

        cx.simulate_mouse_move(at(194., 190.), MouseButton::Left, mods);
        assert_eq!(cx.update(|_, cx| pane.read(cx).offset), 100);
        cx.simulate_click(at(194., 199.), mods);
        assert_eq!(cx.update(|_, cx| pane.read(cx).offset), 0);
    }

    #[gpui_kit::test]
    fn long_history_preserves_a_grabbable_thumb(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (pane, cx) = cx.add_window_view(|_, _| Pane {
            history: 10_000,
            offset: 0,
        });
        let mods = Modifiers::default();
        cx.simulate_mouse_down(point(px(194.), px(180.)), MouseButton::Left, mods);
        assert_eq!(cx.update(|_, cx| pane.read(cx).offset), 0);
        cx.simulate_mouse_up(point(px(194.), px(0.)), MouseButton::Left, mods);
        assert_eq!(cx.update(|_, cx| pane.read(cx).offset), 10_000);
    }

    #[gpui_kit::test]
    fn incoming_history_survives_stationary_release(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (pane, cx) = cx.add_window_view(|_, _| Pane {
            history: 100,
            offset: 0,
        });
        let middle = point(px(194.), px(50.));
        let mods = Modifiers::default();
        cx.simulate_mouse_down(point(px(194.), px(5.)), MouseButton::Left, mods);
        assert_eq!(cx.update(|_, cx| pane.read(cx).offset), 100);
        cx.simulate_mouse_up(point(px(194.), px(5.)), MouseButton::Left, mods);
        cx.simulate_mouse_down(middle, MouseButton::Left, mods);
        cx.update(|_, cx| {
            pane.update(cx, |pane, cx| {
                pane.history += 30;
                pane.offset += 30;
                cx.notify();
            })
        });
        cx.simulate_mouse_up(middle, MouseButton::Left, mods);
        assert_eq!(cx.update(|_, cx| pane.read(cx).offset), 130);
    }
}
