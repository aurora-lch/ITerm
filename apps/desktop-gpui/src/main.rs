mod app;
mod connection;
mod connection_dialog;
mod input;
mod saved_connections;
mod session;
mod terminal_preview;
mod terminal_scrollbar;
mod terminal_view;

use std::process::ExitCode;

fn main() -> ExitCode {
    if !cfg!(target_os = "macos") {
        eprintln!("desktop-gpui currently supports macOS only.");
        return ExitCode::FAILURE;
    }

    app::run();
    ExitCode::SUCCESS
}
