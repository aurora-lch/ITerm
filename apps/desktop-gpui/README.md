# ITerm · SSH terminal

A native desktop SSH client built with GPUI Kit 0.10.0. The startup dialog opens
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

## Debug on Windows (x64)

Install Rust and Visual Studio 2022 Build Tools with **Desktop development with C++**
and the Windows SDK. From the repository root in Developer PowerShell, run:

```powershell
rustup toolchain install stable-x86_64-pc-windows-msvc
cargo +stable-x86_64-pc-windows-msvc run --locked -p desktop-gpui
```

For breakpoints, build with the same command using `build` in place of `run`,
then open `target/debug/desktop-gpui.exe` in Visual Studio and start debugging.
Leave **Remember password** unchecked on Windows. **Save connection** stores
profiles in `%USERPROFILE%\.ITerm\connections.json`, and the default SSH
trust file is `%USERPROFILE%\.ssh\known_hosts`.

## Interface language

At startup the client picks the first supported language in the system's preferred
language list. English and Simplified Chinese are available. If neither matches,
the client uses English. Restart the app after changing your language preferences.

Translations for the connection dialog, terminal controls, and SFTP files panel
are embedded from `locales/en` and `locales/zh-Hans`. When adding a shared SSH message, add its ID to the check in `tests/localization.rs`.

## Remote files

Use the sidebar to switch between **SSH Terminal**, **SFTP Files** and **Transfer tasks**. The terminal and file browser shortcuts are ⌘1 and ⌘2 on macOS, or Alt+T and Alt+F on Windows. All three views share the SSH connection. Switching views preserves the terminal output, current directory and running transfers.

Single-click an entry to select it, or move the selection with the Up and Down arrow keys. With a folder selected, press ⌘↓ on macOS or Enter on Windows to open it. Double-click a folder to open it or double-click `..` to go up one level. The **Up** button also opens the parent. To jump to a directory, enter an absolute or relative path and press Enter. The path field follows the displayed directory. A spinner marks a pending directory request. Refresh keeps the current rows visible and restores the selection if the same remote entry still exists. Long listings use a virtualized list with a draggable scrollbar. Each row shows the name, file size when applicable, local modification time and symbolic permissions (for example, `drwxr-xr-x`). Hover over a truncated name to see it in full.

Right-click an entry to copy, cut, rename or delete it. Deleting a directory asks for confirmation and removes its contents. To copy or move an entry within the same connection, choose **Copy** or **Cut**, open the destination directory, then right-click and choose **Paste**. A name conflict preserves the existing item. Moving uses the server’s rename operation, so moves across filesystems depend on the server. An interrupted copy can leave a private temporary folder named `.iterm-copy-…` in the destination. **Refresh** and **New folder** are also available from the list’s background menu.

The context menu shows shortcuts for your platform. With the list focused, use the following keys.

| Action | macOS | Windows |
| --- | --- | --- |
| Download selected file | ⌘S | Ctrl+S |
| Refresh | ⌘R | F5 |
| New folder | ⇧⌘N | Ctrl+Shift+N |
| Copy / Cut / Paste | ⌘C / ⌘X / ⌘V | Ctrl+C / Ctrl+X / Ctrl+V |
| Rename | Return | F2 |
| Delete (with confirmation) | ⌘⌫ | Delete |

On macOS, you can also copy an entry with ⌘C, open the destination folder and press ⌥⌘V to move it. Clipboard shortcuts in the path field edit its text.

The toolbar has icons for **Refresh**, **Upload** and **Download**. **Upload** opens a file picker and preserves any existing remote file. To download a file, select it and click **Download**, or right-click it and choose **Download**. Files go directly to your system’s Downloads folder. To choose a different folder, open **Settings** and change **SFTP download folder**. If a file already exists, the new copy gets a numbered name such as `report (1).pdf`. The status message shows the saved path.

Open **Transfer tasks**, directly below **SFTP Files** in the sidebar, to see upload and download progress and speed. You can switch views while a transfer runs. To pause a large upload, use its task row. After reconnecting to the same account and server, open the task list and resume the upload. ITerm saves the task locally and writes to a dedicated partial file in the destination directory. It checks the source and the remote partial file before continuing. The final name appears after the upload completes. **Discard** checks the temporary file before removing it. If it cannot be verified, **Forget local record** lets you leave the remote file in place and start over. Downloads keep their existing numbered-name behavior.

## Connect to SSH

Enter a hostname/IP address, port (default 22), username and password in the
connection dialog. For a one-time connection, leave **Save connection** unchecked.
To reuse a connection, check **Save connection** and optionally give it a name.
Clicking **Connect** saves the profile in `~/.ITerm/connections.json` before
opening the SSH session. The directory and file are private to your user account.

Select a saved connection to restore its settings. **Remember password** stores
the password in the macOS Keychain. Leave the password field empty to use the
remembered password, or type a new one to replace it. To forget a password,
clear **Remember password** and submit the saved connection. Changing the host,
port, username, or host fingerprint requires entering a password for the new
target. Connection and authentication errors appear in the dialog for retry.
Cancel also cancels an in-flight SSH connection.

Host keys are verified against `~/.ssh/known_hosts`. For a new host, the connection dialog
shows the server's fingerprint. Verify it independently, then choose **Accept
once** for this connection or **Accept and save** to add it to the trust file.
**Reject** stops the connection. A changed key is rejected. An explicitly
configured fingerprint must match the server key. There is no SSH agent, private-key, or
keyboard-interactive authentication UI in this first version.

## Interaction

- Type directly into the terminal. Unicode text and native IME commits are
  distinct from control keys, and input is sent only to the remote shell.
- Enter, Tab, Backspace, Escape, arrows, Home/End, Insert/Delete, Page Up/Down,
  F1–F12 and Ctrl combinations (including Ctrl-C, Ctrl-D and Ctrl-L) are encoded
  for the terminal. Arrow keys honor application-cursor mode.
- Drag to select text, double-click to select a word, or triple-click to select
  a line. Drag past the top or bottom to extend the selection through history.
  Cmd-C copies the selection, preserving Unicode and logical line breaks.
- Right-click the terminal for **Copy** and **Paste**. Copy also works after
  disconnection. Cmd-V and **Paste** both honor bracketed-paste mode. Ordinary
  paste converts newlines to carriage returns. A paste is limited to 1 MiB.
  If input cannot be queued, the session closes and reports the error.
  Option-key text uses the native macOS keyboard layout.
- Browse scrollback with the mouse wheel or trackpad, drag the scrollbar, or
  click its track to jump. The thumb at the bottom marks live output.
  Alternate-screen applications receive arrow sequences for wheel scrolling
  when alternate scrolling (DEC mode 1007) is enabled. Pointer selection is local.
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

### Output under load

The desktop session parses raw SSH data and extended data on the application-owned
Tokio runtime, directly into a frontend-owned shared terminal model. Each feed
accepts at most 64 KiB of new bytes under Alacritty's fair mutex. The reader yields
after its byte budget or 64 small/control packets; there is no fixed sleep in the
byte-consumption loop. UTF-8 and ANSI parser state persists across packets.

The UI receives ordered lifecycle events separately from a capacity-one repaint
channel. Duplicate repaint notifications and intermediate window titles coalesce;
output bytes do not. The first available repaint is processed immediately, with
a 4 ms frontend interval between updates under sustained output. A frame projects
the visible grid under the lock, then shapes text and paints owned rows after
unlocking. Selection, scrolling and input-mode reads use that same model.

Cursor, color and size replies are generated in the background. Replies from one
feed are combined into one ordered write, using bounded writer backpressure rather
than disconnecting on a burst of queries. Synchronized-update expiry runs on Tokio,
including while the UI is delayed; stream completion commits the final buffered
frame. The 64 KiB budget bounds **new input**, not elapsed lock time: the pinned
VTE parser can replay a synchronized frame of up to approximately 2 MiB on commit.

Core's existing 1 MiB unread-output overflow protection remains in force. A peer
flooding the 64-slot non-coalescible lifecycle queue causes an explicit failure;
transport cleanup completes before waiting for the UI to receive that error.
Each replacement connection gets its own model, so an old worker cannot write
into the replacement terminal.

The app imports GPUI types through `gpui-kit` only. Do not add legacy GPUI 0.2.2.
`core` stays independent of the emulator and frontend. Local PTYs,
multiple tabs and a Swift ABI remain separate work.

## Verification

```sh
cargo fmt --all -- --check
cargo test --locked --workspace
cargo clippy --locked -p desktop-gpui --all-targets -- -D warnings
# Optional synthetic parser/notification benchmark (no network or rendering):
cargo test --locked -p desktop-gpui fragmented_output_throughput -- --ignored --nocapture
```

Tests include connection validation, control/paste encoding, grid sizing and real
loopback SSH checks for ordered input/output, resize, trailing output after exit
status and cancellation. GPUI headless tests exercise the dialog, scrollbar,
drag selection, clipboard actions and right-click menu. The macOS
workflow builds the native application and runs the workspace tests and lint.

Output regressions additionally cover 4096 SSH data packets with unread repaint
notifications, extended/trailing output, byte-split Unicode/ANSI, background
query replies and idle synchronized-update expiry, 129 queries in one SSH packet,
writer backpressure and lifecycle-queue overflow cleanup.

Linux can compile and run the headless tests with the native desktop development
libraries installed. Headless tests
do not establish native Metal appearance, keyboard layout/IME behavior or system
clipboard integration. On a Mac, check startup/Cancel/retry, password masking,
typing and Ctrl-C, `vim` navigation, Unicode/IME, dragging through scrollback,
copying into another app, pasting from its clipboard, resizing, remote exit,
Cmd-N replacement, and native/Cmd-W/Cmd-Q closure with an actual SSH server.

Application-keypad mode is not implemented: the pinned macOS GPUI keystroke API
does not distinguish most keypad digits from the main keyboard.
