# ITerm GPUI design guidelines

These guidelines cover `desktop-gpui` on macOS and Windows. At any point,
users should be able to tell **which host or file they are working with,
where the next keystroke will go, and how to recover if an action fails**.

The [design boards](ui-optimization/README.md) show the original screens and
explain the changes marked in green. Follow the [GPUI Kit Design Guides](../../../../.agents/skills/gpui-kit-design-guides/references/design-guides.md)
for shared component behavior.

[Layout and sizing](#layout-and-sizing) · [Visual language](#visual-language) ·
[Actions and feedback](#actions-and-feedback) · [Workspaces](#workspaces) ·
[Keyboard and copy](#keyboard-and-copy) · [Review checklist](#review-checklist)

## Layout and sizing

Give terminal output, remote files, and transfers most of the available space.
Place global navigation in the sidebar, pane commands in the tab bar or toolbar,
and row actions next to the object they affect. Before adding a control,
decide whether it acts on the window, a session, or a single item.

### Reference dimensions

The [overview](ui-optimization/00-overview.png) uses a 1200 × 760 logical
pixel window with 1 rem equal to 16 px. The images are exported at 2×. Use
the pixel values below when comparing a render with the boards. In code,
prefer component sizes and GPUI rem helpers so type, icons, hit targets, and
virtual list measurements scale together.

| Element | Default size | Layout rule |
| --- | --- | --- |
| Window | 1080 × 720 initially, 640 × 480 minimum | Fit restored bounds to the current display’s visible area. |
| Expanded sidebar | 12–18 rem, initially 14.5 rem (232 px) | Support drag resizing. Remember the width and clamp it on restore. |
| Pane tab bar | `h_10()`, 40 px | Keep all pane bars the same height. Join the selected tab to the content surface. |
| Navigation, sidebar connections, and file rows | `rems(1.875)`, 30 px | Reserve 16 px for icons and 28 px for the trailing sidebar indicator so names stay aligned. |
| Saved connection row | `h_12()`, 48 px before expansion | Stack the name and address. Measure the expanded row with its credential form. |
| Terminal, file, and transfer status bars | `h_7()`, 28 px | Use 12 px horizontal padding and one top divider. Keep the bar outside the region that scrolls. |
| Session indicator | `size_2()`, 8 px | Use a filled dot when connected and a hollow dot when disconnected. Pair it with text or a group label. |

### When space is limited

Keep the object name, keyboard focus, main action, and recovery controls
visible. Collapse secondary details, wrap controls, or move infrequent
commands into a menu. Scroll only the region that overflows. Use `flex_1()`
with `min_w_0()` or `min_h_0()` where content must shrink. Allow space for
focus rings and scrollbars.

| Measure | Threshold | Behavior |
| --- | --- | --- |
| Window width | Below 54 rem | Open the sidebar as an overlay on demand. Preserve the preferred width for wider windows. |
| Window width | Below 68 rem | Stack settings labels and help above their controls. |
| Window height | Below 36 rem | Use the compact SSH form. Keep the field order stable and the submit action reachable. |
| SFTP pane width | Below 33 rem | Put navigation and file actions on separate rows. Keep the **Upload…** label. |
| SFTP pane width | Below 30 rem, then below 16 rem | Hide **Last modified** and **Permissions** first, then **Size**. Always keep **Name**. |
| Transfer view width | Below 59 rem | Keep the task name and actions on the first line. Move status, progress, and metrics below. |

For example, a 1200 px window can contain a 28 rem SFTP pane. At the
reference scale the sidebar can stay open while the file table shows only
**Name** and **Size**. Measure each table inside its own pane.

## Visual language

- **Type.** Use `text_lg()` with semibold weight for page titles, `text_sm()`
  for group labels and body text, and `text_xs()` for help, addresses, and
  status bars. Use the platform UI font. Use monospace for terminal text,
  endpoints, paths, and permission strings. Right-align comparable numbers
  and align text to the leading edge.
- **Spacing.** Allow 4–8 px between an icon and a short label, 12 px within
  a group, 16 px for group padding, and 24–32 px between sections. Components
  own their padding. Parents own the gaps between them. Share column widths
  and insets across headers, rows, inline editors, and loading states.
- **Surfaces.** Separate adjacent regions with background contrast and one
  hairline. Use theme radii and reduce the inner radius of inset surfaces.
  Give segmented controls a single outline. Reserve elevation for overlays.
- **Icons.** Reuse [Glyph](../../src/icons.rs). Distinguish file types by
  shape and give folder names slightly more weight. Use neutral arrows for
  upload and download. Give icon buttons accessible names and add a label or
  tooltip when the action or scope is unclear.

### Themes and color

Read semantic colors from `cx.theme()`. Keep literal palette values out of
feature controls. Check new color roles in Pearl and Midnight in
[violet.json](../../assets/themes/violet.json) and in [nord.json](../../assets/themes/nord.json).
The terminal and its settings preview share [TerminalPalette](../../src/terminal_palette.rs).
Keep ANSI output colors independent of application status colors.

| Purpose | Theme roles | Use |
| --- | --- | --- |
| Main surface | `background`, `foreground`, `border` | Workspace, body text, dividers |
| Dedicated surfaces | `tokens.sidebar`, `tokens.tab_bar`, `tokens.status_bar`, `popover` | Navigation, tabs, footers, menus |
| Supporting details | `muted`, `muted_foreground` | Paths, shortcuts, counts, authentication types |
| Selection and focus | `list_hover`, `list_active`, `ring`, `primary` | Pointer hover, persistent selection, keyboard focus, active pane |
| Status | `success`, `warning`, `danger`, `info` | Connection, caution, failure, and information cues paired with text or shape |

For a healthy connection, color the small dot and keep the label neutral.
A download arrow shows direction throughout the transfer. Add a checkmark
and **Completed** only when the transfer finishes. Users must be able to
identify connection state, selection, and the input target without color.

Measure contrast against the actual background, including selected and
hovered rows. Aim for 4.5:1 for normal text and 3:1 for essential control
boundaries and focus indicators. Keep endpoints, paths, and permissions
legible and visually distinct from disabled controls.

## Actions and feedback

| Intent | Rule | Example |
| --- | --- | --- |
| Submit | Use at most one `primary` button per decision. Match the default keyboard action. | Enter in the password field activates **Connect**. |
| Run a frequent command | Use a `Button` or native navigation control. Choose default or `outline` for ordinary actions and `ghost` for quieter ones. | Label **Upload…** and **Open in SFTP**. A familiar icon can represent **Refresh**. |
| Offer alternatives | Show the most useful row action and put the rest behind a visible menu. Provide a path independent of hover and right-click. | Replace **Pause** with **Resume** in the same slot. Keep verification and discard options in the menu. |
| Confirm a destructive change | Name the object and consequence. Offer **Cancel** and a specific action using the platform confirmation style. | **Remove download record** removes the record alone. **Discard download** requires confirmation because it deletes saved progress and the local partial file. |
| Open an external resource | Reserve `Link` for web and email destinations. | Link to online help. Use a button to reveal a local folder. |

**Keep hover, selection, and focus distinct.** Moving the pointer to a
different row leaves the selection visible. Keyboard focus follows the input
target. Show pressed and menu-open states. Disabled controls ignore presses
and explain unavailable actions when necessary. Keep read-only paths legible
and provide a way to inspect the full value.

**Place feedback where users can act on it.**

| Situation | Response |
| --- | --- |
| Empty collection or no matches | Offer creation for an empty collection. For no matches, retain the query and offer to clear it. |
| Pending work | Show progress only while work is pending. Prevent duplicate submissions, preserve rows during refresh, and keep **Cancel** available for cancellable work. |
| Invalid input or denied permission | Explain the cause and a possible next step beside the field or object. Keep input available for correction. |
| Background result | Show a short result in the status bar with a follow-up such as **Show in folder**. Offer retry for recoverable failures and keep details on the task row. |
| Lost connection | Keep the session identity, output, and status bar. Offer **Reconnect** in the affected pane or session group. |

Use `Role::Status` for routine updates and `Role::Alert` for errors requiring
attention. Keep overlays focused on one decision. Escape dismisses the top
layer first and restores focus to its trigger or a logical successor. Use
motion to explain changes and respect reduced-motion preferences.

## Workspaces

### Sidebar and window

Keep **Terminal**, **SFTP Files**, and **Transfers** at the top and
**Settings** at the bottom. Preserve native window controls, the title bar
drag region, and the Windows in-window menu. Use the window title for the
app name so the sidebar has more room for connections.

Place the new connection action beside **Connections** and the filter
directly below. List **Open** before **Saved**. Show up to six unopened
profiles by default and search all profiles when filtering. End with
**All connections** and the total count. Selecting an online profile in
the current workspace returns to its existing tab.

[01 Sidebar](ui-optimization/01-app-shell-and-sidebar.png) ·
[sidebar.rs](../../src/app/sidebar.rs) · [window_state.rs](../../src/app/window_state.rs)

### Terminal and split panes

- Each pane can have a selected tab. Only the active pane’s selected tab
  gets a 2 px primary top line and a heavier title. When a form or menu
  has focus, keep its keystrokes out of the shell.
- Keep the status icon, name, and close button in that order. On disconnect,
  keep the name and show a hollow dot and a text label. Place the error
  banner above the output with a reason and **Reconnect**. Leave the first
  line of output visible. Retain the session, encoding, and grid dimensions
  in the status bar. Identify a local terminal by its icon and name.
- The **+** button opens the connection picker in the current pane. Its
  adjacent menu offers **New SSH connection**, **Local terminal**, and
  **SFTP Files**. Offer **Open in SFTP** on connected SSH terminals. Group
  split directions in a single **Split** menu and disable it when unavailable.

[02 Terminal](ui-optimization/02-terminal-workspace.png) ·
[tabs.rs](../../src/app/tabs.rs) · [terminal_view.rs](../../src/terminal_view.rs)

### Saved connections

Focus search when **New tab** opens. Show the connection count beside the
heading. Group profiles under **Open in this window** when applicable and
show their tab counts. Align names, addresses, authentication types, status,
and edit controls across rows. Editing may appear on hover or selection
and must remain available from the keyboard.

When credentials are required, expand only the selected row and mask the
password or passphrase. Keep the host visible while preparing, connecting,
cancelling, or showing an authentication error. Allow correction and retry
in place. Clear temporary secrets on cancellation. Show keyboard hints for
selection, connection, editing, deletion, and dismissal in the picker footer.

[03 Saved connections](ui-optimization/03-saved-connections.png) ·
[connection_picker.rs](../../src/connection_picker.rs)

### SSH connection dialog

Edit one profile at a time. Use a title such as **New SSH connection** or
**Edit “prod-web-01”**. Keep the following order so expanding an option
preserves earlier field positions and the tab sequence.

1. **Server.** Place host and port on one row, then username. Keep labels
   visible and reserve placeholders for examples or format hints.
2. **Authentication.** Use a segmented control for **Password** and
   **Public key**. Show either the password field or the private key file
   and optional passphrase in the same area.
3. **Save connection.** Reveal the display name and storage details when
   checked. Offer **Remember password** only for password authentication.
   Identify macOS Keychain or Windows Credential Manager as the store.
4. **Host key verification.** Summarize the verification method when
   collapsed. Allow a SHA-256 fingerprint when expanded. For an unfamiliar
   host, show the host, port, and fingerprint with **Accept once**,
   **Accept and save**, and **Reject**. Stop on a key mismatch.

[04 SSH connection dialog](ui-optimization/04-connection-dialog.png) ·
[connection_dialog.rs](../../src/connection_dialog.rs)

### SFTP Files

- Keep **Back**, **Forward**, and **Up** next to clickable breadcrumbs.
  Click unused path space or use the shortcut to edit the path. Escape
  restores the current directory and returns focus to the list. Keep
  history and sorting independent per tab.
- Give **Name** the remaining width. Allocate 5 rem to **Size**, 9 rem to
  **Last modified**, and 7 rem to **Permissions**. Right-align sizes and use
  monospace for permissions. Show the sort direction in the selected header.
  Preserve selection by file identity across sorting and refresh. Clear it
  if the file disappears. Make truncated names available in full.
- Disable **Download** until a downloadable file is selected. Show completion
  and a reveal action in the status bar. The background progress control
  opens transfers for the current tab. Provide a way back to **All sessions**.

[05 SFTP file browser](ui-optimization/05-sftp-file-browser.png) ·
[files_window.rs](../../src/files_window.rs)

### Transfers

Use a segmented filter with counts for **All**, **In progress**, **Paused**,
**Failed**, and **Completed**. Group tasks by session. Show the host,
endpoint, connection status, and any reconnect action in the group header.
Summarize active tasks, upload and download rates, and total tasks in the footer.

In wide layouts reserve 1 rem for direction and a flexible column for name
and path. Allocate 10 rem each to progress and size, 6 rem to speed, and
8 rem each to status and actions. Use the primary color only for running
progress bars. Use indeterminate progress for an unknown total and omit
the time estimate when it cannot be calculated.

| Task state | Next action |
| --- | --- |
| In progress | Offer **Pause** when supported. Prevent repeated requests while pausing. |
| Manually paused | Offer **Resume**. Reconnecting leaves the task paused. |
| Waiting for connection | Show the waiting count and **Reconnect** in the group header. Automatically resume only recoverable tasks interrupted by the disconnect. |
| Failed | Explain the failure and offer **Retry** or another available recovery action on the original row. |
| Completed | Let users reveal a downloaded file. Clearing completed records leaves files intact. |

[06 Transfers](ui-optimization/06-transfers.png) ·
[view.rs](../../src/files_window/transfers/view.rs) · [transfers.rs](../../src/files_window/transfers.rs)

### Settings

Group settings under **Appearance** and **SFTP Files**. In wide windows,
give labels and help a 13.75 rem (220 px) column. Place controls, previews,
and inline errors in the other column. Mark the selected theme with both a
selection indicator and a border.

- Offer **Follow system**, **Light**, **Dark**, and **Nord**. Keep the
  terminal preview beside the theme choices and update it immediately.
  Avoid a sidebar toggle that could overwrite the saved preference.
- Use one `Select` for **Interface language** and list each language by its
  native name. Keep the field and its menu equally wide, up to 16 rem.
  Let the list scroll beyond 12 rem. Show **Restart now** only for a pending
  change. Explain the consequences and ask for confirmation if a restart
  would close sessions or interrupt transfers.
- Show the read-only download path, **Change…**, and the platform’s reveal
  action. Changing the default destination leaves active downloads in their
  original folders.

[07 Settings](ui-optimization/07-settings.png) · [08 Theme comparison](ui-optimization/08-themes.png) ·
[settings.rs](../../src/settings.rs) · [theme.rs](../../src/theme.rs)

## Keyboard and copy

Follow task order when moving focus. In the picker, use Up and Down to
select a profile and Enter to connect. Escape collapses credentials, clears
a query, or closes a dismissible picker, one step at a time. In a focused
connected terminal, Tab and Shift+Tab go to the shell. Avoid global shortcuts
that intercept terminal input or interfere with input method composition.

| Scope and command | macOS | Windows |
| --- | --- | --- |
| Switch to Terminal, SFTP Files, or Transfers | ⌘1, ⌘2, ⌘3 | Alt+T, Alt+F, Alt+J |
| Open Settings | ⌘, | Ctrl+, |
| Focus the sidebar filter | ⌘K | Ctrl+Shift+K |
| Edit or delete a profile in the picker | ⌘E, ⌘⌫ | Ctrl+E, Ctrl+Delete |
| Edit path, go back, go forward, or go up in SFTP | ⌘L, ⌘[, ⌘], ⌘↑ | Ctrl+L, Alt+←, Alt+→, Alt+↑ |

Keep shortcuts in sync with [app.rs](../../src/app.rs) and the bindings
in each workspace. Use the same verb and availability rules across buttons,
menus, context menus, and tooltips. Make icon-only commands accessible to
keyboard and assistive technology users.

**Use English throughout the project except for internationalization.** This
includes documentation, identifiers, comments, examples, and default UI
copy. Keep translated strings in [locales](../../locales/). Use Fluent
arguments for complete messages so translators can choose natural word
order. Preserve user-provided hostnames, paths, and filenames verbatim.
Use test data in screenshots and examples.

Use nouns for destinations, verbs for commands, and short phrases for
states. Append a single ellipsis to commands that need more input, such
as **Upload…**. An error should identify the object and a recovery step.
For example, “Couldn’t write to the download folder. Choose another folder
and try again.”

## Review checklist

Run the affected workflows in a real window. Choose the checks that apply
to the change and record any platforms or states left unverified.

- [ ] **Window and zoom.** Check the reference, default, and minimum window sizes. Test 14, 16, and 18 px per rem. Cross the 54 rem sidebar breakpoint and resize a split. Headers align with their columns, focus rings remain visible, and the last row is reachable.
- [ ] **Themes and readability.** Check Pearl, Midnight, Nord, and system appearance. Inspect default, hover, selection, focus, disabled, and error states. State remains clear without color and secondary text stays legible.
- [ ] **Keyboard and platform.** Complete the main flow on macOS and Windows using the keyboard. Check window controls, menus, shortcuts, and focus restoration. With two panes connected to different hosts, only the indicated pane receives input.
- [ ] **Connections and credentials.** Exercise first-time trust, failed authentication, retry, cancellation, and disconnect with test hosts. The target remains clear, secrets stay out of titles and messages, and the first output line remains visible after a disconnect.
- [ ] **Data and recovery.** Check empty directories, long names, denied access, and slow refresh. Sorting preserves the selected file. Pause one download and interrupt another by disconnecting. Only the interrupted download resumes automatically after reconnecting.
- [ ] **Localization and accessibility.** Check English, a CJK locale, and longer German or French labels. Buttons fit their text, full paths remain available, and screen readers identify icon commands, status changes, and field errors.

Reuse the buttons, dialogs, status bars, and session indicators in
[ui.rs](../../src/ui.rs). When shared dimensions, theme roles, or keyboard
paths change, update this guide and the relevant tests together. Run
`cargo test --locked -p desktop-gpui` from the repository root for interaction
tests and [localization checks](../../tests/localization.rs). Verify native
menus, input methods, and visual alignment on each target platform.
