#[cfg(test)]
mod tests;

use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

use gpui_kit::{
    App, Context, FocusHandle, Focusable, FontWeight, Global, PathPromptOptions, Role,
    Subscription, TestSupportExt, Window,
    component::{
        ActiveTheme,
        form::{Field, Form},
        label::Label,
        radio::RadioGroup,
        scroll::ScrollableElement,
    },
    div,
    prelude::*,
};
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;

use crate::{
    app::DesktopState,
    i18n::{tr, tr_args},
    theme::ThemePreference,
};

#[derive(Deserialize, Serialize)]
struct SettingsFile {
    download_directory: PathBuf,
}

struct Settings {
    config_directory: Option<PathBuf>,
    directory: Result<PathBuf, String>,
    choosing: bool,
    error: Option<String>,
}

impl Global for Settings {}

impl Settings {
    fn from_system() -> Self {
        Self::load(dirs::home_dir(), dirs::download_dir())
    }

    fn load(home: Option<PathBuf>, system_download: Option<PathBuf>) -> Self {
        let home = home.filter(|path| path.is_absolute());
        let config_directory = home.as_ref().map(|path| path.join(".ITerm"));
        let directory = read_settings(config_directory.as_deref()).and_then(|stored| {
            stored
                .or_else(|| system_download.filter(|path| path.is_absolute()))
                .or_else(|| home.map(|path| path.join("Downloads")))
                .ok_or_else(|| tr("settings-no-download-directory"))
        });
        Self {
            config_directory,
            directory,
            choosing: false,
            error: None,
        }
    }
}

fn read_settings(config_directory: Option<&Path>) -> Result<Option<PathBuf>, String> {
    let Some(config_directory) = config_directory else {
        return Ok(None);
    };
    let file = match fs::File::open(config_directory.join("settings.json")) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(tr_args(
                "settings-read-error",
                &[("error", &error.to_string())],
            ));
        }
    };
    let settings: SettingsFile = serde_json::from_reader(file)
        .map_err(|error| tr_args("settings-read-error", &[("error", &error.to_string())]))?;
    if !settings.download_directory.is_absolute() {
        return Err(tr("settings-invalid-directory"));
    }
    Ok(Some(settings.download_directory))
}

pub(crate) fn write_json(
    config_directory: &Path,
    name: &str,
    value: &impl Serialize,
) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.recursive(true).create(config_directory)?;
    let mut file = NamedTempFile::new_in(config_directory)?;
    serde_json::to_writer_pretty(&mut file, value)?;
    file.write_all(b"\n")?;
    file.as_file().sync_all()?;
    file.persist(config_directory.join(name))?;
    Ok(())
}

fn save_directory(config_directory: Option<&Path>, directory: PathBuf) -> Result<PathBuf, String> {
    let config_directory = config_directory.ok_or_else(|| tr("settings-no-home"))?;
    if !directory.is_absolute() {
        return Err(tr("settings-invalid-directory"));
    }
    let settings = SettingsFile {
        download_directory: directory,
    };
    write_json(config_directory, "settings.json", &settings)
        .map_err(|error| tr_args("settings-save-error", &[("error", &error.to_string())]))?;
    Ok(settings.download_directory)
}

pub(crate) fn download_directory(cx: &App) -> Result<PathBuf, String> {
    cx.try_global::<Settings>().map_or_else(
        || Settings::from_system().directory,
        |settings| settings.directory.clone(),
    )
}

#[cfg(test)]
pub(crate) fn set_test_download_directory(directory: &Path, cx: &mut App) {
    cx.set_global(Settings {
        config_directory: Some(directory.join(".ITerm")),
        directory: Ok(directory.to_owned()),
        choosing: false,
        error: None,
    });
}

pub(crate) struct SettingsPage {
    choose_folder: FocusHandle,
    _settings: Subscription,
}

impl SettingsPage {
    pub(crate) fn new(cx: &mut Context<Self>) -> Self {
        if !cx.has_global::<Settings>() {
            cx.set_global(Settings::from_system());
        }
        Self {
            choose_folder: cx.focus_handle().tab_stop(true),
            _settings: cx.observe_global::<Settings>(|_, cx| cx.notify()),
        }
    }

    fn choose_theme(
        &mut self,
        theme: ThemePreference,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if theme == ThemePreference::current(cx) {
            return;
        }
        let result = cx.default_global::<DesktopState>().save_theme(theme);
        cx.global_mut::<Settings>().error = match result {
            Ok(()) => {
                theme.apply(Some(window), cx);
                None
            }
            Err(error) => Some(tr_args(
                "settings-theme-save-error",
                &[("error", &error.to_string())],
            )),
        };
    }

    fn choose_directory(&mut self, cx: &mut Context<Self>) {
        let settings = cx.global_mut::<Settings>();
        if settings.choosing {
            return;
        }
        settings.choosing = true;
        let config_directory = settings.config_directory.clone();
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(tr("settings-picker-confirm").into()),
        });
        cx.spawn(async move |_, cx| {
            let selection: gpui_kit::Result<_> =
                async { Ok(picker.await??.and_then(|paths| paths.into_iter().next())) }.await;
            let result = match selection {
                Ok(Some(directory)) => {
                    cx.background_spawn(async move {
                        save_directory(config_directory.as_deref(), directory).map(Some)
                    })
                    .await
                }
                Ok(None) => Ok(None),
                Err(error) => Err(tr_args(
                    "settings-picker-error",
                    &[("error", &error.to_string())],
                )),
            };
            cx.update(|cx| {
                let settings = cx.global_mut::<Settings>();
                settings.choosing = false;
                match result {
                    Ok(Some(directory)) => {
                        settings.directory = Ok(directory);
                        settings.error = None;
                    }
                    Ok(None) => {}
                    Err(error) => settings.error = Some(error),
                }
            });
        })
        .detach();
    }
}

impl Focusable for SettingsPage {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.choose_folder.clone()
    }
}

impl Render for SettingsPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let settings = cx.global::<Settings>();
        let error = settings
            .error
            .as_ref()
            .or(settings.directory.as_ref().err());
        let selected = ThemePreference::current(cx);
        let theme = Field::new().label(tr("settings-theme")).child(
            RadioGroup::horizontal("settings-theme")
                .children(ThemePreference::OPTIONS.map(|option| tr(option.label_key())))
                .selected_index(
                    ThemePreference::OPTIONS
                        .iter()
                        .position(|option| *option == selected),
                )
                .on_change(cx.listener(|this, index, window, cx| {
                    this.choose_theme(ThemePreference::OPTIONS[*index], window, cx);
                })),
        );
        let field = Field::new()
            .min_w_0()
            .label(tr("settings-download-directory"))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .items_start()
                    .gap_2()
                    .min_w_0()
                    .w_full()
                    .when_some(settings.directory.as_ref().ok(), |el, path| {
                        el.child(
                            Label::new(path.display().to_string())
                                .id("settings-current-directory")
                                .text_sm()
                                .text_color(cx.theme().muted_foreground)
                                .w_full(),
                        )
                    })
                    .child(
                        crate::ui::button("settings-choose-download-directory", !settings.choosing)
                            .label(tr("settings-choose-directory"))
                            .track_focus(&self.choose_folder)
                            .on_click(cx.listener(|this, _, _, cx| this.choose_directory(cx))),
                    ),
            );
        div()
            .size_full()
            .min_w_0()
            .min_h_0()
            .overflow_y_scrollbar()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .p_6()
                    .gap_5()
                    .child(
                        Label::new(tr("settings-title"))
                            .text_xl()
                            .font_weight(FontWeight::SEMIBOLD),
                    )
                    .child(Form::new().child(theme).child(field))
                    .when_some(error, |el, error| {
                        el.child(
                            div()
                                .id("settings-error")
                                .role(Role::Alert)
                                .aria_label(error.clone())
                                .text_sm()
                                .text_color(cx.theme().danger)
                                .child(error.clone())
                                .test_support(),
                        )
                    }),
            )
    }
}
