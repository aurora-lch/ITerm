use super::{Area, Desktop, SessionTab, TabView, divider};
use crate::terminal_view::TerminalView;
use gpui_kit::{
    AnyElement, App, Axis, Bounds, Context, Entity, IntoElement, Pixels, Point, TestSupportExt,
    Window,
    base::ElementExt,
    component::{
        ActiveTheme, Placement,
        resizable::{ResizableState, h_resizable, resizable_panel, v_resizable},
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

/// Session entities remain owned by Desktop. The tree controls only their
/// placement and the tab visible in each pane.
pub(super) struct SplitLayout {
    root: Pane,
    next_pane: u64,
    pub(super) resize: Option<divider::DividerDrag>,
    tab_drag: Option<gpui_kit::WeakEntity<DraggedTerminal>>,
}

impl Default for SplitLayout {
    fn default() -> Self {
        Self {
            root: Pane::Tabs(PaneTabs::default()),
            next_pane: 1,
            resize: None,
            tab_drag: None,
        }
    }
}

#[derive(Default)]
struct PaneTabs {
    id: u64,
    tabs: Vec<u64>,
    active: Option<u64>,
}

impl PaneTabs {
    fn remove(&mut self, tab: u64) {
        let Some(i) = self.tabs.iter().position(|&id| id == tab) else {
            return;
        };
        self.tabs.remove(i);
        if self.active == Some(tab) {
            self.active = self.tabs.get(i).or_else(|| self.tabs.last()).copied();
        }
    }
}

enum Pane {
    Tabs(PaneTabs),
    Split {
        axis: Axis,
        sizes: Entity<ResizableState>,
        children: Box<[Pane; 2]>,
    },
}

impl Pane {
    fn first(&self) -> &PaneTabs {
        match self {
            Self::Tabs(tabs) => tabs,
            Self::Split { children, .. } => children[0].first(),
        }
    }

    fn find(&self, matches: &impl Fn(&PaneTabs) -> bool) -> Option<&PaneTabs> {
        match self {
            Self::Tabs(tabs) => matches(tabs).then_some(tabs),
            Self::Split { children, .. } => children.iter().find_map(|pane| pane.find(matches)),
        }
    }

    fn pane_mut(&mut self, id: u64) -> Option<&mut Self> {
        match self {
            Self::Tabs(tabs) if tabs.id == id => Some(self),
            Self::Split { children, .. } => children.iter_mut().find_map(|pane| pane.pane_mut(id)),
            _ => None,
        }
    }

    fn tabs_mut(&mut self, id: u64) -> Option<&mut PaneTabs> {
        match self.pane_mut(id)? {
            Self::Tabs(tabs) => Some(tabs),
            _ => None,
        }
    }

    // Only the leaf that just lost its final session can collapse. Promote the
    // other subtree intact, including its pane identities and divider ratios.
    fn collapse(&mut self, empty: u64) -> Option<u64> {
        let Self::Split { children, .. } = self else {
            return None;
        };
        for index in 0..2 {
            if matches!(&children[index], Self::Tabs(tabs) if tabs.id == empty && tabs.tabs.is_empty())
            {
                let sibling =
                    std::mem::replace(&mut children[1 - index], Self::Tabs(PaneTabs::default()));
                let adjacent = sibling.first().active;
                *self = sibling;
                return adjacent;
            }
            if let Some(adjacent) = children[index].collapse(empty) {
                return Some(adjacent);
            }
        }
        None
    }

    fn divider(&self, divider: &Entity<ResizableState>) -> Option<&Self> {
        let Self::Split {
            sizes, children, ..
        } = self
        else {
            return None;
        };
        if sizes == divider {
            Some(self)
        } else {
            children.iter().find_map(|pane| pane.divider(divider))
        }
    }
}

impl SplitLayout {
    pub(super) fn first_pane(&self) -> u64 {
        self.root.first().id
    }

    pub(super) fn has_pane(&self, pane: u64) -> bool {
        self.root.find(&|tabs| tabs.id == pane).is_some()
    }

    pub(super) fn pane_for(&self, tab: u64) -> Option<u64> {
        self.root
            .find(&|tabs| tabs.tabs.contains(&tab))
            .map(|tabs| tabs.id)
    }

    pub(super) fn active(&self, pane: u64) -> Option<u64> {
        self.root
            .find(&|tabs| tabs.id == pane)
            .and_then(|tabs| tabs.active)
    }

    pub(super) fn add(&mut self, tab: u64, pane: u64) {
        let pane = if self.has_pane(pane) {
            pane
        } else {
            self.first_pane()
        };
        if let Some(tabs) = self.root.tabs_mut(pane) {
            tabs.tabs.push(tab);
            tabs.active = Some(tab);
        }
    }

    pub(super) fn select(&mut self, tab: u64) {
        if let Some(pane) = self.pane_for(tab)
            && let Some(tabs) = self.root.tabs_mut(pane)
        {
            tabs.active = Some(tab);
        }
    }

    pub(super) fn remove(&mut self, tab: u64) -> Option<u64> {
        let pane = self.pane_for(tab)?;
        let tabs = self.root.tabs_mut(pane)?;
        tabs.remove(tab);
        tabs.active.or_else(|| self.root.collapse(pane))
    }

    fn merge(&mut self, tab: u64, pane: u64, before: Option<u64>) -> bool {
        let Some(source) = self.pane_for(tab) else {
            return false;
        };
        if !self.has_pane(pane) || before == Some(tab) {
            return false;
        }
        if source != pane {
            self.remove(tab);
        }
        let Some(tabs) = self.root.tabs_mut(pane) else {
            return false;
        };
        if source == pane {
            tabs.remove(tab);
        }
        let index = before
            .and_then(|id| tabs.tabs.iter().position(|&tab| tab == id))
            .unwrap_or(tabs.tabs.len());
        tabs.tabs.insert(index, tab);
        tabs.active = Some(tab);
        true
    }

    fn place(&mut self, tab: u64, pane: u64, edge: Placement, cx: &mut App) -> bool {
        let Some(target) = self.root.find(&|tabs| tabs.id == pane) else {
            return false;
        };
        if self.pane_for(tab).is_none() || target.tabs.as_slice() == [tab] {
            return false;
        }
        self.remove(tab);
        let Some(leaf) = self.root.pane_mut(pane) else {
            return false;
        };
        let new_pane = Pane::Tabs(PaneTabs {
            id: self.next_pane,
            tabs: vec![tab],
            active: Some(tab),
        });
        self.next_pane += 1;
        let original = std::mem::replace(leaf, Pane::Tabs(PaneTabs::default()));
        let children = match edge {
            Placement::Left | Placement::Top => [new_pane, original],
            Placement::Right | Placement::Bottom => [original, new_pane],
        };
        *leaf = Pane::Split {
            axis: edge.axis(),
            sizes: cx.new(|_| ResizableState::default()),
            children: Box::new(children),
        };
        true
    }

    pub(super) fn terminals_for(
        &self,
        divider: &Entity<ResizableState>,
        tabs: &[SessionTab],
    ) -> Vec<Entity<TerminalView>> {
        let Some(branch) = self.root.divider(divider) else {
            return Vec::new();
        };
        tabs.iter()
            .filter_map(|tab| match &tab.view {
                TabView::Terminal(view)
                    if branch.find(&|pane| pane.active == Some(tab.id)).is_some() =>
                {
                    Some(view.clone())
                }
                _ => None,
            })
            .collect()
    }

    pub(super) fn cancel_drag(&mut self, window: &mut Window, cx: &mut Context<Desktop>) -> bool {
        if self.resize.is_some() {
            self.end_resize(cx);
            cx.notify();
            return true;
        }
        self.tab_drag
            .take()
            .and_then(|drag| drag.upgrade())
            .is_some()
            && cx.stop_active_drag(window)
    }

    pub(super) fn render(&self, desktop: &Desktop, cx: &mut Context<Desktop>) -> AnyElement {
        div()
            .relative()
            .size_full()
            .child(self.render_pane(&self.root, desktop, cx))
            .when(matches!(self.root, Pane::Split { .. }), |workspace| {
                workspace.child(divider::track(self.resize.as_ref(), cx))
            })
            .into_any_element()
    }

    fn render_pane(&self, pane: &Pane, desktop: &Desktop, cx: &mut Context<Desktop>) -> AnyElement {
        match pane {
            Pane::Tabs(leaf) => {
                let tabs = &desktop.groups[Area::Terminal as usize].tabs;
                let content = leaf
                    .active
                    .map(|id| self.terminal(id, leaf, desktop, tabs, cx));
                div()
                    .id(("terminal-leaf", leaf.id as usize))
                    .test_support()
                    .size_full()
                    .flex()
                    .flex_col()
                    .min_w_0()
                    .min_h_0()
                    .child(desktop.render_terminal_pane(
                        leaf.id,
                        &leaf.tabs,
                        leaf.active,
                        content,
                        cx,
                    ))
                    .into_any_element()
            }
            Pane::Split {
                axis,
                sizes,
                children,
            } => {
                let key = ("terminal-split", sizes.entity_id());
                let group = match axis {
                    Axis::Horizontal => h_resizable(key),
                    Axis::Vertical => v_resizable(key),
                };
                let guide = self.resize.as_ref().filter(|drag| drag.divider == *sizes);
                let group = group
                    .with_state(sizes)
                    .children(children.iter().map(|child| {
                        resizable_panel()
                            .min_h_0()
                            .min_w_0()
                            .child(self.render_pane(child, desktop, cx))
                    }));
                div()
                    .relative()
                    .size_full()
                    .child(group)
                    .child(divider::input(*axis, sizes, cx))
                    .children(guide.map(|drag| drag.guide.clone()))
                    .into_any_element()
            }
        }
    }

    fn terminal(
        &self,
        id: u64,
        leaf: &PaneTabs,
        desktop: &Desktop,
        tabs: &[SessionTab],
        cx: &mut Context<Desktop>,
    ) -> AnyElement {
        let terminal = tabs
            .iter()
            .find(|tab| tab.id == id)
            .and_then(|tab| match &tab.view {
                TabView::Terminal(view) => Some(view.clone()),
                TabView::Files(_) => None,
            });
        // Measure once per frame. Both the preview and the drop use current pane
        // geometry and pointer position; canceling a drag leaves no pending target.
        let pane_id = leaf.id;
        let can_split_self = leaf.tabs.len() > 1;
        let bounds = Rc::new(Cell::new(Bounds::default()));
        let measured = bounds.clone();
        let preview_bounds = bounds.clone();
        let indicator = div().absolute().inset_0().drag_over::<DraggedTerminal>(
            move |style, source, window, cx| {
                let bounds = preview_bounds.get();
                if source.id == id && !can_split_self {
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
            .when(matches!(self.root, Pane::Split { .. }), |pane| {
                let color = if pane_id == desktop.active_terminal_pane {
                    cx.theme().ring
                } else {
                    cx.theme().border
                };
                pane.border_1().border_color(color)
            })
            .when_some(terminal, |pane, terminal| {
                pane.child(terminal.cached(gpui_kit::StyleRefinement::default().size_full()))
            })
            .on_prepaint(move |size, _, _| measured.set(size))
            .child(indicator)
            .on_drop(
                cx.listener(move |desktop, source: &DraggedTerminal, window, cx| {
                    if source.id == id && !can_split_self {
                        return;
                    }
                    let Some(edge) = drop_edge(bounds.get(), window.mouse_position()) else {
                        return;
                    };
                    if desktop.split.place(source.id, pane_id, edge, cx) {
                        desktop.activate_terminal_tab(source.id, window, cx);
                    }
                }),
            )
            .into_any_element()
    }
}

pub(super) fn drop_tab_bar(
    bar: impl IntoElement,
    pane: u64,
    cx: &mut Context<Desktop>,
) -> AnyElement {
    div()
        .id(("terminal-tab-target", pane as usize))
        .test_support()
        .w_full()
        .min_w_0()
        .drag_over::<DraggedTerminal>(|style, _, _, cx| style.bg(cx.theme().accent))
        .on_drop(
            cx.listener(move |desktop, item: &DraggedTerminal, window, cx| {
                if desktop.split.merge(item.id, pane, None) {
                    desktop.activate_terminal_tab(item.id, window, cx);
                }
            }),
        )
        .child(bar)
        .into_any_element()
}

pub(super) fn drop_on_tab(tab: Tab, pane: u64, before: u64, cx: &mut Context<Desktop>) -> Tab {
    tab.drag_over::<DraggedTerminal>(move |style, item, _, cx| {
        if item.id == before {
            style
        } else {
            style.border_l_2().border_color(cx.theme().ring)
        }
    })
    .on_drop(
        cx.listener(move |desktop, item: &DraggedTerminal, window, cx| {
            if desktop.split.merge(item.id, pane, Some(before)) {
                desktop.activate_terminal_tab(item.id, window, cx);
            }
            cx.stop_propagation();
        }),
    )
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

    fn tabs(layout: &SplitLayout, pane: u64) -> &[u64] {
        &layout.root.find(&|tabs| tabs.id == pane).unwrap().tabs
    }

    #[gpui_kit::test]
    fn each_pane_selects_and_orders_its_own_tabs(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let mut layout = SplitLayout::default();
            for tab in 10..=13 {
                layout.add(tab, 0);
            }
            assert!(layout.place(13, 0, Placement::Right, cx));
            layout.add(14, 1);
            layout.select(10);
            assert_eq!(layout.active(1), Some(14));
            assert!(layout.merge(14, 0, Some(11)));
            assert_eq!(tabs(&layout, 0), [10, 14, 11, 12]);
            assert_eq!(tabs(&layout, 1), [13]);
            assert_eq!(layout.active(0), Some(14));
            assert_eq!(layout.active(1), Some(13));
            assert!(layout.merge(13, 1, None));
            assert_eq!(tabs(&layout, 1), [13]);
            assert!(layout.merge(12, 0, Some(10)));
            assert_eq!(tabs(&layout, 0), [12, 10, 14, 11]);
            assert_eq!(layout.remove(12), Some(10));
            assert_eq!(layout.active(1), Some(13));
            assert!(layout.merge(13, 0, None));
            assert!(!layout.has_pane(1));
            assert_eq!(tabs(&layout, 0), [10, 14, 11, 13]);
        });
    }

    #[gpui_kit::test]
    fn nested_drop_preserves_other_panes_and_dividers_when_a_source_collapses(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            let mut layout = SplitLayout::default();
            for tab in 10..=13 {
                layout.add(tab, 0);
            }
            layout.place(11, 0, Placement::Left, cx);
            let Pane::Split { sizes, .. } = &layout.root else {
                panic!("expected divider")
            };
            let original = sizes.entity_id();
            layout.place(12, 0, Placement::Bottom, cx);
            assert!(layout.place(11, 2, Placement::Top, cx));
            assert!(!layout.has_pane(1));
            assert_eq!(layout.pane_for(11), Some(3));
            assert_eq!(layout.pane_for(12), Some(2));
            assert_eq!(tabs(&layout, 0), [10, 13]);
            let Pane::Split { sizes, .. } = &layout.root else {
                panic!("expected promoted subtree")
            };
            assert_ne!(sizes.entity_id(), original);
            let retained = sizes.entity_id();
            assert_eq!(layout.remove(11), Some(12));
            let Pane::Split { sizes, .. } = &layout.root else {
                panic!("expected outer divider")
            };
            assert_eq!(sizes.entity_id(), retained);
            assert_eq!(layout.remove(12), Some(13));
            layout.remove(13);
            assert!(!layout.place(10, 0, Placement::Top, cx));
            assert_eq!(layout.remove(10), None);
            assert!(layout.has_pane(0));
            assert!(tabs(&layout, 0).is_empty());
        });
    }
}
