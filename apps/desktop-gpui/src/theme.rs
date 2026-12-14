use gpui_kit::{
    App, Window,
    component::{Theme, ThemeConfig, ThemeMode, ThemeSet},
};
use serde::{Deserialize, Serialize};

use crate::app::DesktopState;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ThemePreference {
    Light,
    Dark,
    Nord,
    #[default]
    #[serde(other)]
    System,
}

impl ThemePreference {
    pub(crate) const OPTIONS: [Self; 4] = [Self::System, Self::Light, Self::Dark, Self::Nord];

    pub(crate) fn label_key(self) -> &'static str {
        match self {
            Self::System => "settings-theme-system",
            Self::Light => "settings-theme-light",
            Self::Dark => "settings-theme-dark",
            Self::Nord => "settings-theme-nord",
        }
    }

    pub(crate) fn current(cx: &App) -> Self {
        cx.try_global::<DesktopState>()
            .map(DesktopState::theme)
            .unwrap_or_default()
    }

    pub(crate) fn apply(self, window: Option<&mut Window>, cx: &mut App) {
        let palettes: ThemeSet = serde_json::from_str(include_str!("../assets/themes/violet.json"))
            .expect("bundled desktop themes must be valid");
        let theme = Theme::global_mut(cx);
        for palette in palettes.themes {
            match palette.mode {
                ThemeMode::Light => theme.light_theme = palette.into(),
                ThemeMode::Dark => theme.dark_theme = palette.into(),
            }
        }
        if self == Self::Nord {
            let nord: ThemeConfig =
                serde_json::from_str(include_str!("../assets/themes/nord.json"))
                    .expect("bundled Nord theme must be valid");
            theme.dark_theme = nord.into();
        }
        match self {
            Self::System => Theme::sync_system_appearance(window, cx),
            Self::Light => Theme::change(ThemeMode::Light, window, cx),
            Self::Dark | Self::Nord => Theme::change(ThemeMode::Dark, window, cx),
        }
    }

    pub(crate) fn sync_system(window: &mut Window, cx: &mut App) {
        if Self::current(cx) == Self::System {
            Theme::sync_system_appearance(Some(window), cx);
        }
    }
}
