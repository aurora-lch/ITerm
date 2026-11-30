use std::{
    cell::Cell,
    fs::File,
    path::{Path, PathBuf},
    rc::Rc,
};

use gpui_kit::{App, Bounds, Context, DisplayId, Pixels, Size, Window, WindowBounds, px, size};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::settings::write_json;

const FILE_NAME: &str = "state.json";
const DEFAULT_SIZE: Size<Pixels> = size(px(1080.), px(720.));
pub(super) const MIN_SIZE: Size<Pixels> = size(px(640.), px(480.));

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct WindowState {
    display: Option<Uuid>,
    bounds: Bounds<Pixels>,
}

pub(super) fn load(directory: &Path) -> Option<WindowState> {
    let file = File::open(directory.join(FILE_NAME)).ok()?;
    let state: WindowState = serde_json::from_reader(file).ok()?;
    let bounds = state.bounds;
    (bounds.origin.x.as_f32().is_finite()
        && bounds.origin.y.as_f32().is_finite()
        && bounds.size.width.as_f32().is_finite()
        && bounds.size.height.as_f32().is_finite()
        && bounds.size.width > px(0.)
        && bounds.size.height > px(0.))
    .then_some(state)
}

impl WindowState {
    fn fit(self, visible: Bounds<Pixels>, same_display: bool) -> Bounds<Pixels> {
        let size = self.bounds.size.max(&MIN_SIZE).min(&visible.size);
        if !same_display {
            return Bounds::centered_at(visible.center(), size);
        }
        let last_origin = visible.bottom_right() - size.into();
        Bounds::new(
            self.bounds.origin.clamp(&visible.origin, &last_origin),
            size,
        )
    }
}

pub(super) fn placement(saved: Option<WindowState>, cx: &App) -> (Option<DisplayId>, WindowBounds) {
    if let Some(state) = saved {
        let original = state.display.and_then(|uuid| {
            cx.displays()
                .into_iter()
                .find(|display| display.uuid().ok() == Some(uuid))
        });
        let same_display = original.is_some();
        if let Some(display) = original.or_else(|| cx.primary_display()) {
            let bounds = state.fit(display.visible_bounds(), same_display);
            return (Some(display.id()), WindowBounds::Windowed(bounds));
        }
    }
    (None, WindowBounds::centered(None, DEFAULT_SIZE, cx))
}

fn capture(window: &Window, display: Option<Uuid>, latest: &Cell<Option<WindowState>>) {
    if window.is_fullscreen() || window.is_maximized() {
        return;
    }
    let WindowBounds::Windowed(bounds) = window.window_bounds() else {
        return;
    };
    // AppKit opens a content rect but reports the outer frame. Use its
    // content size so the title bar is not added again on every launch.
    #[cfg(target_os = "macos")]
    let bounds = Bounds::new(bounds.origin, window.viewport_size());
    if bounds.size.width > px(0.) && bounds.size.height > px(0.) {
        latest.set(Some(WindowState { display, bounds }));
    }
}

pub(super) fn track<T: 'static>(directory: PathBuf, window: &mut Window, cx: &mut Context<T>) {
    let display_uuid = |window: &Window, cx: &App| window.display(cx).and_then(|d| d.uuid().ok());
    let display = Rc::new(Cell::new(display_uuid(window, cx)));
    let latest = Rc::new(Cell::new(None));
    capture(window, display.get(), &latest);

    cx.observe_window_bounds(window, {
        let display = display.clone();
        let latest = latest.clone();
        move |_, window, _| capture(window, display.get(), &latest)
    })
    .detach();
    window
        .observe_window_display({
            let latest = latest.clone();
            move |window, cx| {
                display.set(display_uuid(window, cx));
                capture(window, display.get(), &latest);
            }
        })
        .detach();

    // Closing the last window can drop Desktop before the app quits.
    let app: &App = cx;
    app.on_app_quit(move |_| {
        if let Some(state) = latest.get()
            && let Err(error) = write_json(&directory, FILE_NAME, &state)
        {
            eprintln!("Failed to save window state: {error}");
        }
        std::future::ready(())
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::point;

    #[test]
    fn state_survives_restart_and_invalid_files_use_defaults() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path();
        let state = WindowState {
            display: Some(Uuid::new_v4()),
            bounds: Bounds::new(point(px(-900.), px(50.)), size(px(810.), px(620.))),
        };
        assert_eq!(load(path), None);
        write_json(path, FILE_NAME, &state).unwrap();
        assert_eq!(load(path), Some(state));
        let mut invalid = state;
        invalid.bounds.size.height = px(0.);
        write_json(path, FILE_NAME, &invalid).unwrap();
        assert_eq!(load(path), None);
        std::fs::write(path.join(FILE_NAME), b"{").unwrap();
        assert_eq!(load(path), None);
    }

    #[gpui_kit::test]
    fn closing_from_fullscreen_keeps_last_windowed_size(cx: &mut gpui_kit::TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        let mut app = cx.new_app();
        let handle = app.add_window(|window, cx| {
            track(directory.path().to_owned(), window, cx);
            gpui_kit::Empty
        });
        let normal = size(px(810.), px(620.));
        app.simulate_window_resize(handle.into(), normal);
        handle
            .update(&mut app, |_, window, _| window.toggle_fullscreen())
            .unwrap();
        app.run_until_parked();
        app.simulate_window_resize(handle.into(), size(px(1600.), px(900.)));
        handle
            .update(&mut app, |_, window, _| window.remove_window())
            .unwrap();
        app.quit();

        let saved = load(directory.path()).unwrap();
        assert_eq!(saved.bounds.size, normal);
        cx.update(|cx| {
            let (_, restored) = placement(Some(saved), cx);
            assert!(matches!(restored, WindowBounds::Windowed(bounds) if bounds.size == normal));
        });
    }

    #[test]
    fn restores_on_original_display_and_fits_changed_displays() {
        let visible = Bounds::new(point(px(-1280.), px(25.)), size(px(1280.), px(900.)));
        let state = WindowState {
            display: None,
            bounds: Bounds::new(point(px(-1000.), px(40.)), size(px(800.), px(600.))),
        };
        assert_eq!(state.fit(visible, true), state.bounds);
        assert_eq!(
            state.fit(visible, false),
            Bounds::centered_at(visible.center(), state.bounds.size)
        );
        let smaller = Bounds::new(point(px(0.), px(25.)), MIN_SIZE);
        assert_eq!(state.fit(smaller, false), smaller);
        assert_eq!(state.fit(smaller, true), smaller);
    }
}
