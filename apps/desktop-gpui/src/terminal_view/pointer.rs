use super::TerminalView;
use gpui_kit::{
    Context, Entity, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point,
    Window,
};
use std::time::Duration;
use terminal_alacritty::{Scroll, SelectionType, Side};

impl TerminalView {
    fn cell_at(&self, position: Point<Pixels>) -> (usize, usize, Side) {
        let local = position - self.bounds.origin;
        let x = (f32::from(local.x) / self.metrics.width).max(0.);
        let y = (f32::from(local.y) / self.metrics.height).max(0.);
        let columns = self.terminal.lock().size().columns;
        let side = if x >= f32::from(columns) || x.fract() >= 0.5 {
            Side::Right
        } else {
            Side::Left
        };
        (y as usize, x as usize, side)
    }

    pub(super) fn begin_selection(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus.focus(window, cx);
        self.finish_drag();
        let kind = match event.click_count {
            2 => SelectionType::Semantic,
            3.. => SelectionType::Lines,
            _ => SelectionType::Simple,
        };
        let (row, column, side) = self.cell_at(event.position);
        self.terminal
            .lock()
            .start_selection(kind, row, column, side);
        self.drag_position = Some(event.position);
        cx.notify();
    }

    pub(super) fn finish_drag(&mut self) {
        self.drag_position = None;
        self.edge_scroll = None;
    }

    pub(super) fn extend_drag(&mut self) {
        if let Some(position) = self.drag_position {
            let (row, column, side) = self.cell_at(position);
            self.terminal.lock().update_selection(row, column, side);
        }
    }

    fn move_drag(&mut self, position: Point<Pixels>) -> bool {
        let previous = self.drag_position.replace(position);
        let (row, column, side) = self.cell_at(position);
        // Output can scroll a stationary anchor between press and release.
        if previous.is_some_and(|point| self.cell_at(point) == (row, column, side)) {
            return false;
        }
        self.terminal.lock().update_selection(row, column, side);
        true
    }

    // Window-level tracking keeps a drag anchored when the pointer crosses
    // the gutter or leaves the grid, including release outside the viewport.
    pub(super) fn track_drag(view: &Entity<Self>, window: &mut Window) {
        let moving = view.clone();
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
            if phase.capture() && moving.read(cx).drag_position.is_some() {
                moving.update(cx, |view, cx| {
                    if event.dragging() && view.focus.is_focused(window) {
                        if view.move_drag(event.position) {
                            cx.notify();
                        }
                        view.schedule_edge_scroll(window, cx);
                    } else {
                        view.finish_drag();
                    }
                });
            }
        });
        let released = view.clone();
        window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
            if phase.capture()
                && event.button == MouseButton::Left
                && released.read(cx).drag_position.is_some()
            {
                released.update(cx, |view, cx| {
                    if view.move_drag(event.position) {
                        cx.notify();
                    }
                    view.finish_drag();
                });
            }
        });
    }

    fn edge_scroll_lines(&self) -> i32 {
        let Some(position) = self.drag_position else {
            return 0;
        };
        let y = f32::from(position.y - self.bounds.origin.y);
        let height = f32::from(self.bounds.size.height);
        let offset = self.terminal.lock().content().display_offset;
        if y < 0. && offset < self.terminal.lock().history_size() {
            ((-y / self.metrics.height).ceil() as i32).clamp(1, 8)
        } else if y >= height && offset > 0 {
            -(((y - height) / self.metrics.height).ceil() as i32).clamp(1, 8)
        } else {
            0
        }
    }

    fn schedule_edge_scroll(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.edge_scroll_lines() == 0 {
            self.edge_scroll = None;
        } else if self.edge_scroll.is_none() {
            self.edge_scroll = Some(cx.spawn_in(window, async move |view, cx| {
                loop {
                    cx.background_executor()
                        .timer(Duration::from_millis(40))
                        .await;
                    let keep_scrolling = cx.update(|window, cx| {
                        view.update(cx, |view, cx| {
                            let lines = view.edge_scroll_lines();
                            if !view.focus.is_focused(window) || !window.is_window_active() {
                                view.finish_drag();
                                return false;
                            }
                            if lines == 0 {
                                view.edge_scroll = None;
                                return false;
                            }
                            view.terminal.lock().scroll_display(Scroll::Delta(lines));
                            view.extend_drag();
                            cx.notify();
                            true
                        })
                        .unwrap_or(false)
                    });
                    if !matches!(keep_scrolling, Ok(true)) {
                        break;
                    }
                }
            }));
        }
    }
}
