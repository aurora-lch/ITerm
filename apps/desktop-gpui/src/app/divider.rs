use super::{Area, Desktop, split::SplitLayout};
use crate::terminal_view::TerminalView;
use gpui_kit::{
    Along, App, Axis, Bounds, Context, CursorStyle, Entity, HitboxBehavior, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, TestSupportExt, Window, canvas,
    component::{ActiveTheme, resizable::ResizableState},
    div, point,
    prelude::*,
    px, size,
};

pub(super) struct DividerDrag {
    pub(super) divider: Entity<ResizableState>,
    pub(super) guide: Entity<Guide>,
    terminals: Vec<Entity<TerminalView>>,
}

pub(super) struct Guide {
    axis: Axis,
    start: Pixels,
    pointer_start: Pixels,
    total: Pixels,
    offset: Pixels,
}

impl Guide {
    fn at(&self, pointer: Point<Pixels>) -> Pixels {
        let minimum = gpui_kit::base::PANEL_MIN_SIZE;
        (self.start + (pointer.along(self.axis) - self.pointer_start)).clamp(
            minimum.min(self.start),
            (self.total - minimum).max(self.start),
        )
    }
}

impl Render for Guide {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let line = div()
            .id("session-resize-guide")
            .test_support()
            .absolute()
            .bg(cx.theme().ring);
        match self.axis {
            Axis::Horizontal => line.top_0().left(self.offset - px(1.)).w(px(2.)).h_full(),
            Axis::Vertical => line.left_0().top(self.offset - px(1.)).h(px(2.)).w_full(),
        }
    }
}

impl SplitLayout {
    pub(super) fn end_resize(&mut self, cx: &mut App) {
        if let Some(drag) = self.resize.take() {
            for terminal in drag.terminals {
                terminal.update(cx, |terminal, cx| terminal.resume_redraw(cx));
            }
        }
    }
}

// The kit's regular divider changes its panels on every move. Claim only its grab
// band, leaving the committed layout intact until the pointer is released.
pub(super) fn input(
    area: Area,
    axis: Axis,
    divider: &Entity<ResizableState>,
    cx: &mut Context<Desktop>,
) -> impl IntoElement {
    let layout = divider.clone();
    let divider = divider.clone();
    let desktop = cx.entity();
    canvas(
        move |bounds, window, cx| {
            let &[first, second] = layout.read(cx).sizes().as_slice() else {
                return None;
            };
            let band = match axis {
                Axis::Horizontal => Bounds::new(
                    bounds.origin + point(first - px(4.), px(0.)),
                    size(px(9.), bounds.size.height),
                ),
                Axis::Vertical => Bounds::new(
                    bounds.origin + point(px(0.), first - px(4.)),
                    size(bounds.size.width, px(9.)),
                ),
            };
            Some((
                window.insert_hitbox(band, HitboxBehavior::Normal),
                first,
                first + second,
            ))
        },
        move |_, hit, window, _| {
            let Some((hit, start, total)) = hit else {
                return;
            };
            let cursor = match axis {
                Axis::Horizontal => CursorStyle::ResizeLeftRight,
                Axis::Vertical => CursorStyle::ResizeUpDown,
            };
            window.set_cursor_style(cursor, &hit);
            let owner = desktop.clone();
            let state = divider.clone();
            window.on_mouse_event(move |e: &MouseDownEvent, phase, window, cx| {
                if phase.capture()
                    && e.button == MouseButton::Left
                    && hit.is_hovered_at(e.position, window)
                    && owner.read(cx).groups[area as usize].split.resize.is_none()
                {
                    owner.update(cx, |desktop, cx| {
                        let group = &mut desktop.groups[area as usize];
                        let terminals = group.split.terminals_for(&state, &group.tabs);
                        for terminal in &terminals {
                            terminal.update(cx, |terminal, _| terminal.pause_redraw());
                        }
                        group.split.resize = Some(DividerDrag {
                            divider: state.clone(),
                            guide: cx.new(|_| Guide {
                                axis,
                                start,
                                pointer_start: e.position.along(axis),
                                total,
                                offset: start,
                            }),
                            terminals,
                        });
                        cx.notify();
                    });
                    window.prevent_default();
                    cx.stop_propagation();
                }
            });
        },
    )
    .absolute()
    .inset_0()
    .size_full()
}

// Listen at the workspace so crossing a sibling pane doesn't lose the gesture.
// Only the guide entity changes during movement.
pub(super) fn track(
    area: Area,
    active: Option<&DividerDrag>,
    cx: &mut Context<Desktop>,
) -> impl IntoElement {
    let owner = cx.entity();
    let active_axis = active.map(|drag| drag.guide.read(cx).axis);
    canvas(
        move |bounds, window, _| {
            active_axis.map(|axis| {
                (
                    axis,
                    window.insert_hitbox(bounds, HitboxBehavior::BlockMouse),
                )
            })
        },
        move |_, active, window, _| {
            if let Some((axis, hit)) = active {
                let cursor = if axis == Axis::Horizontal {
                    CursorStyle::ResizeLeftRight
                } else {
                    CursorStyle::ResizeUpDown
                };
                window.set_cursor_style(cursor, &hit);
            }

            let desktop = owner.clone();
            window.on_mouse_event(move |e: &MouseMoveEvent, phase, _, cx| {
                if !phase.capture() {
                    return;
                }
                let Some(drag) = desktop.read(cx).groups[area as usize].split.resize.as_ref()
                else {
                    return;
                };
                if e.pressed_button == Some(MouseButton::Left) {
                    drag.guide.clone().update(cx, |guide, cx| {
                        let offset = guide.at(e.position);
                        if guide.offset != offset {
                            guide.offset = offset;
                            cx.notify();
                        }
                    });
                } else {
                    desktop.update(cx, |desktop, cx| {
                        desktop.groups[area as usize].split.end_resize(cx);
                        cx.notify();
                    });
                }
                cx.stop_propagation();
            });
            window.on_mouse_event(move |e: &MouseUpEvent, phase, window, cx| {
                if !phase.capture()
                    || e.button != MouseButton::Left
                    || owner.read(cx).groups[area as usize].split.resize.is_none()
                {
                    return;
                }
                owner.update(cx, |desktop, cx| {
                    if let Some(drag) = &desktop.groups[area as usize].split.resize {
                        let guide = drag.guide.read(cx);
                        let final_size = guide.at(e.position);
                        if final_size != guide.start {
                            drag.divider.update(cx, |state, cx| {
                                state.resize_panel(0, final_size, window, cx)
                            });
                        }
                    }
                    desktop.groups[area as usize].split.end_resize(cx);
                    cx.notify();
                });
                cx.stop_propagation();
            });
        },
    )
    .absolute()
    .inset_0()
    .size_full()
}
