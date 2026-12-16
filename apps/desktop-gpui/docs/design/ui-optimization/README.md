# desktop-gpui UI optimization proposal

The [ITerm GPUI design guidelines](../README.md) (简体中文) turn these
proposals into layout, interaction, theme, and review criteria for the client.

Design boards for the GPUI desktop client. Each board puts the current screen
(red pins) next to the proposed screen (green pins). Numbered cards explain each
change: what happens now, what changes, and why, with the rule it follows from
the GPUI Kit Design Guides (`.agents/skills/gpui-kit-design-guides`) and the
source it refers to.

The proposal changes layout, emphasis and feedback only. Features and keyboard
shortcuts stay the same.

| # | Board | Focus |
| --- | --- | --- |
| 00 | [Overview](00-overview.png) | Principles, measurable changes, index |
| 01 | [App shell and sidebar](01-app-shell-and-sidebar.png) | Brand block, row heights, connections section, theme toggle |
| 02 | [Terminal workspace](02-terminal-workspace.png) | Tab bar, new-tab control, pane tools, disconnected state, focus |
| 03 | [Saved connections](03-saved-connections.png) | Inline credential prompt, open hosts, keyboard path, errors |
| 04 | [Connection dialog](04-connection-dialog.png) | Stable field order, nested save options, host key disclosure |
| 05 | [SFTP file browser](05-sftp-file-browser.png) | Breadcrumbs and history, neutral icons, sortable columns, status bar |
| 06 | [Transfers](06-transfers.png) | Columns, state-only color, one action per row, reconnect |
| 07 | [Settings](07-settings.png) | Grouped rows, language Select, inline validation |
| 08 | [Themes check](08-themes.png) | The proposal in Midnight and Nord; missing Nord tokens |

The mockups use the colors from `assets/themes/violet.json` and
`assets/themes/nord.json` and are drawn at 1200 × 760 logical px with a 16 px rem.
The PNGs are exported at 2×.
