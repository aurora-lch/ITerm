use terminal_alacritty::{
    Cell, Color, CursorShape, Event, Flags, NamedColor, Scroll, TermMode, Terminal, TerminalSize,
    point_to_viewport,
};

fn terminal(columns: u16, rows: u16, history: usize) -> Terminal {
    Terminal::new(TerminalSize { columns, rows }, history).unwrap()
}

fn lines(terminal: &Terminal) -> Vec<String> {
    let mut lines = vec![String::new(); usize::from(terminal.size().rows)];
    let content = terminal.content();
    for indexed in content.display_iter {
        let Some(point) = point_to_viewport(content.display_offset, indexed.point) else {
            continue;
        };
        if indexed
            .flags
            .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
        {
            continue;
        }
        lines[point.line].push(indexed.c);
        if let Some(combining) = indexed.zerowidth() {
            lines[point.line].extend(combining);
        }
    }
    lines
        .into_iter()
        .map(|line| line.trim_end().to_owned())
        .collect()
}

fn cell(terminal: &Terminal, row: usize, column: usize) -> Cell {
    let mut content = terminal.content();
    content
        .display_iter
        .find(|cell| {
            point_to_viewport(content.display_offset, cell.point)
                .is_some_and(|point| point.line == row && point.column.0 == column)
        })
        .unwrap()
        .cell
        .clone()
}

#[test]
fn byte_sized_feeds_preserve_utf8_ansi_and_combining_cells() {
    let mut terminal = terminal(16, 2, 0);
    for byte in "a\x1b[31;1m界e\u{301}\x1b[0m!".as_bytes() {
        terminal.feed(&[*byte]);
    }

    assert_eq!(lines(&terminal), ["a界e\u{301}!", ""]);
    assert_eq!(cell(&terminal, 0, 1).fg, Color::Named(NamedColor::Red));
    assert!(
        cell(&terminal, 0, 1)
            .flags
            .contains(Flags::BOLD | Flags::WIDE_CHAR)
    );
    assert!(
        cell(&terminal, 0, 2)
            .flags
            .contains(Flags::WIDE_CHAR_SPACER)
    );
    assert_eq!(cell(&terminal, 0, 3).zerowidth(), Some(&['\u{301}'][..]));
    assert_eq!(
        cell(&terminal, 0, 4).fg,
        Color::Named(NamedColor::Foreground)
    );
    assert_eq!(terminal.content().cursor.point.column.0, 5);
}

#[test]
fn carriage_return_and_erase_update_existing_output() {
    let mut terminal = terminal(24, 2, 0);
    terminal.feed(b"progress 10%\r\x1b[2Kdone");
    assert_eq!(lines(&terminal), ["done", ""]);
    assert_eq!(terminal.content().cursor.point.column.0, 4);
}

#[test]
fn invalid_dimensions_leave_existing_content_unchanged() {
    let mut terminal = terminal(8, 2, 0);
    terminal.feed(b"keep");

    for size in [
        TerminalSize {
            columns: 0,
            rows: 2,
        },
        TerminalSize {
            columns: 1,
            rows: 2,
        },
        TerminalSize {
            columns: 8,
            rows: 0,
        },
    ] {
        assert!(Terminal::new(size, 0).is_err());
        assert!(terminal.resize(size).is_err());
        assert_eq!(
            terminal.size(),
            TerminalSize {
                columns: 8,
                rows: 2
            }
        );
        assert_eq!(lines(&terminal), ["keep", ""]);
    }
}

#[test]
fn resize_changes_the_grid_without_discarding_short_output() {
    let mut terminal = terminal(8, 2, 0);
    terminal.feed(b"first\r\nsecond");
    terminal
        .resize(TerminalSize {
            columns: 12,
            rows: 4,
        })
        .unwrap();
    assert_eq!(
        terminal.size(),
        TerminalSize {
            columns: 12,
            rows: 4
        }
    );
    assert_eq!(lines(&terminal), ["first", "second", "", ""]);
}

#[test]
fn scrollback_limit_and_viewport_coordinates_are_preserved() {
    let mut terminal = terminal(8, 2, 2);
    terminal.feed(b"a\r\nb\r\nc\r\nd\r\ne");
    assert_eq!(lines(&terminal), ["d", "e"]);
    terminal.scroll_display(Scroll::Top);
    assert_eq!(terminal.content().display_offset, 2);
    assert_eq!(lines(&terminal), ["b", "c"]);
    terminal.scroll_display(Scroll::Bottom);
    assert_eq!(lines(&terminal), ["d", "e"]);
}

#[test]
fn leaving_the_alternate_screen_restores_primary_output() {
    let mut terminal = terminal(12, 2, 2);
    terminal.feed(b"main\x1b[?1049h\x1b[Halt");
    assert!(terminal.content().mode.contains(TermMode::ALT_SCREEN));
    assert_eq!(lines(&terminal), ["alt", ""]);
    terminal.feed(b"\x1b[?1049l");
    assert!(!terminal.content().mode.contains(TermMode::ALT_SCREEN));
    assert_eq!(lines(&terminal), ["main", ""]);
}

#[test]
fn protocol_replies_and_host_events_are_returned_in_order_once() {
    let mut terminal = terminal(8, 2, 0);
    terminal.feed(b"hi\x1b[6n\x1b]2;Server\x07\x07");
    let events: Vec<_> = terminal
        .take_events()
        .into_iter()
        .filter_map(|event| match event {
            Event::PtyWrite(reply) => Some(format!("reply:{reply}")),
            Event::Title(title) => Some(format!("title:{title}")),
            Event::Bell => Some("bell".to_owned()),
            _ => None,
        })
        .collect();
    assert_eq!(events, ["reply:\x1b[1;3R", "title:Server", "bell"]);
    assert!(terminal.take_events().is_empty());
}

#[test]
fn osc52_does_not_access_the_host_clipboard() {
    let mut terminal = terminal(8, 2, 0);
    terminal.feed(b"\x1b]52;c;SGVsbG8=\x07\x1b]52;c;?\x07");
    assert!(
        !terminal
            .take_events()
            .iter()
            .any(|event| { matches!(event, Event::ClipboardLoad(..) | Event::ClipboardStore(..)) })
    );
}

#[test]
fn cursor_visibility_is_available_to_the_renderer() {
    let mut terminal = terminal(8, 2, 0);
    terminal.feed(b"\x1b[?25l");
    assert_eq!(terminal.content().cursor.shape, CursorShape::Hidden);
    terminal.feed(b"\x1b[?25h");
    assert_ne!(terminal.content().cursor.shape, CursorShape::Hidden);
}

#[test]
fn a_host_can_answer_pixel_size_queries_using_only_the_adapter_api() {
    use terminal_alacritty::WindowSize;

    let mut terminal = terminal(80, 24, 0);
    terminal.feed(b"\x1b[14t");
    let mut replies = Vec::new();
    for event in terminal.take_events() {
        if let Event::TextAreaSizeRequest(format) = event {
            replies.push(format(WindowSize {
                num_lines: 24,
                num_cols: 80,
                cell_width: 8,
                cell_height: 16,
            }));
        }
    }
    assert_eq!(replies, ["\x1b[4;384;640t"]);
}

#[test]
fn an_idle_host_can_expire_an_interrupted_synchronized_update() {
    use std::time::Duration;

    let mut terminal = terminal(16, 2, 0);
    terminal.feed(b"\x1b[?2026hready\x1b[6n");
    assert_eq!(lines(&terminal), ["", ""]);
    let deadline = terminal.synchronized_update_deadline().unwrap();
    assert!(!terminal.expire_synchronized_update(deadline - Duration::from_nanos(1)));
    assert!(terminal.expire_synchronized_update(deadline));
    assert_eq!(lines(&terminal), ["ready", ""]);
    assert!(
        terminal
            .take_events()
            .iter()
            .any(|event| { matches!(event, Event::PtyWrite(reply) if reply == "\x1b[1;6R") })
    );
    assert!(terminal.synchronized_update_deadline().is_none());
    assert!(!terminal.expire_synchronized_update(deadline));
}

#[test]
fn a_later_feed_flushes_an_overdue_synchronized_update_before_new_output() {
    use std::time::{Duration, Instant};

    let mut terminal = terminal(16, 2, 0);
    terminal.feed(b"\x1b[?2026hold");
    let deadline = terminal.synchronized_update_deadline().unwrap();
    std::thread::sleep(
        deadline.saturating_duration_since(Instant::now()) + Duration::from_millis(1),
    );
    terminal.feed(b"new\x1b[6n");
    assert_eq!(lines(&terminal), ["oldnew", ""]);
    assert!(
        terminal
            .take_events()
            .iter()
            .any(|event| { matches!(event, Event::PtyWrite(reply) if reply == "\x1b[1;7R") })
    );
    assert!(terminal.synchronized_update_deadline().is_none());
}

#[test]
fn a_completed_synchronized_frame_is_visible_without_waiting_for_a_timer() {
    let mut terminal = terminal(16, 2, 0);
    terminal.feed(b"\x1b[?2026hready\x1b[?2026l");
    assert_eq!(lines(&terminal), ["ready", ""]);
    assert!(terminal.synchronized_update_deadline().is_none());
}
