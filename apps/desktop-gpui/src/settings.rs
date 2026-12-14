#[cfg(test)]
mod tests;

use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

use gpui_kit::{
    App, Context, Div, FocusHandle, Focusable, FontWeight, Global, PathPromptOptions, Role,
    Subscription, TestSupportExt, Window,
    component::{
        ActiveTheme, Icon, Sizable,
        form::Field,
        label::Label,
        radio::{Radio, RadioGroup},
        scroll::ScrollableElement,
    },
    div,
    prelude::*,
    relative, rems, rgb,
};
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;

use crate::{
    app::DesktopState,
    i18n::{LANGUAGES, tr, tr_args},
    icons::Glyph,
    terminal_palette::{DARK, LIGHT, NORD, TerminalPalette},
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

    pub(crate) fn choose_theme(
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

    fn choose_language(&mut self, language: Option<&'static str>, cx: &mut Context<Self>) {
        let state = cx.default_global::<DesktopState>();
        if state.language() == language {
            return;
        }
        let result = state.save_language(language);
        cx.global_mut::<Settings>().error = result.err().map(|error| {
            tr_args(
                "settings-language-save-error",
                &[("error", &error.to_string())],
            )
        });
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

fn section(title: &str, cx: &App) -> Div {
    div()
        .flex()
        .items_center()
        .gap_3()
        .font_weight(FontWeight::SEMIBOLD)
        .child(tr(title))
        .child(div().flex_1().h_px().bg(cx.theme().border))
}

fn miniature(palette: &TerminalPalette) -> Div {
    use terminal_alacritty::NamedColor::*;
    div()
        .flex_1()
        .min_w_0()
        .h_full()
        .flex()
        .bg(rgb(palette.background))
        .child(
            div()
                .w(gpui_kit::relative(0.22))
                .bg(palette.sample(BrightBlack).opacity(0.15)),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .justify_center()
                .gap_1p5()
                .px_2()
                .children(
                    [
                        (0.78, Magenta),
                        (0.6, Green),
                        (0.88, Foreground),
                        (0.46, Blue),
                    ]
                    .map(|(width, color)| {
                        div()
                            .h_1()
                            .rounded_sm()
                            .w(relative(width))
                            .bg(palette.sample(color))
                    }),
                ),
        )
}

fn theme_option(option: ThemePreference, selected: ThemePreference, cx: &App) -> Radio {
    let name = tr(option.label_key());
    let thumbnail = div()
        .h_20()
        .w_full()
        .flex()
        .overflow_hidden()
        .rounded(cx.theme().radius)
        .border_2()
        .border_color(if selected == option {
            cx.theme().ring
        } else {
            cx.theme().border
        })
        .map(|preview| match option {
            ThemePreference::System => preview.child(miniature(&LIGHT)).child(miniature(&DARK)),
            ThemePreference::Light => preview.child(miniature(&LIGHT)),
            ThemePreference::Dark => preview.child(miniature(&DARK)),
            ThemePreference::Nord => preview.child(miniature(&NORD)),
        });
    Radio::new(option.label_key())
        .small()
        .flex_1()
        .min_w(rems(7.))
        .cursor_pointer()
        .items_end()
        .accessibility_label(name.clone())
        .child(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(thumbnail)
                .child(div().text_sm().child(name)),
        )
}

fn terminal_sample(cx: &App) -> Div {
    use terminal_alacritty::NamedColor::*;
    let palette = TerminalPalette::active(cx);
    div()
        .flex()
        .flex_col()
        .rounded(cx.theme().radius)
        .overflow_hidden()
        .border_1()
        .border_color(cx.theme().border)
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .px_3()
                .py_2()
                .bg(cx.theme().tokens.tab_bar)
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(Icon::new(Glyph::Terminal).small())
                .child(tr("settings-preview")),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .p_4()
                .text_sm()
                .bg(rgb(palette.background))
                .text_color(rgb(palette.foreground))
                .font_family(cx.theme().mono_font_family.clone())
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(div().text_color(palette.sample(Green)).child("dev@host"))
                        .child(div().text_color(palette.sample(Blue)).child("~/ITerm"))
                        .child(div().text_color(palette.sample(Magenta)).child("main")),
                )
                .child("❯ git status --short")
                .child(
                    div()
                        .text_color(palette.sample(Yellow))
                        .child(" M src/main.rs"),
                )
                .child(
                    div()
                        .text_color(palette.sample(Green))
                        .child("A  tests/session.rs"),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .text_color(palette.sample(Green))
                        .child("❯")
                        .child(div().w_2().h_4().bg(rgb(palette.cursor))),
                ),
        )
}

impl Render for SettingsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let settings = cx.global::<Settings>();
        let error = settings
            .error
            .as_ref()
            .or(settings.directory.as_ref().err());
        let selected = ThemePreference::current(cx);
        let language = cx
            .try_global::<DesktopState>()
            .and_then(DesktopState::language);
        let choices = std::iter::once(None)
            .chain(LANGUAGES.iter().map(|&(tag, _)| Some(tag)))
            .collect::<Vec<_>>();
        let language_field = Field::new()
            .label(tr("settings-language"))
            .description(tr("settings-language-restart"))
            .child(
                RadioGroup::horizontal("settings-language")
                    .child(tr("settings-language-system"))
                    .children(LANGUAGES.iter().map(|&(_, name)| name))
                    .selected_index(choices.iter().position(|&tag| tag == language))
                    .on_change(cx.listener(move |this, index, _, cx| {
                        this.choose_language(choices[*index], cx);
                    })),
            );
        let theme = Field::new().label(tr("settings-theme")).child(
            RadioGroup::horizontal("settings-theme")
                .children(ThemePreference::OPTIONS.map(|option| theme_option(option, selected, cx)))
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
                    .items_center()
                    .when(
                        window.viewport_size().width / window.rem_size() < 50.,
                        |row| row.flex_col().items_start(),
                    )
                    .gap_2()
                    .min_w_0()
                    .w_full()
                    .when_some(settings.directory.as_ref().ok(), |el, path| {
                        el.child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .w_full()
                                .flex()
                                .items_center()
                                .gap_2()
                                .px_3()
                                .py_2()
                                .rounded(cx.theme().radius)
                                .border_1()
                                .border_color(cx.theme().input)
                                .bg(cx.theme().muted)
                                .child(Icon::new(Glyph::Folder).small())
                                .child(
                                    Label::new(path.display().to_string())
                                        .id("settings-current-directory")
                                        .text_sm()
                                        .font_family(cx.theme().mono_font_family.clone())
                                        .min_w_0()
                                        .flex_1()
                                        .truncate(),
                                ),
                        )
                    })
                    .child(
                        crate::ui::button("settings-choose-download-directory", !settings.choosing)
                            .label(tr("settings-choose-directory"))
                            .track_focus(&self.choose_folder)
                            .on_click(cx.listener(|this, _, _, cx| this.choose_directory(cx))),
                    ),
            );
        crate::ui::content_surface(cx)
            .size_full()
            .overflow_y_scrollbar()
            .text_color(cx.theme().foreground)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .p_6()
                    .mx_auto()
                    .w_full()
                    .max_w(rems(56.))
                    .gap_5()
                    .child(
                        Label::new(tr("settings-title"))
                            .text_xl()
                            .font_weight(FontWeight::SEMIBOLD),
                    )
                    .child(section("settings-appearance", cx))
                    .child(language_field)
                    .child(theme)
                    .child(terminal_sample(cx))
                    .child(section("sidebar-files", cx))
                    .child(field)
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
