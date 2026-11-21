use std::{collections::HashMap, sync::Arc};

use gpui_kit::{
    AnyElement, Bounds, ObjectFit, Pixels, RenderImage, StyledImage, TestSupportExt, Window, div,
    img, prelude::*, rgb,
};
use image::{GenericImageView, RgbaImage, imageops};

use crate::{
    dialog_backdrop::{blurred_backdrop, render_image},
    terminal_preview::{BACKGROUND, COMPOSITION_BACKGROUND},
};

#[derive(Default)]
pub(super) struct ResizePreview {
    panes: HashMap<u64, PaneImages>,
}

struct PaneImages {
    sharp: Arc<RenderImage>,
    blurred: Arc<RenderImage>,
    captured_blur: f32,
}

impl ResizePreview {
    pub(super) fn capture(
        window: &mut Window,
        panes: impl Iterator<Item = (u64, Bounds<Pixels>)>,
    ) -> Self {
        let mut panes = panes.filter(|(_, bounds)| !bounds.is_empty()).peekable();
        if panes.peek().is_none() {
            return Self::default();
        }
        let Ok(frame) = window.render_to_image() else {
            return Self::default();
        };
        let scale = window.scale_factor();
        Self {
            panes: panes
                .filter_map(|(id, bounds)| Some((id, pane_images(&frame, bounds, scale)?)))
                .collect(),
        }
    }

    // A second drag can begin while the reflowed live terminal is showing
    // through a fading preview. Freeze that visible composite as the new base.
    pub(super) fn rebase(
        &mut self,
        window: &mut Window,
        panes: impl Iterator<Item = (u64, Bounds<Pixels>)>,
        progress: f32,
    ) {
        if self.panes.is_empty() || progress >= 1. {
            return;
        }
        let Ok(frame) = window.render_to_image() else {
            return;
        };
        for (id, bounds) in panes {
            if let Some(images) = self.panes.get_mut(&id)
                && let Some(crop) = pane_crop(&frame, bounds, window.scale_factor())
            {
                let sharp = std::mem::replace(&mut images.sharp, Arc::new(render_image(crop)));
                images.captured_blur = progress;
                let _ = window.drop_image(sharp);
            }
        }
    }

    pub(super) fn element(&self, id: u64, progress: f32, releasing: bool) -> AnyElement {
        let progress = progress.clamp(0., 1.);
        let images = self.panes.get(&id);
        let layer = div()
            .id(("terminal-resize-preview", id as usize))
            .test_support()
            .size_full()
            .overflow_hidden();

        // During the drag the cached frame replaces the terminal. On release
        // only the translucent layer remains, letting the resized live grid show through.
        let layer = if releasing {
            layer.absolute().inset_0()
        } else {
            layer.relative().bg(rgb(BACKGROUND)).when_some(
                images.filter(|_| progress < 1.),
                |pane, images| {
                    pane.child(
                        img(images.sharp.clone())
                            .size_full()
                            .object_fit(ObjectFit::Fill),
                    )
                },
            )
        };
        let mix = if releasing {
            progress
        } else {
            images.map_or(progress, |images| {
                remaining_blur(images.captured_blur, progress)
            })
        };
        layer
            .when(mix > 0., |pane| {
                let blurred = div().absolute().inset_0().opacity(mix);
                pane.child(match images {
                    Some(images) => blurred.child(
                        img(images.blurred.clone())
                            .size_full()
                            .object_fit(ObjectFit::Fill),
                    ),
                    None => blurred.bg(rgb(COMPOSITION_BACKGROUND)),
                })
            })
            .into_any_element()
    }

    pub(super) fn release(self, window: &mut Window) {
        for images in self.panes.into_values() {
            let _ = window.drop_image(images.sharp);
            let _ = window.drop_image(images.blurred);
        }
    }
}

fn pane_images(frame: &RgbaImage, bounds: Bounds<Pixels>, scale: f32) -> Option<PaneImages> {
    let sharp = pane_crop(frame, bounds, scale)?;
    Some(PaneImages {
        blurred: Arc::new(blurred_backdrop(&sharp, scale.min(1.))),
        sharp: Arc::new(render_image(sharp)),
        captured_blur: 0.,
    })
}

// If the frozen base already contains a fraction b of the blur, compositing
// another fraction q gives b + (1-b)*q. Solve for q to preserve the visible
// opacity as the same animation reverses direction.
fn remaining_blur(base: f32, progress: f32) -> f32 {
    if base >= 1. {
        1.
    } else {
        ((progress - base) / (1. - base)).clamp(0., 1.)
    }
}

fn pane_crop(frame: &RgbaImage, bounds: Bounds<Pixels>, scale: f32) -> Option<RgbaImage> {
    if !scale.is_finite() || scale <= 0. {
        return None;
    }
    // Round both edges in window-local device pixels so adjoining crops agree
    // at fractional scaling. A pending frame may be smaller than the viewport.
    let edge = |value: Pixels, limit: u32| ((f32::from(value) * scale).round() as u32).min(limit);
    let left = edge(bounds.left(), frame.width());
    let top = edge(bounds.top(), frame.height());
    let right = edge(bounds.right(), frame.width());
    let bottom = edge(bounds.bottom(), frame.height());
    if right <= left || bottom <= top {
        return None;
    }
    let crop = frame.view(left, top, right - left, bottom - top);
    // Keep the sharp snapshot at logical resolution on HiDPI screens. The
    // blur uses the same pixels, so the window only needs one readback per drag.
    let logical = |pixels: u32| ((pixels as f32 / scale).round() as u32).max(1);
    let (width, height) = crop.dimensions();
    Some(if scale <= 1. {
        crop.to_image()
    } else {
        imageops::thumbnail(&*crop, logical(width), logical(height))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{point, px, size};
    use image::Rgba;

    fn bounds(x: f32, y: f32, w: f32, h: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(x), px(y)), size(px(w), px(h)))
    }

    #[test]
    fn crops_only_the_requested_pane_at_fractional_display_scale() {
        let frame = RgbaImage::from_fn(96, 96, |x, y| {
            if x >= 24 && y >= 30 {
                Rgba([200, 80, 35, 255])
            } else {
                Rgba([0, 255, 0, 255])
            }
        });
        let images = pane_images(&frame, bounds(16., 20., 80., 80.), 1.5).unwrap();
        for texture in [images.sharp, images.blurred] {
            assert!(
                texture
                    .as_bytes(0)
                    .unwrap()
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .all(|px| *px == [35, 80, 200, 255])
            );
        }
    }

    #[test]
    fn sharp_and_blurred_snapshots_keep_distinct_detail() {
        let frame = RgbaImage::from_fn(128, 64, |x, _| {
            Rgba([if x < 64 { 0 } else { 255 }, 0, 0, 255])
        });
        let images = pane_images(&frame, bounds(0., 0., 64., 32.), 2.).unwrap();
        let sharp = images.sharp.as_bytes(0).unwrap();
        let blurred = images.blurred.as_bytes(0).unwrap();
        assert_eq!(sharp.len(), 64 * 32 * 4);
        assert_eq!(blurred.len(), 16 * 8 * 4);
        assert_eq!(sharp[31 * 4 + 2], 0);
        assert_eq!(sharp[32 * 4 + 2], 255);
        assert!((1..255).contains(&blurred[7 * 4 + 2]));
    }

    #[test]
    fn reversing_on_a_partly_blurred_frame_keeps_its_initial_appearance() {
        let base = 0.4;
        assert_eq!(remaining_blur(base, base), 0.);
        let midway = remaining_blur(base, 0.7);
        assert!((base + midway * (1. - base) - 0.7).abs() < f32::EPSILON);
        assert_eq!(remaining_blur(base, 1.), 1.);
    }

    #[test]
    fn missing_pixels_use_the_opaque_fallback() {
        let frame = RgbaImage::new(24, 24);
        assert!(pane_images(&frame, bounds(-20., 0., 8., 4.), 1.).is_none());
        assert!(pane_images(&frame, bounds(24., 0., 8., 4.), 1.).is_none());
        assert!(pane_images(&frame, bounds(0., 0., 0., 4.), 1.).is_none());
        assert!(pane_images(&frame, bounds(-2., -2., 8., 8.), 1.).is_some());
    }
}
