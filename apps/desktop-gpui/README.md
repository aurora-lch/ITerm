# ITerm · GPUI Kit demo

A native macOS demo built with GPUI Kit 0.10.0: a dark workspace sidebar, a static terminal preview, an interactive Accordion, and a Reset sections button.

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
- Cmd-W or the native close button closes the last window and quits.
- Cmd-Q quits the app.

Terminal output is sample content. Shell input, PTY sessions, and SFTP connections are not implemented.

## Integration

The application depends only on `gpui-kit =0.10.0` and imports all GPUI types through `gpui_kit`. Kit manages its matching GPUI implementation; do not add the legacy `gpui 0.2.2` dependency alongside it.

Startup uses `gpui_kit::application()`, registers the bundled icon assets, calls `gpui_kit::init`, and opens the window through `gpui_kit::open_window` so components have a Kit Root. The demo starts with Kit's dark theme.

Keep the tested Cargo.lock and use `--locked`; it aligns the renderer dependencies required by Kit's available backends.

## Verification

```sh
cargo fmt --all -- --check
cargo test --locked --workspace
cargo clippy --locked -p desktop-gpui --all-targets -- -D warnings
```

The macOS workflow verifies the native build, workspace tests, and linting. Visual appearance and native keyboard behavior still require a check on a Mac. Linux development additionally needs the native libraries required by Kit's desktop backends; the application runtime remains macOS-only.
