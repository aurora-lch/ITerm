# ITerm · GPUI Kit demo

A native macOS demo built with GPUI Kit 0.10.0: a dark workspace sidebar, an Alacritty-backed terminal preview, an interactive Accordion, and a Reset sections button.

## Run on macOS

Install Rust stable and Xcode Command Line Tools, then run from the repository root:

```sh
xcode-select --install  # Skip if already installed.
rustup update stable
cargo run --locked -p desktop-gpui
```

The window opens at 1080 × 720 and supports resizing and vertical scrolling.

- Expand Session details or About this demo using the Accordion.
- Click Reset sections to restore the initial disclosure state.
- Click Replay output to recreate the terminal model and feed the sample ANSI byte stream again.
- Cmd-W or the native close button closes the last window and quits.
- Cmd-Q quits the app.

Terminal output is sample content, parsed by the real Alacritty engine. The preview
shows ANSI colors, a carriage-return progress update, Unicode cells, and the
engine's cursor position. Shell input, PTY sessions, SSH/SFTP UI wiring, and
background-session management are not implemented.

The preview uses a fixed 80-column grid, with horizontal scrolling in narrow
windows. It is an integration example, not yet a complete terminal widget:
selection, mouse reporting, input/IME, automatic grid sizing, and cursor blinking
remain follow-up work.

## Integration

The application imports all GPUI types through `gpui-kit =0.10.0`. Kit manages
its matching GPUI implementation; do not add the legacy `gpui 0.2.2` dependency
alongside it. Terminal emulation comes from the separate workspace crate
`terminal-alacritty`, which owns a persistent parser and grid. GPUI owns its
model and rendering; the transport-independent adapter creates no PTY or shell.

`core` remains independent of the emulator.

Startup uses `gpui_kit::application()`, registers the bundled icon assets, calls `gpui_kit::init`, and opens the window through `gpui_kit::open_window` so components have a Kit Root. The demo starts with Kit's dark theme.

Keep the tested Cargo.lock and use `--locked`; it aligns the renderer dependencies required by Kit's available backends.

## Verification

```sh
cargo fmt --all -- --check
cargo test --locked --workspace
cargo clippy --locked -p desktop-gpui --all-targets -- -D warnings
```

The macOS workflow verifies the native build, workspace tests, and linting. Visual appearance and native keyboard behavior still require a check on a Mac. Linux development additionally needs the native libraries required by Kit's desktop backends; the application runtime remains macOS-only.

The independent emulator tests also run on Linux and macOS, without a display,
SSH server, or local shell session.
