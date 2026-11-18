# Alacritty frontend adapter

`terminal-alacritty` integrates `alacritty_terminal =0.26.0` without starting a
PTY, shell, event-loop thread, or async runtime. It owns terminal emulation:
the persistent ANSI/UTF-8 parser, screen grid, cursor, modes, and bounded
scrollback. It has no dependency on `core` or GPUI.

```rust
use terminal_alacritty::{Color, Event, NamedColor, Terminal, TerminalSize};

let mut terminal = Terminal::new(TerminalSize { columns: 80, rows: 24 }, 1_000)?;
terminal.feed(b"\x1b[32mHello\x1b[0m\r\n");
let content = terminal.content();
let first = content.display_iter.into_iter().next().unwrap();
assert_eq!(first.c, 'H');
assert_eq!(first.fg, Color::Named(NamedColor::Green));

terminal.feed(b"\x1b[6n");
assert!(terminal.take_events().iter().any(|event| matches!(event, Event::PtyWrite(_))));
# Ok::<(), Box<dyn std::error::Error>>(())
```

## Ownership and integration

- The application/session model owns `Terminal`; a view borrows its content.
  Continue feeding output while a retained session's view is hidden.
- Feed backend bytes directly, in order, without decoding or stripping ANSI.
  The parser retains partial sequences and partial UTF-8 between calls.
- `content()` borrows Alacritty render data. Relevant Alacritty types are
  re-exported from **this adapter only**. Convert grid points with
  `point_to_viewport(content.display_offset, point)` and account for wide-char
  spacers, zero-width combining characters, cell flags, and cursor visibility.
- Drain `take_events()` after every input batch. Forward `Event::PtyWrite`
  replies through the same backend write path as user input. Other events,
  such as title/bell updates and color/size requests, belong to the frontend.
  The queue is in memory; the host is responsible for draining it regularly.
- `Event::TextAreaSizeRequest` formatters accept the re-exported `WindowSize`.
  The host supplies its grid dimensions and measured cell size to answer them.
- Synchronized updates (DEC mode 2026) can buffer an incomplete frame. Schedule
  the deadline returned by `synchronized_update_deadline()` on the host's
  existing event loop, then call `expire_synchronized_update(now)` and refresh
  the view if it returns `true`. This also releases any buffered protocol
  replies, so drain events after expiry. `feed()` services an overdue deadline
  before parsing new bytes. The adapter does not create its own timer/runtime.
- Notify the frontend after feeding a batch or expiring an update; host-event
  delivery does not replace the frontend's repaint scheduling.
- OSC 52 is disabled. The adapter performs no clipboard, URL, filesystem,
  process, or network actions in response to output.
- Resizing validates at least two columns and one row before changing the
  grid. Resize the emulation and its backend separately; this crate never
  controls a backend.

The dependency direction is `desktop-gpui -> terminal-alacritty`. Backend
services remain in `core`.

## Verification

```sh
cargo test --locked -p terminal-alacritty
cargo clippy --locked -p terminal-alacritty --all-targets -- -D warnings
cargo doc --locked -p terminal-alacritty --no-deps
```
