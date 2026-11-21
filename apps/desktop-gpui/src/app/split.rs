use super::{Area, Desktop, SessionTab, TabView, resize_preview::ResizePreview};
use gpui_kit::{
    AnyElement, App, Axis, Bounds, Context, Entity, Focusable, IntoElement, Pixels, Point,
    TestSupportExt, Window,
    base::{ElementExt, Transition, transition},
    component::{
        ActiveTheme, Placement,
        resizable::{
            ResizableState, h_resizable, resizable_panel, resize_handle_appearance, v_resizable,
        },
        tab::Tab,
    },
    div,
    prelude::*,
    px,
};

use std::{cell::Cell, rc::Rc};

#[derive(Clone)]
struct DraggedTerminal {
    id: u64,
    name: String,
}

impl Render for DraggedTerminal {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .rounded_md()
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .px_2()
            .py_1()
            .child(self.name.clone())
    }
}

pub(super) fn draggable_tab(tab: Tab, id: u64, name: &str, cx: &mut Context<Desktop>) -> Tab {
    let desktop = cx.weak_entity();
    tab.on_drag(
        DraggedTerminal {
            id,
            name: name.to_owned(),
        },
        move |item, _, _, cx| {
            let preview = cx.new(|_| item.clone());
            let _ = desktop.update(cx, |desktop, _| {
                desktop.split.tab_drag = Some(preview.downgrade())
            });
            preview
        },
    )
}

// A standalone terminal needs no entry. Only groups with two or more leaves
// own divider state. Existing branches keep that state across moves and tab switches.
#[derive(Default)]
pub(super) struct SplitLayout {
    groups: Vec<Pane>,
    resize: Option<Resize>,
    tab_drag: Option<gpui_kit::WeakEntity<DraggedTerminal>>,
}

struct Resize {
    divider: Entity<ResizableState>,
    panes: Vec<u64>,
    image: ResizePreview,
    progress: Cell<f32>,
    active: bool,
}

enum Pane {
    Terminal(u64),
    Split {
        axis: Axis,
        sizes: Entity<ResizableState>,
        pressed: Rc<Cell<bool>>,
        children: Box<[Pane; 2]>,
    },
}

impl Pane {
    fn contains(&self, id: u64) -> bool {
        match self {
            Self::Terminal(terminal) => *terminal == id,
            Self::Split { children, .. } => children.iter().any(|pane| pane.contains(id)),
        }
    }

    fn first(&self) -> u64 {
        match self {
            Self::Terminal(id) => *id,
            Self::Split { children, .. } => children[0].first(),
        }
    }

    // The caller has already located this leaf; collapse its immediate parent.
    fn detach(&mut self, id: u64) -> Option<u64> {
        let Self::Split { children, .. } = self else {
            return None;
        };
        for index in 0..2 {
            if matches!(children[index], Self::Terminal(leaf) if leaf == id) {
                let sibling = std::mem::replace(&mut children[1 - index], Self::Terminal(id));
                let neighbour = sibling.first();
                *self = sibling;
                return Some(neighbour);
            }
            if let Some(neighbour) = children[index].detach(id) {
                return Some(neighbour);
            }
        }
        None
    }

    fn divider_mut(&mut self, divider: &Entity<ResizableState>) -> Option<&mut Self> {
        if matches!(self, Self::Split { sizes, .. } if sizes == divider) {
            return Some(self);
        }
        let Self::Split { children, .. } = self else {
            return None;
        };
        children
            .iter_mut()
            .find_map(|child| child.divider_mut(divider))
    }

    fn leaf_mut(&mut self, id: u64) -> Option<&mut Pane> {
        match self {
            Self::Terminal(current) if *current == id => Some(self),
            Self::Split { children, .. } => {
                children.iter_mut().find_map(|child| child.leaf_mut(id))
            }
            _ => None,
        }
    }
}

impl SplitLayout {
    pub(super) fn remove(&mut self, id: u64) -> Option<u64> {
        let index = self.groups.iter().position(|group| group.contains(id))?;
        let neighbour = self.groups[index].detach(id);
        if matches!(self.groups[index], Pane::Terminal(_)) {
            self.groups.swap_remove(index);
        }
        neighbour
    }

    fn place(&mut self, id: u64, target: u64, edge: Placement, cx: &mut App) {
        if id == target {
            return;
        }
        self.remove(id);
        let children = match edge {
            Placement::Left | Placement::Top => [Pane::Terminal(id), Pane::Terminal(target)],
            Placement::Right | Placement::Bottom => [Pane::Terminal(target), Pane::Terminal(id)],
        };
        let split = Pane::Split {
            axis: edge.axis(),
            sizes: cx.new(|_| ResizableState::default()),
            pressed: Default::default(),
            children: Box::new(children),
        };
        if let Some(leaf) = self
            .groups
            .iter_mut()
            .find_map(|group| group.leaf_mut(target))
        {
            *leaf = split;
        } else {
            self.groups.push(split);
        }
    }

    pub(super) fn end_resize(&mut self, window: &mut Window, cx: &mut App) {
        if let Some(resize) = self.resize.take() {
            if resize.active {
                self.cancel_divider(&resize.divider, window, cx);
            }
            resize.image.release(window);
        }
    }

    fn cancel_divider(
        &mut self,
        divider: &Entity<ResizableState>,
        window: &mut Window,
        cx: &mut App,
    ) {
        stop_divider(divider, window, cx);
        cx.stop_active_drag(window);
        if let Some(Pane::Split { sizes: state, .. }) = self
            .groups
            .iter_mut()
            .find_map(|group| group.divider_mut(divider))
        {
            // A press below GPUI's drag threshold still has a pending mouse-down.
            // A fresh handle identity discards it and keeps the exact panel sizes.
            let retained = state.read(cx).clone();
            *state = cx.new(|_| retained);
        }
    }

    pub(super) fn cancel_drag(&mut self, window: &mut Window, cx: &mut Context<Desktop>) -> bool {
        if let Some(resize) = self.resize.as_mut().filter(|resize| resize.active) {
            let divider = resize.divider.clone();
            resize.active = false;
            self.cancel_divider(&divider, window, cx);
            cx.notify();
            return true;
        }
        self.tab_drag
            .take()
            .and_then(|drag| drag.upgrade())
            .is_some()
            && cx.stop_active_drag(window)
    }

    pub(super) fn render(
        &self,
        selected: u64,
        tabs: &[SessionTab],
        window: &mut Window,
        cx: &mut Context<Desktop>,
    ) -> AnyElement {
        let active = self.resize.as_ref().is_some_and(|resize| resize.active);
        let progress = transition(
            "terminal-resize-opacity",
            if active { 1.0_f32 } else { 0.0 },
            Transition::new(cx.theme().motion.duration_fast),
            window,
            cx,
        );
        if let Some(resize) = &self.resize {
            resize.progress.set(progress);
        }
        if self.resize.is_some() && !active && progress == 0. {
            let desktop = cx.weak_entity();
            window.defer(cx, move |window, cx| {
                let _ = desktop.update(cx, |desktop, cx| {
                    if desktop
                        .split
                        .resize
                        .as_ref()
                        .is_some_and(|resize| !resize.active)
                    {
                        desktop.split.end_resize(window, cx);
                        cx.notify();
                    }
                });
            });
        }
        if let Some(group) = self.groups.iter().find(|group| group.contains(selected)) {
            self.render_pane(group, selected, tabs, progress, cx)
        } else {
            self.terminal(selected, None, tabs, progress, cx)
        }
    }

    fn render_pane(
        &self,
        pane: &Pane,
        selected: u64,
        tabs: &[SessionTab],
        progress: f32,
        cx: &mut Context<Desktop>,
    ) -> AnyElement {
        match pane {
            Pane::Terminal(id) => self.terminal(*id, Some(selected), tabs, progress, cx),
            Pane::Split {
                axis,
                sizes,
                children,
                pressed,
            } => {
                let key = ("terminal-split", sizes.entity_id());
                let group = match axis {
                    Axis::Horizontal => h_resizable(key),
                    Axis::Vertical => v_resizable(key),
                };
                let desktop = cx.weak_entity();
                let divider = sizes.clone();
                let pressed = pressed.clone();
                let appearance = resize_handle_appearance();
                group
                    .with_state(sizes)
                    .with_handle_appearance(Rc::new(move |handle, window, cx| {
                        let active = handle.is_active();
                        if pressed.replace(active) != active {
                            let desktop = desktop.clone();
                            let divider = divider.clone();
                            window.defer(cx, move |window, cx| {
                                let _ = desktop.update(cx, |desktop, cx| {
                                    desktop.resize_changed(divider, active, window, cx);
                                });
                            });
                        }
                        appearance(handle, window, cx)
                    }))
                    .children(children.iter().map(|child| {
                        resizable_panel()
                            .min_h_0()
                            .min_w_0()
                            .child(self.render_pane(child, selected, tabs, progress, cx))
                    }))
                    .into_any_element()
            }
        }
    }

    fn terminal(
        &self,
        id: u64,
        selected: Option<u64>,
        tabs: &[SessionTab],
        progress: f32,
        cx: &mut Context<Desktop>,
    ) -> AnyElement {
        let terminal = tabs
            .iter()
            .find(|tab| tab.id == id)
            .and_then(|tab| match &tab.view {
                TabView::Terminal(view) => Some(view.clone()),
                TabView::Files(_) => None,
            });
        let resize = self
            .resize
            .as_ref()
            .filter(|resize| (resize.active || progress > 0.) && resize.panes.contains(&id));
        let live = resize.is_none_or(|resize| !resize.active);
        // Measure once per frame. Both the preview and the drop use current pane
        // geometry and pointer position; canceling a drag leaves no pending target.
        let bounds = Rc::new(Cell::new(Bounds::default()));
        let measured = bounds.clone();
        let preview_bounds = bounds.clone();
        let indicator = div().absolute().inset_0().drag_over::<DraggedTerminal>(
            move |style, source, window, cx| {
                let bounds = preview_bounds.get();
                if source.id == id {
                    return style;
                }
                let Some(edge) = drop_edge(bounds, window.mouse_position()) else {
                    return style;
                };
                let style = style.border_color(cx.theme().ring.opacity(0.22));
                match edge {
                    Placement::Left => style.border_l(bounds.size.width / 2.),
                    Placement::Right => style.border_r(bounds.size.width / 2.),
                    Placement::Top => style.border_t(bounds.size.height / 2.),
                    Placement::Bottom => style.border_b(bounds.size.height / 2.),
                }
            },
        );
        div()
            .id(("terminal-pane", id as usize))
            .test_support()
            .relative()
            .size_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .when_some(selected, |pane, selected| {
                let color = if id == selected {
                    cx.theme().ring
                } else {
                    cx.theme().border
                };
                pane.border_1().border_color(color)
            })
            .when_some(terminal, |pane, terminal| {
                if live {
                    pane.child(terminal)
                } else {
                    pane.track_focus(&terminal.focus_handle(cx))
                }
            })
            .when_some(resize, |pane, resize| {
                pane.child(resize.image.element(id, progress, !resize.active))
            })
            .on_prepaint(move |size, _, _| measured.set(size))
            .child(indicator)
            .on_drop(
                cx.listener(move |desktop, source: &DraggedTerminal, window, cx| {
                    if source.id == id {
                        return;
                    }
                    let Some(edge) = drop_edge(bounds.get(), window.mouse_position()) else {
                        return;
                    };
                    let group = &mut desktop.groups[Area::Terminal as usize];
                    if group.tabs.iter().any(|tab| tab.id == source.id)
                        && group.tabs.iter().any(|tab| tab.id == id)
                    {
                        desktop.split.place(source.id, id, edge, cx);
                        group.selected = Some(source.id);
                        desktop.focus_active(window, cx);
                        desktop.update_title(window, cx);
                        cx.notify();
                    }
                }),
            )
            .into_any_element()
    }
}

// The resizable component tracks its drag separately from the platform drag
// payload. Complete it at its current size when a structural change or Escape
// interrupts the normal mouse-up.
fn stop_divider(divider: &Entity<ResizableState>, window: &mut Window, cx: &mut App) {
    divider.update(cx, |state, cx| {
        if let Some(width) = state.sizes().first().copied() {
            state.resize_panel(0, width, window, cx);
        }
    });
}

impl Desktop {
    fn resize_changed(
        &mut self,
        divider: Entity<ResizableState>,
        active: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(resize) = &mut self.split.resize
            && resize.divider == divider
        {
            if active && !resize.active {
                resize.image.rebase(
                    window,
                    pane_bounds(
                        &self.groups[Area::Terminal as usize].tabs,
                        &resize.panes,
                        cx,
                    ),
                    resize.progress.get(),
                );
            }
            resize.active = active;
            if !active {
                stop_divider(&divider, window, cx);
                self.focus_active(window, cx);
            }
            cx.notify();
            return;
        }
        if !active || self.area != Some(Area::Terminal) {
            return;
        }
        let terminals = &self.groups[Area::Terminal as usize];
        if terminals.show_picker {
            return;
        }
        let Some(branch) = terminals.selected.and_then(|selected| {
            self.split
                .groups
                .iter_mut()
                .find(|group| group.contains(selected))
                .and_then(|group| group.divider_mut(&divider))
        }) else {
            return;
        };
        let panes: Vec<_> = terminals
            .tabs
            .iter()
            .filter(|tab| branch.contains(tab.id))
            .map(|tab| tab.id)
            .collect();
        let image = ResizePreview::capture(window, pane_bounds(&terminals.tabs, &panes, cx));
        self.split.end_resize(window, cx);
        self.split.resize = Some(Resize {
            divider,
            image,
            panes,
            progress: Cell::new(0.),
            active: true,
        });
        cx.notify();
    }
}

fn pane_bounds<'a>(
    tabs: &'a [SessionTab],
    ids: &'a [u64],
    cx: &'a App,
) -> impl Iterator<Item = (u64, Bounds<Pixels>)> + 'a {
    tabs.iter().filter_map(|tab| match &tab.view {
        TabView::Terminal(view) if ids.contains(&tab.id) => {
            Some((tab.id, view.read(cx).viewport_bounds()))
        }
        _ => None,
    })
}

// Compare relative distances so wide or narrow panes still offer four usable
// edges. The center is a neutral target, where releasing the tab cancels a move.
fn drop_edge(bounds: Bounds<Pixels>, position: Point<Pixels>) -> Option<Placement> {
    if !bounds.contains(&position) || bounds.size.width <= px(0.) || bounds.size.height <= px(0.) {
        return None;
    }
    let x = (position.x - bounds.origin.x) / bounds.size.width;
    let y = (position.y - bounds.origin.y) / bounds.size.height;
    let distances = [
        (x, Placement::Left),
        (1. - x, Placement::Right),
        (y, Placement::Top),
        (1. - y, Placement::Bottom),
    ];
    let (distance, edge) = distances.into_iter().min_by(|a, b| a.0.total_cmp(&b.0))?;
    (distance < 1. / 3.).then_some(edge)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::TestAppContext;

    #[gpui_kit::test]
    fn moving_a_nested_pane_preserves_other_dividers_and_collapses_its_source(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            let mut layout = SplitLayout::default();
            layout.place(2, 1, Placement::Right, cx);
            let Pane::Split { sizes, .. } = &layout.groups[0] else {
                panic!("expected divider")
            };
            let original = sizes.entity_id();
            layout.place(3, 1, Placement::Bottom, cx);
            layout.place(5, 4, Placement::Top, cx);
            layout.place(3, 4, Placement::Left, cx);
            assert_eq!(layout.groups.len(), 2);
            let Pane::Split {
                sizes, children, ..
            } = &layout.groups[0]
            else {
                panic!("expected first group")
            };
            assert_eq!(sizes.entity_id(), original);
            assert!(matches!(
                &**children,
                [Pane::Terminal(1), Pane::Terminal(2)]
            ));
            assert_eq!(layout.remove(3), Some(4));
            assert_eq!(layout.remove(5), Some(4));
            assert_eq!(layout.groups.len(), 1);
            assert_eq!(layout.remove(2), Some(1));
            assert!(layout.groups.is_empty());
        });
    }
}
