# ITerm

ITerm is a Rust terminal and SFTP client for macOS and Windows. The GPUI desktop
app opens local shells and SSH sessions, supports split panes, and transfers
files between local and remote systems. Its SSH and file-transfer services can
also be used without a desktop UI.

## Run the desktop client

Install stable Rust and the platform tools described in the
[desktop guide](apps/desktop-gpui/README.md). On macOS, run the following from
the repository root.

```sh
cargo run --locked -p desktop-gpui
```

On Windows x64, use PowerShell with the Visual Studio prerequisites installed.

```powershell
.\scripts\build-windows.ps1
.\target\debug\desktop-gpui.exe
```

See the [desktop guide](apps/desktop-gpui/README.md) for packaging, SSH host
verification, language settings, and file transfer controls.

## Workspace

| Package | Purpose |
| --- | --- |
| [core](crates/core/README.md) | SSH, SFTP, shared connections and background transfers. Import the Rust library as `iterm_core`. |
| [iterm-files](crates/iterm-files) | Remote file operations, resumable transfers and embedded translations |
| [local-terminal](crates/local-terminal) | Local shells on Unix and Windows |
| [terminal-alacritty](crates/terminal-alacritty/README.md) | Terminal emulation and scrollback |
| [desktop-gpui](apps/desktop-gpui) | Desktop application and language resources |
| [iterm-test-support](crates/test-support) | Loopback SSH and SFTP servers for integration tests |

The file backend embeds translations from `apps/desktop-gpui/locales` at
compile time. Keep that directory when building from a source checkout.

## Test

Run the library tests on Linux or macOS with stable Rust.

```sh
cargo test --locked -p core -p iterm-files -p local-terminal -p terminal-alacritty -p iterm-test-support
```

On macOS, run `cargo test --locked --workspace` to include the desktop UI tests.

## License

[Apache License 2.0](LICENSE)
