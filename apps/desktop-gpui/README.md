# ITerm · GPUI preview

The first native macOS window: a dark sidebar, terminal preview card, and status bar. Terminal content is a static demo; PTY integration and shell input are not implemented yet.

## Run on macOS

Requires macOS, current Rust stable with edition 2024 support, and Xcode Command Line Tools:

```sh
xcode-select --install  # Skip if already installed.
rustup update stable
cargo run --locked -p desktop-gpui
```

Run these commands from the repository root. The first build downloads and compiles GPUI dependencies. The app opens a centered 1080 × 720 window with a minimum size of 800 × 560.

- `⌘Q`: quit the app.
- `⌘W` or the native close button: close the window and quit the app.
- Drag the native title bar to move the window, resize it, and scroll the content vertically.

GPUI is pinned to the published crates.io release `0.2.2`. Its default Linux and Windows features are disabled. macOS uses the native Metal backend with the `font-kit` text renderer. The `runtime_shaders` feature compiles Metal shaders at runtime, so development builds need only Command Line Tools rather than a separate Metal compiler toolchain.

Keep `Cargo.lock` and use `--locked`: GPUI's transitive `xattr 0.2.3` dependency still references Linux's `libc::ENOATTR` constant, which was removed in `libc 0.2.190`. The lockfile retains compatible `libc 0.2.189` and `mio 1.2.4` for Linux type checking.

## Verification

```sh
cargo fmt --all -- --check
cargo check --locked --workspace --all-targets
cargo test --locked --workspace
cargo clippy --locked -p desktop-gpui --all-targets -- -D warnings
```

Linux can type-check the shared UI code, but the runtime entry point reports that only macOS is supported and returns a nonzero exit status. The macOS CI workflow builds the native app. Window appearance and Metal rendering still require a visual check on a Mac.
