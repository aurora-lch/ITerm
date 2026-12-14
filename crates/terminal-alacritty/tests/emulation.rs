use terminal_alacritty::{
    Cell, Color, CursorShape, Event, Flags, NamedColor, Scroll, SelectionType, Side, TermMode,
    Terminal, TerminalSize, point_to_viewport,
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
    assert_eq!(terminal.history_size(), 0);
    terminal.feed(b"a\r\nb\r\nc\r\nd\r\ne");
    assert_eq!(terminal.history_size(), 2);
    assert_eq!(lines(&terminal), ["d", "e"]);
    terminal.scroll_display(Scroll::Top);
    assert_eq!(terminal.content().display_offset, 2);
    assert_eq!(lines(&terminal), ["b", "c"]);
    terminal.scroll_display(Scroll::Bottom);
    assert_eq!(lines(&terminal), ["d", "e"]);
}

#[test]
fn selection_anchors_follow_scrollback_as_the_viewport_and_output_move() {
    let mut terminal = terminal(5, 2, 4);
    terminal.feed(b"one\r\ntwo\r\nthree\r\nfour");
    terminal.scroll_display(Scroll::Top);
    terminal.start_selection(SelectionType::Simple, 0, 0, Side::Left);
    terminal.scroll_display(Scroll::Delta(-1));
    terminal.update_selection(usize::MAX, usize::MAX, Side::Right);
    assert_eq!(terminal.selected_text().as_deref(), Some("one\ntwo\nthree"));

    terminal.feed(b"\r\nfive");
    assert_eq!(terminal.content().display_offset, 2);
    assert_eq!(terminal.selected_text().as_deref(), Some("one\ntwo\nthree"));
    terminal.scroll_display(Scroll::Bottom);
    assert_eq!(terminal.selected_text().as_deref(), Some("one\ntwo\nthree"));
}

#[test]
fn reverse_selection_preserves_wide_and_combining_characters_at_cell_boundaries() {
    let mut terminal = terminal(8, 1, 0);
    terminal.feed("x界e\u{301}z".as_bytes());
    terminal.start_selection(SelectionType::Simple, 0, 4, Side::Left);
    assert!(terminal.selected_text().is_none());
    terminal.update_selection(0, 2, Side::Left);
    assert_eq!(terminal.selected_text().as_deref(), Some("界e\u{301}"));
    assert!(terminal.content().selection.is_some());

    terminal.clear_selection();
    terminal.update_selection(0, 0, Side::Left);
    assert!(terminal.selected_text().is_none());
    assert!(terminal.content().selection.is_none());
}

#[test]
fn multiline_selection_preserves_hard_newlines_and_joins_soft_wraps() {
    let mut terminal = terminal(5, 3, 0);
    terminal.feed(b"abcde12\r\nxy");
    terminal.start_selection(SelectionType::Simple, 0, 1, Side::Left);
    terminal.update_selection(2, 1, Side::Right);
    assert_eq!(terminal.selected_text().as_deref(), Some("bcde12\nxy"));
}

#[test]
fn selecting_a_wrap_placeholder_copies_and_highlights_the_following_wide_glyph() {
    for prefix in ["", "A\r\n"] {
        let mut terminal = terminal(5, 3, 2);
        terminal.feed(prefix.as_bytes());
        terminal.feed("abcd界\u{301}".as_bytes());
        let row = usize::from(!prefix.is_empty());
        terminal.start_selection(SelectionType::Simple, row, 0, Side::Left);
        terminal.update_selection(row, 4, Side::Right);
        assert_eq!(terminal.selected_text().as_deref(), Some("abcd界\u{301}"));
        let content = terminal.content();
        let end =
            point_to_viewport(content.display_offset, content.selection.unwrap().end).unwrap();
        assert_eq!(end.line, row + 1);

        terminal.feed(b"\r\nnext\r\nlast");
        terminal.scroll_display(Scroll::Top);
        assert_eq!(terminal.selected_text().as_deref(), Some("abcd界\u{301}"));
    }
}

#[test]
fn a_wrap_placeholder_with_a_missing_glyph_never_copies_an_unrelated_cell() {
    let mut terminal = terminal(5, 2, 0);
    terminal.feed("abcd界".as_bytes());
    // Erasing the glyph leaves the placeholder in the preceding row.
    terminal.feed(b"\x1b[2;1H\x1b[2Kx");
    assert!(
        cell(&terminal, 0, 4)
            .flags
            .contains(Flags::LEADING_WIDE_CHAR_SPACER)
    );
    terminal.start_selection(SelectionType::Simple, 0, 0, Side::Left);
    terminal.update_selection(0, 4, Side::Right);
    assert_eq!(terminal.selected_text().as_deref(), Some("abcd"));

    // Scrolling down can leave the placeholder on the very last grid row.
    terminal.feed(b"\x1b[T");
    assert!(
        cell(&terminal, 1, 4)
            .flags
            .contains(Flags::LEADING_WIDE_CHAR_SPACER)
    );
    terminal.start_selection(SelectionType::Simple, 1, 0, Side::Left);
    terminal.update_selection(1, 4, Side::Right);
    assert_eq!(terminal.selected_text().as_deref(), Some("abcd"));
}

#[test]
fn copying_across_a_row_with_an_orphan_wide_spacer_preserves_its_remaining_text() {
    let mut terminal = terminal(5, 3, 0);
    terminal.feed("a\r\n界b\r\nc\x1b[2;1H\x1b[P".as_bytes());
    assert_eq!(terminal.content().cursor.point.column.0, 0);
    assert!(
        cell(&terminal, 1, 0)
            .flags
            .contains(Flags::WIDE_CHAR_SPACER)
    );
    terminal.start_selection(SelectionType::Simple, 0, 0, Side::Left);
    terminal.update_selection(2, 0, Side::Right);
    assert_eq!(terminal.selected_text().as_deref(), Some("a\nb\nc"));
    terminal.start_selection(SelectionType::Simple, 1, 0, Side::Left);
    terminal.update_selection(1, 0, Side::Right);
    assert_eq!(terminal.selected_text().as_deref(), Some(""));
}

#[test]
fn copying_preserves_a_wrap_marker_shifted_by_a_terminal_edit() {
    let mut terminal = terminal(5, 2, 0);
    terminal.feed(b"abcde12\x1b[1;1H\x1b[P");
    terminal.start_selection(SelectionType::Simple, 0, 0, Side::Left);
    terminal.update_selection(1, 1, Side::Right);
    assert_eq!(terminal.selected_text().as_deref(), Some("bcde12"));
}

#[test]
fn semantic_and_line_selections_expand_across_soft_wraps() {
    let mut terminal = terminal(5, 3, 0);
    terminal.feed(b"aa words\r\nlast");
    terminal.start_selection(SelectionType::Semantic, 1, 0, Side::Left);
    assert_eq!(terminal.selected_text().as_deref(), Some("words"));
    terminal.start_selection(SelectionType::Lines, 1, 0, Side::Left);
    assert_eq!(terminal.selected_text().as_deref(), Some("aa words\n"));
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
fn closing_output_flushes_an_incomplete_synchronized_frame() {
    let mut terminal = terminal(16, 2, 0);
    terminal.feed(b"\x1b[?2026htail\x1b[6n");
    assert!(terminal.finish_synchronized_update());
    assert_eq!(lines(&terminal), ["tail", ""]);
    assert!(
        terminal
            .take_events()
            .iter()
            .any(|event| { matches!(event, Event::PtyWrite(reply) if reply == "\x1b[1;5R") })
    );
    assert!(!terminal.finish_synchronized_update());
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

#[test]
fn current_directory_follows_complete_osc7_reports_across_feeds() {
    let mut term = terminal(12, 2, 0);
    term.feed(b"\x1b]2;file:///title\x07");
    assert_eq!(term.directory_uri(), None);
    for b in b"\x1b]7;file://work/one;two\x1b" {
        term.feed(&[*b]);
    }
    assert_eq!(term.directory_uri(), None);
    term.feed(b"\\ok");
    assert_eq!(term.directory_uri(), Some("file://work/one;two"));
    term.feed(b"\x1b]7;file:///new\x07");
    assert_eq!(term.directory_uri(), Some("file:///new"));
    term.feed(b"\x1b]7;file:///cancelled\x18");
    assert_eq!(term.directory_uri(), Some("file:///new"));
    term.feed(b"\x1b]7;");
    term.feed(&vec![b'a'; 65536]);
    term.feed(b"\x07");
    assert_eq!(term.directory_uri(), None);
    assert_eq!(lines(&term), ["ok", ""]);
}
