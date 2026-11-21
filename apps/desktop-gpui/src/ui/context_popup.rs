use gpui_kit::{
    Anchor, Animation, AnimationExt, App, Context, DismissEvent, Entity, Focusable, HitboxBehavior,
    LongPressEvent, Pixels, Point, Subscription, TouchPhase, Window, anchored,
    base::{LayoutDirection, POPUP_PRIORITY, logical_anchor},
    canvas,
    component::{ActiveTheme, menu::PopupMenu},
    deferred, div,
    prelude::*,
    px,
};

pub(crate) struct ContextPopup {
    popup: Entity<PopupMenu>,
    position: Point<Pixels>,
    _dismiss: Subscription,
}

impl ContextPopup {
    pub(crate) fn open<T: 'static>(
        popup: Entity<PopupMenu>,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<T>,
        dismiss: impl Fn(&mut T) + 'static,
    ) -> Self {
        popup.focus_handle(cx).focus(window, cx);
        let subscription =
            cx.subscribe_in(&popup, window, move |view, _, _: &DismissEvent, _, cx| {
                dismiss(view);
                cx.notify();
            });
        cx.notify();
        Self {
            popup,
            position,
            _dismiss: subscription,
        }
    }

    pub(crate) fn overlay(
        menu: &mut Option<Self>,
        window: &Window,
        cx: &App,
    ) -> Option<impl IntoElement + use<>> {
        // A pane can remain alive after its menu loses focus or is unmounted.
        menu.take_if(|menu| !menu.popup.focus_handle(cx).is_focused(window));
        menu.as_ref().map(|menu| menu.render(window, cx))
    }

    fn render(&self, window: &Window, cx: &App) -> impl IntoElement + use<> {
        let motion = &cx.theme().motion;
        let surface = div().child(self.popup.clone());
        let surface = if motion.duration_normal.is_zero() || cx.reduce_motion() {
            surface.into_any_element()
        } else {
            let ease = motion.easing_enter.clone();
            surface
                .with_animation(
                    ("context-menu-entrance", self.popup.entity_id()),
                    Animation::new(motion.duration_normal).with_easing(move |t| ease.sample(t)),
                    |surface, opacity| surface.opacity(opacity),
                )
                .into_any_element()
        };
        let menu = anchored()
            .position(self.position)
            .anchor(logical_anchor(Anchor::TopLeft, LayoutDirection::global(cx)))
            .snap_to_window_with_margin(px(8.))
            .child(surface);
        let viewport = window.viewport_size();
        let layer = div()
            .w(viewport.width)
            .h(viewport.height)
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .child(menu);
        deferred(anchored().position(Point::default()).child(layer)).with_priority(POPUP_PRIORITY)
    }
}

pub(crate) fn menu_long_press(
    open: impl Fn(&Point<Pixels>, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    canvas(
        |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
        move |_, hitbox, window, _| {
            window.on_mouse_event(move |event: &LongPressEvent, phase, window, cx| {
                if phase.bubble()
                    && event.phase == TouchPhase::Started
                    && !window.default_prevented()
                    && hitbox.is_hovered_at(event.start_position, window)
                {
                    window.prevent_default();
                    open(&event.start_position, window, cx);
                }
            });
        },
    )
    .absolute()
    .inset_0()
}
