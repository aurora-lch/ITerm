mod app;
mod connection;
mod connection_dialog;
mod input;
mod saved_connections;
mod session;
mod terminal_output;
mod terminal_preview;
mod terminal_scrollbar;
mod terminal_view;

use std::process::ExitCode;

fn main() -> ExitCode {
    if !cfg!(any(target_os = "macos", target_os = "windows")) {
        eprintln!("desktop-gpui requires macOS or Windows.");
        return ExitCode::FAILURE;
    }

    app::run();
    ExitCode::SUCCESS
}
