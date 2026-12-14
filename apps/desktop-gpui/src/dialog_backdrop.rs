use gpui_kit::{
    App, Context, IntoElement, ObjectFit, Render, RenderImage, StyledImage, Window,
    base::{
        Root, RootPlugin,
        motion::{Presence, Transition},
    },
    component::{ActiveTheme, WindowExt},
    div, img,
    prelude::*,
};
use image::{Frame, RgbaImage, imageops};
use std::sync::Arc;

pub(crate) fn init(cx: &mut App) {
    Root::register_plugin(cx, |_, _| DialogBackdrop::default());
}

#[derive(Default)]
struct DialogBackdrop {
    open: bool,
    image: Option<Arc<RenderImage>>,
}

impl RootPlugin for DialogBackdrop {}

impl Render for DialogBackdrop {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let open = window.has_active_dialog(cx);
        if open && !self.open && self.image.is_none() {
            // The last completed frame still contains only the workspace.
            // A renderer without readback keeps the kit's normal modal scrim.
            self.image = window
                .render_to_image()
                .ok()
                .map(|frame| Arc::new(blurred_backdrop(&frame, window.scale_factor())));
        }
        self.open = open;
        let layer = div().absolute().inset_0();
        let Some(image) = self.image.as_ref() else {
            return layer;
        };
        let motion = &cx.theme().motion;
        let easing = motion.easing_enter.clone();
        let fade = Presence::new("dialog-backdrop", open)
            .transition(Transition::new(motion.duration_normal).ease(move |t| easing.sample(t)))
            .sample(window, cx);
        if fade.should_render() {
            layer.child(
                img(image.clone())
                    .size_full()
                    .object_fit(ObjectFit::Fill)
                    .opacity(fade.progress),
            )
        } else {
            if let Some(image) = self.image.take() {
                let _ = window.drop_image(image);
            }
            layer
        }
    }
}

pub(crate) fn blurred_backdrop(frame: &RgbaImage, scale: f32) -> RenderImage {
    // One texture pixel per four logical pixels keeps the six-pixel blur
    // consistent across displays and the cached texture small on Retina.
    let reduced = |pixels: u32| ((pixels as f32 / (4. * scale)).round() as u32).max(1);
    let small = imageops::thumbnail(frame, reduced(frame.width()), reduced(frame.height()));
    render_image(imageops::fast_blur(&small, 1.5))
}

pub(crate) fn render_image(mut rgba: RgbaImage) -> RenderImage {
    for pixel in rgba.pixels_mut() {
        pixel.0.swap(0, 2); // RenderImage expects BGRA.
    }
    RenderImage::new([Frame::new(rgba)])
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    #[test]
    fn blur_softens_an_edge_and_preserves_its_color_at_each_display_scale() {
        for scale in [1, 2] {
            let frame = RgbaImage::from_fn(64 * scale, 32 * scale, |x, _| {
                Rgba([if x < 32 * scale { 0 } else { 255 }, 0, 0, 255])
            });
            let image = blurred_backdrop(&frame, scale as f32);
            let row = &image.as_bytes(0).unwrap()[..16 * 4];
            assert_eq!(&row[..4], &[0, 0, 0, 255]);
            assert!((1..255).contains(&row[7 * 4 + 2]));
            assert_eq!(&row[15 * 4..], &[0, 0, 255, 255]);
        }
    }
}
