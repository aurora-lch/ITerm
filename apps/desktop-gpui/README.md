# ITerm · SSH terminal

A native macOS SSH client built with GPUI Kit 0.10.0. The startup dialog opens
one password-authenticated remote shell; the terminal fills the application
content area. Output is parsed by the independent Alacritty adapter, with no
local echo or sample terminal output.

## Run on macOS

Install Rust stable and Xcode Command Line Tools, then run from the repository root:

```sh
xcode-select --install  # Skip if already installed.
rustup update stable
cargo run --locked -p desktop-gpui
```

Enter a hostname/IP address, port (default 22), username and password in the
connection dialog. A nonempty password is required. Passwords are masked, cleared after submission and never
persisted. Connection and authentication errors remain in the dialog for retry;
Cancel also cancels an in-flight connection.

Host keys are verified against `~/.ssh/known_hosts`. For a server not already
trusted there, enter its independently verified `SHA256:…` public-key fingerprint
in the optional field. The app never accepts unknown/changed keys automatically
and never modifies known_hosts. There is no SSH agent, private-key, or
keyboard-interactive authentication UI in this first version.

## Interaction

- Type directly into the terminal. Unicode text and native IME commits are
  distinct from control keys, and input is sent only to the remote shell.
- Enter, Tab, Backspace, Escape, arrows, Home/End, Insert/Delete, Page Up/Down,
  F1–F12 and Ctrl combinations (including Ctrl-C, Ctrl-D and Ctrl-L) are encoded
  for the terminal. Arrow keys honor application-cursor mode.
- Cmd-V pastes, honoring bracketed-paste mode. Non-bracketed paste converts
  newlines to carriage returns. A paste is limited to 1 MiB; if input cannot be
  queued, the session closes with an explicit error rather than silently losing
  or replaying input. Option-key text uses the native macOS keyboard layout.
- Scroll the mouse/trackpad through scrollback; alternate-screen applications
  receive arrow sequences for wheel scrolling unless they disable alternate
  scrolling (DEC mode 1007). Terminal mouse reporting and
  selection/copy are not implemented yet.
- Resize the window to update both the emulator and remote PTY using measured
  monospace cell widths. There is no fixed 80-column preview.
- Cmd-N or **New Connection…** opens the dialog. Submitting replaces the current
  session; cancelling the dialog while an existing shell is active preserves it.
- Remote exit or transport failure retains the screen with a connection message
  and a Connect button. There is no automatic reconnection or command replay.
- Cmd-W/native close closes the window and cancels its connection. Closing the
  last window quits; Cmd-Q quits directly. Sessions do not survive app exit.

## Architecture

`connection_dialog` owns temporary input state. `terminal_view` owns the terminal
model, focus, rendering and native text input. `session` bridges the UI to the
application-owned Tokio runtime with bounded output and ordered input/resize
queues, using core's `SessionManager`. Terminal host replies use that same writer;
synchronized-update deadlines are serviced even while output is idle.

The app imports GPUI types through `gpui-kit` only. Do not add legacy GPUI 0.2.2.
`core` stays independent of the emulator and frontend. Local PTYs,
multiple tabs, saved hosts, file-transfer UI and a Swift ABI remain separate work.

## Verification

```sh
cargo fmt --all -- --check
cargo test --locked --workspace
cargo clippy --locked -p desktop-gpui --all-targets -- -D warnings
```

Tests include connection validation, control/paste encoding, grid sizing and real
loopback SSH checks for ordered input/output, resize, trailing output after exit
status and cancellation. GPUI headless tests exercise dialog behavior. The macOS
workflow builds the native application and runs the workspace tests and lint.

Linux can compile and run the headless tests with the native desktop development
libraries installed; the application runtime remains macOS-only. Headless tests
do not establish native Metal appearance, keyboard layout/IME behavior or system
clipboard integration. On a Mac, check startup/Cancel/retry, password masking,
typing and Ctrl-C, `vim` navigation, Unicode/IME, Cmd-V, resizing, remote exit,
Cmd-N replacement, and native/Cmd-W/Cmd-Q closure with an actual SSH server.

Application-keypad mode is not implemented: the pinned macOS GPUI keystroke API
does not distinguish most keypad digits from the main keyboard.
