mod app;
mod connection;
mod connection_dialog;
mod connection_picker;
mod dialog_backdrop;
mod files_backend;
mod files_window;
mod i18n;
mod icons;
mod input;
mod saved_connections;
mod scroll_area;
mod session;
mod settings;
mod terminal_output;
mod terminal_palette;
mod terminal_preview;
mod terminal_scrollbar;
mod terminal_view;
mod theme;
mod ui;
mod windows_menu;

use std::process::ExitCode;

fn main() -> ExitCode {
    iterm_files::set_file_localizer(i18n::tr_args);
    if !cfg!(any(target_os = "macos", target_os = "windows")) {
        eprintln!("{}", i18n::tr("desktop-platform-required"));
        return ExitCode::FAILURE;
    }

    app::run();
    ExitCode::SUCCESS
}
