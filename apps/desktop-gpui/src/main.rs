mod app;
mod terminal_preview;

use std::process::ExitCode;

fn main() -> ExitCode {
    if !cfg!(target_os = "macos") {
        eprintln!("desktop-gpui currently supports macOS only.");
        return ExitCode::FAILURE;
    }

    app::run();
    ExitCode::SUCCESS
}
