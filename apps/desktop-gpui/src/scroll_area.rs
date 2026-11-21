use gpui_kit::{
    Div, ElementId,
    component::scroll::{Scrollbar, ScrollbarHandle, ScrollbarMode},
    div,
    prelude::*,
};

/// Overlay a persistent vertical scrollbar on content tracked by the same handle.
pub fn with_vertical_scrollbar(
    id: impl Into<ElementId>,
    handle: &(impl ScrollbarHandle + Clone),
    content: impl IntoElement,
) -> Div {
    div()
        .relative()
        .flex()
        .flex_col()
        .min_h_0()
        .child(content)
        .child(
            Scrollbar::vertical(handle)
                .id(id)
                .mode(ScrollbarMode::Always),
        )
}
