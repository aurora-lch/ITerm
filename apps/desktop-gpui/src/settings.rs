#[cfg(test)]
mod tests;

use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

use gpui_kit::{
    App, Context, Div, Entity, FocusHandle, Focusable, FontWeight, Global, PathPromptOptions, Role,
    SharedString, Subscription, TestSupportExt, Window,
    component::{
        ActiveTheme, Icon, IndexPath, Sizable,
        button::ButtonVariants,
        label::Label,
        radio::{Radio, RadioGroup},
        scroll::ScrollableElement,
        select::{Select, SelectEvent, SelectItem, SelectState},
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

#[derive(Clone)]
struct Language(Option<&'static str>);
impl SelectItem for Language {
    type Value = Option<&'static str>;
    fn render(&self, _: &mut Window, _: &mut App) -> impl IntoElement {
        div().child(self.title())
    }
    fn value(&self) -> &Self::Value {
        &self.0
    }
    fn title(&self) -> SharedString {
        let tag = self.0.unwrap_or_else(iterm_files::ui_locale);
        let name = LANGUAGES
            .iter()
            .find(|&&(key, _)| key == tag)
            .map_or("English", |&(_, name)| name);
        if self.0.is_none() {
            format!("{} ({name})", tr("settings-language-system")).into()
        } else {
            name.into()
        }
    }
}

pub(crate) struct SettingsPage {
    language: Entity<SelectState<Vec<Language>>>,
    initial_language: Option<&'static str>,
    _language: Subscription,
    language_error: Option<String>,
    theme_error: Option<String>,
    choose_folder: FocusHandle,
    _settings: Subscription,
}

impl SettingsPage {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        if !cx.has_global::<Settings>() {
            cx.set_global(Settings::from_system());
        }
        let initial_language = cx
            .try_global::<DesktopState>()
            .and_then(DesktopState::language);
        let choices: Vec<_> = std::iter::once(Language(None))
            .chain(LANGUAGES.iter().map(|&(tag, _)| Language(Some(tag))))
            .collect();
        let ix = choices
            .iter()
            .position(|l| l.0 == initial_language)
            .map(IndexPath::new);
        let language = cx.new(|cx| SelectState::new(choices, ix, window, cx));
        let subscription = cx.subscribe_in(&language, window, |this, select, event, window, cx| {
            let SelectEvent::Confirm(value) = event;
            this.choose_language(value.flatten(), cx);
            if this.language_error.is_some() {
                let saved = cx.global::<DesktopState>().language();
                select.update(cx, |s, cx| s.set_selected_value(&saved, window, cx));
            }
            cx.notify();
        });
        Self {
            language,
            initial_language,
            _language: subscription,
            theme_error: None,
            language_error: None,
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
        self.theme_error = match result {
            Ok(()) => {
                theme.apply(Some(window), cx);
                None
            }
            Err(error) => Some(tr_args(
                "settings-theme-save-error",
                &[("error", &error.to_string())],
            )),
        };
        cx.notify();
    }

    fn choose_language(&mut self, language: Option<&'static str>, cx: &mut Context<Self>) {
        let state = cx.default_global::<DesktopState>();
        if state.language() == language {
            return;
        }
        let result = state.save_language(language);
        self.language_error = result.err().map(|error| {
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

fn setting_row(label: &str, help: &str, control: impl IntoElement, compact: bool, cx: &App) -> Div {
    div()
        .flex()
        .items_start()
        .p_4()
        .gap_4()
        .when(compact, |row| row.flex_col().gap_2().items_stretch())
        .child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .when(!compact, |labels| labels.w(rems(13.75)).flex_none())
                .child(div().font_weight(FontWeight::MEDIUM).child(tr(label)))
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(tr(help)),
                ),
        )
        .child(
            div()
                .min_w_0()
                .when(!compact, |controls| controls.flex_1())
                .child(control),
        )
}

fn field_error(id: &'static str, error: &str, cx: &App) -> impl IntoElement + use<> {
    div()
        .id(id)
        .test_support()
        .role(Role::Alert)
        .aria_label(error.to_owned())
        .text_xs()
        .text_color(cx.theme().danger)
        .child(error.to_owned())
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
        .rounded(cx.theme().radius)
        .border_1()
        .border_color(cx.theme().border)
        .px_3()
        .py_2()
        .text_xs()
        .font_family(cx.theme().mono_font_family.clone())
        .bg(rgb(palette.background))
        .text_color(rgb(palette.foreground))
        .child(
            div()
                .flex()
                .flex_wrap()
                .child(div().text_color(palette.sample(Green)).child("dev@host:"))
                .child(div().text_color(palette.sample(Blue)).child("~/ITerm"))
                .child("$ ls --color"),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap_x_3()
                .child(div().text_color(palette.sample(Blue)).child("assets"))
                .child(div().text_color(palette.sample(Blue)).child("config"))
                .child(div().text_color(palette.sample(Green)).child("deploy.sh"))
                .child(
                    div()
                        .text_color(palette.sample(Red))
                        .child("release.tar.gz"),
                )
                .child("README.md"),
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
        let compact = window.viewport_size().width / window.rem_size() < 68.;
        let theme = cx.theme();
        let group = || {
            div()
                .rounded(theme.radius)
                .border_1()
                .border_color(theme.border)
                .bg(theme.background)
        };
        let title = |key| {
            div()
                .mt_3()
                .text_color(theme.muted_foreground)
                .font_weight(FontWeight::SEMIBOLD)
                .child(tr(key))
        };
        let controls = || div().flex().flex_col().gap_2().min_w_0();
        let language_control = controls()
            .child(
                // Constrain the container so Select measures the same width for both surfaces.
                div().w(rems(16.)).max_w_full().child(
                    Select::new(&self.language)
                        .id("settings-language")
                        .accessibility_label(tr("settings-language"))
                        .menu_max_h(rems(12.)),
                ),
            )
            .when_some(self.language_error.as_deref(), |col, error| {
                col.child(field_error("language-error", error, cx))
            })
            .when(language != self.initial_language, |col| {
                col.child(
                    div()
                        .flex()
                        .gap_2()
                        .items_center()
                        .rounded(theme.radius)
                        .px_2()
                        .py_1()
                        .bg(theme.accent)
                        .text_color(theme.accent_foreground)
                        .text_xs()
                        .child(Icon::new(Glyph::Info).small())
                        .child(div().flex_1().min_w_0().child(tr_args(
                            "settings-language-pending",
                            &[("language", Language(language).title().as_ref())],
                        )))
                        .child(
                            crate::ui::button("restart-now", true)
                                .small()
                                .label(tr("settings-restart"))
                                .on_click(|_, window, cx| {
                                    window.dispatch_action(Box::new(crate::app::Restart), cx)
                                }),
                        ),
                )
            });
        let theme_control = controls().child(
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
        let theme_control = theme_control
            .child(terminal_sample(cx))
            .when_some(self.theme_error.as_deref(), |col, error| {
                col.child(field_error("theme-error", error, cx))
            });
        let directory = controls()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .when_some(settings.directory.as_ref().ok(), |row, path| {
                        row.child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .min_w_32()
                                .flex_1()
                                .h_8()
                                .px_2()
                                .rounded(theme.radius)
                                .border_1()
                                .border_color(if error.is_some() {
                                    theme.danger
                                } else {
                                    theme.input
                                })
                                .child(Icon::new(Glyph::Folder).small())
                                .child(
                                    Label::new(path.display().to_string())
                                        .id("settings-current-directory")
                                        .text_xs()
                                        .font_family(theme.mono_font_family.clone())
                                        .flex_1()
                                        .min_w_0()
                                        .truncate(),
                                ),
                        )
                    })
                    .child(
                        crate::ui::button("settings-choose-download-directory", !settings.choosing)
                            .label(tr("settings-choose-directory"))
                            .track_focus(&self.choose_folder)
                            .on_click(cx.listener(|this, _, _, cx| this.choose_directory(cx))),
                    )
                    .when_some(settings.directory.as_ref().ok().cloned(), |row, path| {
                        row.child(
                            crate::ui::button("show-downloads", true)
                                .ghost()
                                .label(crate::ui::show_folder_label())
                                .on_click(move |_, _, cx| cx.open_with_system(&path)),
                        )
                    }),
            )
            .when_some(error, |col, error| {
                col.child(field_error("settings-error", error, cx))
            });
        crate::ui::content_surface(cx)
            .bg(theme.list_head)
            .size_full()
            .overflow_y_scrollbar()
            .text_color(theme.foreground)
            .text_sm()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .p_6()
                    .mx_auto()
                    .w_full()
                    .max_w(rems(57.))
                    .gap_2()
                    .child(
                        Label::new(tr("settings-title"))
                            .text_lg()
                            .font_weight(FontWeight::SEMIBOLD),
                    )
                    .child(title("settings-appearance"))
                    .child(
                        group()
                            .child(setting_row(
                                "settings-theme",
                                "settings-theme-help",
                                theme_control,
                                compact,
                                cx,
                            ))
                            .child(div().h_px().bg(theme.border))
                            .child(setting_row(
                                "settings-language",
                                "settings-language-restart",
                                language_control,
                                compact,
                                cx,
                            )),
                    )
                    .child(title("sidebar-files"))
                    .child(group().child(setting_row(
                        "settings-download-directory",
                        "settings-download-help",
                        directory,
                        compact,
                        cx,
                    ))),
            )
    }
}
