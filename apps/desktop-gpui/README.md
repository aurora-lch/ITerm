# ITerm · Local and SSH terminal

A native desktop terminal and SFTP client built with GPUI Kit 1.1.0. At startup,
**Saved connections** lists local profiles. Select a profile to open a terminal,
or switch to **SFTP Files** and select a profile to browse files. Each area
supports multiple tabs. The Alacritty adapter parses local and remote terminal output.

For interface changes, see the [ITerm GPUI design guidelines](docs/design/README.md)
and the [annotated design boards](docs/design/ui-optimization/README.md).

## Run on macOS

Install Rust stable and Xcode Command Line Tools, then run from the repository root:

```sh
xcode-select --install  # Skip if already installed.
rustup update stable
cargo run --locked -p desktop-gpui
```

To build a Release app and disk image for the current Mac's architecture, run
the following from the repository root. The script installs the pinned version of
`cargo-bundle`.

```sh
./scripts/build-macos-release.sh
open target/release/bundle/osx/ITerm.app
```

The disk image is written to `target/release/bundle/dmg/ITerm.dmg`.

## Build on Windows (x64)

Install [rustup](https://rustup.rs/) and use Visual Studio Installer to import
the repository's [`.vsconfig`](../../.vsconfig) into Visual Studio 2022 Build Tools
or Visual Studio 2022. It selects the MSVC compiler and Windows SDK, including
the resource compiler and the HLSL shader compiler used in Release builds.
From the repository root in PowerShell, run either build:

```powershell
.\scripts\build-windows.ps1           # target\debug\desktop-gpui.exe
.\scripts\build-windows.ps1 -Release  # target\release\desktop-gpui.exe
```

The script loads the x64 developer environment and installs the stable x64 MSVC
Rust toolchain if needed. It copies the `locales` folder next to the executable.
Keep the two together when distributing ITerm. Run the resulting executable
directly, or open the Debug executable in Visual Studio to set breakpoints.
**Save connection** stores profiles in `%USERPROFILE%\.ITerm\connections.json`.
**Remember password** saves the SSH password as a generic credential in Windows
Credential Manager for the current user on this PC. A standard Windows account
can use this feature. The default SSH trust file is `%USERPROFILE%\.ssh\known_hosts`.

## Release size

Both Release scripts load [release.toml](release.toml) to optimize the desktop
client and its dependencies for size with ThinLTO. Cargo strips symbols from
the desktop executable on every Release build. For a standalone executable with
the same optimizations as the packaged app, run this command from the repository root.

```sh
cargo build --release --locked -p desktop-gpui --config apps/desktop-gpui/release.toml
```

## Download a desktop build

Download a package from [GitHub Releases](https://github.com/aurora-lch/ITerm/releases).
For a development build, sign in to GitHub, open a
[Desktop GPUI](https://github.com/aurora-lch/ITerm/actions/workflows/desktop-gpui.yml)
run and select a package under **Artifacts**.

| Target | Download | Contents |
| --- | --- | --- |
| Windows x86-64 (AMD64) | `ITerm-windows-x64.zip` | `desktop-gpui.exe` and its adjacent `locales` folder |
| macOS ARM64 (Apple silicon) | `ITerm-macOS-arm64.dmg` | Disk image containing `ITerm.app` |
| macOS ARM64 (Apple silicon) | `ITerm-macOS-arm64.zip` | The same app with executable permissions preserved |

Pushing a new `v*` tag starts both the desktop and shared core workflows.
Once all four desktop build and test jobs succeed, the desktop workflow
creates a GitHub Release with generated notes and the three packages above.
If you already published the release on GitHub, the workflow keeps its title
and notes and uploads only missing packages. It skips matching files and stops
if an existing package's SHA-256 digest is missing or differs from the build.

Pull requests, branch pushes and changes to existing tags skip the builds.
Maintainers can select **Run workflow** to run either workflow manually.
Manual desktop builds upload Actions artifacts without publishing a release.

Each native runner checks the executable architecture and translations before
uploading its packages. Job summaries show the binary and disk image sizes.

## Interface language

In **Settings → Appearance → Interface language**, choose English, French, German,
Japanese, Korean, Spanish, Simplified Chinese, or Traditional Chinese. Restart
ITerm to apply the change. The default, **Follow system**, uses the first supported
language in the system's preferred language list and falls back to English.

ITerm loads Fluent (`.ftl`) translations from `ITerm.app/Contents/Resources/locales/`
on macOS and from `locales` next to the executable on Windows. During development,
`cargo run` can read the package's `locales` directory directly. Restart ITerm to
load updated translations. Missing translations in ITerm and in built-in GPUI
controls fall back to English.
When adding a shared SSH message, add its ID to the check in `tests/localization.rs`.

## Open a local terminal

Choose **New local terminal** in a terminal pane or from the ITerm menu. Each tab
starts an independent interactive shell in your home directory. On macOS, ITerm
uses `$SHELL`, then the shell configured for your account, with `/bin/sh` as
the fallback. On Windows it uses ConPTY (Windows 10 version 1809 or later)
and starts Windows PowerShell, falling back to `%ComSpec%` (usually Command
Prompt). Type `exit` to close the shell and its tab.

## Remote files

Use the sidebar to switch between **Terminal**, **SFTP Files** and **Transfer tasks**. The terminal and file browser shortcuts are ⌘1 and ⌘2 on macOS, or Alt+T and Alt+F on Windows. The **New tab** button in either area opens its saved connection list. Select a profile and supply its password or optional private key passphrase when prompted. The new tab opens when the shell or SFTP subsystem is ready. Tabs with matching SSH settings and credentials share a transport. Each file tab keeps its own directory, selection and operations while you switch tabs or use the terminal.

Right-click a connected SSH terminal and choose **Open SFTP Here** to open a file tab on the same authenticated connection. The tab uses the shell’s OSC 7 directory report when available. It also recognizes a working directory in a Bash-style prompt or window title such as `user@host:/var/log$` or `user@host: ~/logs`. Home-relative paths are resolved from the SFTP session’s starting directory. When the shell provides no recognizable path, the tab opens the server’s default directory and displays a notice. You can paste the result of `pwd` into the address bar. If the reported directory is inaccessible, the tab shows the error and opens the default directory.

Single-click an entry to select it, or move the selection with the Up and Down arrow keys. With a folder selected, press ⌘↓ on macOS or Enter on Windows to open it. Double-click a folder to open it or double-click `..` to go up one level. The **Up** button also opens the parent. To jump to a directory, enter an absolute or relative path and press Enter. The path field follows the displayed directory. A spinner marks a pending directory request. Refresh keeps the current rows visible and restores the selection if the same remote entry still exists. Long listings use a virtualized list with a draggable scrollbar. Each row shows the name, file size when applicable, local modification time and symbolic permissions (for example, `drwxr-xr-x`). Hover over a truncated name to see it in full.

Right-click an entry to copy, cut, rename or delete it. Deleting a directory asks for confirmation and removes its contents. To copy or move an entry within the same file tab, choose **Copy** or **Cut**, open the destination directory, then right-click and choose **Paste**. A name conflict preserves the existing item. Moving uses the server’s rename operation, so moves across filesystems depend on the server. An interrupted copy can leave a private temporary folder named `.iterm-copy-…` in the destination. **Refresh** and **New folder** are also available from the list’s background menu.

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

To browse two SFTP sessions side by side, drag a file tab to the left or right edge of a file pane. Use the top or bottom edge to stack panes. Drag the divider to resize them, or drag a tab onto another pane’s tab bar to merge it. Each tab keeps its directory, selection and transfers as it moves. Use **New tab** in a pane to open another saved connection there. Narrow panes prioritize filenames and show additional columns as space allows.

Drag one or more files from File Explorer or Finder onto the remote file list or an SFTP tab title to upload them. Dropping onto a background tab uses that tab’s connection and current directory. Each SSH connection runs up to two uploads at once. Additional files wait in submission order, including files submitted by another tab on the same connection. Existing remote files with the same name are preserved. Accepted files appear in **Transfer tasks** as queued. After a disconnect or restart, reopen a tab for the same account and server to resume them.

The toolbar has icons for **Refresh**, **Upload** and **Download**. **Upload** lets you select one or more local files. You can add another batch while uploads are running. To download a file, select it and click **Download**, or right-click it and choose **Download**. Files go directly to your system’s Downloads folder. To choose a different folder, open **Settings** and change **SFTP download folder**. If a file already exists, the new copy gets a numbered name such as `report (1).pdf`. The status message shows the saved path. Closing a file tab during a transfer or remote change prompts you to keep the tab or stop its operation. Closing the whole window lists active operations across its file tabs. Stopping an upload can leave a partial file on the server, and remote changes already sent may have taken effect.

Open **Transfer tasks**, directly below **SFTP Files** in the sidebar, to see upload and download progress and speed. Select an SFTP tab to see its tasks. You can switch tabs or views while a transfer runs. To pause a large upload, use its task row. After reconnecting to the same account and server, open the task list and resume the upload. ITerm saves the task locally and writes to a dedicated partial file in the destination directory. It checks the source and the remote partial file before continuing. The final name appears after the upload completes. **Discard** checks the temporary file before removing it. **Remove upload task** stops a running upload and removes its task and local recovery record. Any partial file stays on the server. Once all upload bytes are acknowledged, a Pause or Remove request waits for the server’s final result.

If a download fails, **Retry** runs the same task again. With no saved progress, **Remove download record** clears just that row, even offline. If the task has saved progress, **Discard download** asks for confirmation before deleting the progress and the local partial file. **Save another copy** starts a separate download and keeps the original task.

To continue an interrupted download, reconnect to the same server and account, open **Transfer tasks**, and resume the saved task. You can close the tab or restart ITerm between attempts. The task retains its original download directory. ITerm checks the saved bytes on disk and resumes from the last checkpoint, so it may repeat a small amount of work after an unexpected disconnect.

On a new connection, fast resume compares the remote size and modification time, then reads up to 128 KiB from the beginning and end of the saved prefix. An in-place edit between the samples can escape detection if the size and timestamp are preserved. Choose full-prefix verification from the task row when that matters. ITerm also checks the whole prefix if a required remote attribute is unavailable or you resume a pause on the same connection. If the checks detect a change, you can download a fresh copy. The final filename appears only after successful completion.

## Connect to SSH

Choose **New Connection…** from the ITerm menu to open a new terminal from
any area. Enter a hostname/IP address, port (default 22) and username.
For password authentication, enter the account password. To use public key
authentication, check **Use public key** and select the private key file or enter
its path (for example, `~/.ssh/id_ed25519`). Relative key paths start in your
home directory. The server must authorize the matching public key for this account.
Enter the key's passphrase if it has
one. A saved key profile remembers the path. ITerm reads the key locally when
connecting and keeps the passphrase only in memory.

For a one-time connection, leave **Save connection** unchecked.
To reuse a connection, check **Save connection** and optionally give it a name.
Clicking **Connect** saves the profile in `~/.ITerm/connections.json` before
opening the SSH session. The directory and file are private to your user account.

Select a saved connection to restore its settings. **Remember password** stores
the password in macOS Keychain or Windows Credential Manager. Leave the password field empty to use the
remembered password, or type a new one to replace it. To forget a password,
clear **Remember password** and submit the saved connection. Switching that saved
profile to public key authentication also removes its remembered password. For
password profiles, changing the host, port, username, or host fingerprint
requires entering a password for the new target. Connection and authentication
errors appear in the dialog for retry.
Cancel also cancels an in-flight SSH connection.

Host keys are verified against `~/.ssh/known_hosts`. For a new host, the
connection picker or dialog shows the server's fingerprint. Verify it independently, then choose **Accept
once** for this connection or **Accept and save** to add it to the trust file.
**Reject** stops the connection. A changed key is rejected. An explicitly
configured fingerprint must match the server key.

## Help menu

Open **Help** in the macOS menu bar or at the top of the Windows app window.
**Check for Updates…** opens the project's GitHub Releases page in your default
browser. **Report a Bug…** opens a new GitHub issue for you to fill in.

## Interaction

- Type directly into the terminal. Unicode text and native IME commits are
  distinct from control keys, and input goes to the focused shell.
- Enter, Tab, Backspace, Escape, arrows, Home/End, Insert/Delete, Page Up/Down,
  F1–F12 and Ctrl combinations (including Ctrl-C, Ctrl-D and Ctrl-L) are encoded
  for the terminal. Arrow keys honor application-cursor mode.
- Drag to select text, double-click to select a word, or triple-click to select
  a line. Drag past the top or bottom to extend the selection through history.
  Cmd-C copies the selection, preserving Unicode and logical line breaks.
- Right-click the terminal for **Copy** and **Paste**. Copy also works after
  disconnection. Cmd-V and **Paste** both honor bracketed-paste mode. Ordinary
  paste converts newlines to carriage returns. The terminal rejects an encoded
  paste larger than 1 MiB or input submitted to a full queue. It shows an alert
  and keeps the shell connected. Send a smaller paste or retry after the queue
  drains. Pending window resizes retain the latest dimensions under load.
  Option-key text uses the native macOS keyboard layout.
- Browse scrollback with the mouse wheel or trackpad, drag the scrollbar, or
  click its track to jump. The thumb overlays the right edge of the terminal
  when scrollback is available. The bottom position marks live output.
  Alternate-screen applications receive arrow sequences for wheel scrolling
  when alternate scrolling (DEC mode 1007) is enabled. Pointer selection is local.
- Each terminal pane has its own tab bar. Drag a tab to an edge of a terminal
  to split it, or onto another pane's tab bar to move it there. Moving or closing
  the last tab in a pane expands its neighbor. The **New tab** button opens
  saved connections in that pane. Moving a tab keeps its shell connected.
- Drag the divider to move a guide while the terminal panes stay in place.
  Release to apply the new sizes and display pending output, or press Escape
  to cancel. Each shell receives its final PTY dimensions on release.
- Cmd-N opens **New Connection…**. A successful connection opens a new terminal
  tab. Cancelling or retrying a failed connection keeps your existing tabs open.
- The tab close button asks for confirmation on live sessions. An orderly remote
  shell exit closes that terminal tab automatically. When a transport fails,
  all its tabs show **Disconnected** and can be closed immediately. Closing the
  final tab in an area returns to **Saved connections**.
- Cmd-W and the native window close button close the window. Closing the last
  window quits the app. Cmd-Q quits directly and releases all sessions.

## Architecture

The desktop owns the tab groups and shares one core `SessionManager`.
`connection_dialog` and `connection_picker` own their input and host-key prompts.
Each `terminal_view` owns its terminal model, focus, rendering and native text
input. `session` bridges each view to Tokio with bounded output and ordered
input/resize queues. Terminal host replies use the same writer. Synchronized
updates expire even when output is idle. Each file tab retains a transport lease
and opens a separate SFTP channel for each operation. Closing its last session
releases the transport.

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
flooding the 64-slot lifecycle queue causes an explicit failure. The affected
terminal releases its channel before waiting for the UI to receive the error.
Other tabs continue using their own channels and terminal models.

The app uses `gpui-kit` as its only direct GPUI dependency. Its `test-support`
feature enables `Window::render_to_image` for blurred dialog backdrops.
The optional `driver` feature enables the Kit's UI driver for debug builds.
`core` stays independent of the emulator and frontend.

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
status and cancellation. Multi-tab tests cover SFTP-first transport reuse,
independent shells, transport closure after the last tab, host-key prompts
and disconnects. GPUI headless tests exercise the dialog, scrollbar, drag
selection, clipboard actions and right-click menu. The macOS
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
Cmd-N with existing tabs, and native/Cmd-W/Cmd-Q closure with an actual SSH server.

Application-keypad mode is not implemented: the pinned macOS GPUI keystroke API
does not distinguish most keypad digits from the main keyboard.
