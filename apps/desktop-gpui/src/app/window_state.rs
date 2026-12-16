use std::{cell::Cell, fs::File, io, path::PathBuf, rc::Rc};

use gpui_kit::{
    App, Bounds, Context, DisplayId, Global, Pixels, Size, Window, WindowBounds, px, size,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{i18n::LANGUAGES, settings::write_json, theme::ThemePreference};

const FILE_NAME: &str = "state.json";
const DEFAULT_SIZE: Size<Pixels> = size(px(1080.), px(720.));
pub(super) const MIN_SIZE: Size<Pixels> = size(px(640.), px(480.));

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct WindowState {
    display: Option<Uuid>,
    bounds: Bounds<Pixels>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
struct SavedState {
    #[serde(flatten)]
    window: Option<WindowState>,
    #[serde(default)]
    theme: ThemePreference,
    #[serde(default)]
    language: LanguagePreference,
    #[serde(default)]
    sidebar_width: Option<f32>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
struct LanguagePreference(Option<&'static str>);

impl<'de> Deserialize<'de> for LanguagePreference {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // Only known tags can be used as catalog directory names.
        let language = Option::<String>::deserialize(deserializer)?;
        let tag = LANGUAGES
            .iter()
            .find_map(|&(tag, _)| (Some(tag) == language.as_deref()).then_some(tag));
        Ok(Self(tag))
    }
}

#[derive(Default)]
pub(crate) struct DesktopState {
    directory: Option<PathBuf>,
    saved: Cell<SavedState>,
}

impl Global for DesktopState {}

impl DesktopState {
    pub(crate) fn load(directory: Option<PathBuf>) -> Self {
        let mut saved: SavedState = directory
            .as_ref()
            .and_then(|directory| File::open(directory.join(FILE_NAME)).ok())
            .and_then(|file| serde_json::from_reader(file).ok())
            .unwrap_or_default();
        saved.window = saved.window.filter(|window| window.valid());
        Self {
            directory,
            saved: Cell::new(saved),
        }
    }

    pub(super) fn window(&self) -> Option<WindowState> {
        self.saved.get().window
    }

    pub(super) fn sidebar_width(&self) -> f32 {
        self.saved
            .get()
            .sidebar_width
            .unwrap_or(14.5)
            .clamp(12., 18.)
    }

    pub(super) fn set_sidebar_width(&self, width: f32) {
        self.saved.set(SavedState {
            sidebar_width: Some(width),
            ..self.saved.get()
        });
    }

    pub(crate) fn theme(&self) -> ThemePreference {
        self.saved.get().theme
    }

    pub(crate) fn language(&self) -> Option<&'static str> {
        self.saved.get().language.0
    }

    fn save(&self, state: SavedState) -> io::Result<()> {
        let directory = self
            .directory
            .as_deref()
            .ok_or_else(|| io::Error::other(crate::i18n::tr("settings-no-home")))?;
        write_json(directory, FILE_NAME, &state)?;
        self.saved.set(state);
        Ok(())
    }

    pub(crate) fn save_theme(&self, theme: ThemePreference) -> io::Result<()> {
        self.save(SavedState {
            theme,
            ..self.saved.get()
        })
    }

    pub(crate) fn save_language(&self, language: Option<&'static str>) -> io::Result<()> {
        self.save(SavedState {
            language: LanguagePreference(language),
            ..self.saved.get()
        })
    }
}

impl WindowState {
    fn valid(&self) -> bool {
        let bounds = self.bounds;
        bounds.origin.x.as_f32().is_finite()
            && bounds.origin.y.as_f32().is_finite()
            && bounds.size.width.as_f32().is_finite()
            && bounds.size.height.as_f32().is_finite()
            && bounds.size.width > px(0.)
            && bounds.size.height > px(0.)
    }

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

fn capture(window: &Window, display: Option<Uuid>, state: &DesktopState) {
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
        state.saved.set(SavedState {
            window: Some(WindowState { display, bounds }),
            ..state.saved.get()
        });
    }
}

pub(super) fn track<T: 'static>(window: &mut Window, cx: &mut Context<T>) {
    let display_uuid = |window: &Window, cx: &App| window.display(cx).and_then(|d| d.uuid().ok());
    let display = Rc::new(Cell::new(display_uuid(window, cx)));
    capture(window, display.get(), cx.global::<DesktopState>());

    cx.observe_window_bounds(window, {
        let display = display.clone();
        move |_, window, cx| capture(window, display.get(), cx.global::<DesktopState>())
    })
    .detach();
    window
        .observe_window_display(move |window, cx| {
            display.set(display_uuid(window, cx));
            capture(window, display.get(), cx.global::<DesktopState>());
        })
        .detach();

    // Closing the last window can drop Desktop before the app quits.
    let app: &App = cx;
    app.on_app_quit(|cx| {
        let state = cx.global::<DesktopState>();
        if state.directory.is_some()
            && let Err(error) = state.save(state.saved.get())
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
        let load = || DesktopState::load(Some(path.to_owned()));
        let state = WindowState {
            display: Some(Uuid::new_v4()),
            bounds: Bounds::new(point(px(-900.), px(50.)), size(px(810.), px(620.))),
        };
        assert_eq!(load().window(), None);
        write_json(path, FILE_NAME, &state).unwrap();
        assert_eq!(load().window(), Some(state));
        assert_eq!(load().theme(), ThemePreference::System);
        assert_eq!(load().language(), None);
        let prefs = load();
        assert_eq!(prefs.sidebar_width(), 14.5);
        prefs.set_sidebar_width(16.25);
        prefs.save_theme(ThemePreference::Nord).unwrap();
        assert_eq!(load().sidebar_width(), 16.25);
        prefs.set_sidebar_width(45.);
        assert_eq!(prefs.sidebar_width(), 18.);
        let mut future = serde_json::to_value(state).unwrap();
        future["theme"] = "future-preset".into();
        future["language"] = "../../unknown".into();
        write_json(path, FILE_NAME, &future).unwrap();
        assert_eq!(load().window(), Some(state));
        assert_eq!(load().theme(), ThemePreference::System);
        assert_eq!(load().language(), None);
        let mut invalid = state;
        invalid.bounds.size.height = px(0.);
        write_json(path, FILE_NAME, &invalid).unwrap();
        assert_eq!(load().window(), None);
        std::fs::write(path.join(FILE_NAME), b"{").unwrap();
        assert_eq!(load().window(), None);
    }

    #[gpui_kit::test]
    fn closing_from_fullscreen_keeps_last_windowed_size(cx: &mut gpui_kit::TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        let mut app = cx.new_app();
        app.update(|cx| cx.set_global(DesktopState::load(Some(directory.path().to_owned()))));
        let handle = app.add_window(|window, cx| {
            track(window, cx);
            gpui_kit::Empty
        });
        let normal = size(px(810.), px(620.));
        app.simulate_window_resize(handle.into(), normal);
        handle
            .update(&mut app, |_, window, _| window.toggle_fullscreen())
            .unwrap();
        app.run_until_parked();
        app.simulate_window_resize(handle.into(), size(px(1600.), px(900.)));
        app.update(|cx| {
            cx.global::<DesktopState>()
                .save_theme(ThemePreference::Nord)
                .unwrap()
        });
        let immediate = DesktopState::load(Some(directory.path().to_owned()));
        assert_eq!(immediate.window().unwrap().bounds.size, normal);
        assert_eq!(immediate.theme(), ThemePreference::Nord);
        handle
            .update(&mut app, |_, window, _| window.remove_window())
            .unwrap();
        app.quit();

        let restored = DesktopState::load(Some(directory.path().to_owned()));
        assert_eq!(restored.theme(), ThemePreference::Nord);
        let saved = restored.window().unwrap();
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
