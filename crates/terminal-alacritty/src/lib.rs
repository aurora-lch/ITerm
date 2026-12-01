//! Frontend-owned Alacritty terminal emulation, independent of transport and UI.
#![doc = include_str!("../README.md")]

mod directory;

use std::{fmt, sync::mpsc, time::Instant};

use alacritty_terminal::{
    event::EventListener,
    grid::Dimensions,
    index::{Column, Line, Point},
    selection::{Selection, SelectionRange, SelectionType as AlacrittySelectionType},
    term::{
        Config, MIN_COLUMNS, MIN_SCREEN_LINES, Osc52, RenderableCursor, Term, cell::LineLength,
        viewport_to_point,
    },
    vte::ansi::Processor,
};

pub use alacritty_terminal::{
    event::{Event, WindowSize},
    grid::Scroll,
    index::Side,
    sync::FairMutex,
    term::{
        RenderableContent, TermMode,
        cell::{Cell, Flags},
        color::Colors,
        point_to_viewport,
    },
    vte::ansi::{Color, CursorShape, NamedColor, Rgb},
};

/// How a pointer selection expands from its anchor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectionType {
    Simple,
    Semantic,
    Lines,
}

/// Character dimensions. Pixel dimensions belong to the renderer and transport.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TerminalSize {
    pub columns: u16,
    pub rows: u16,
}

impl TerminalSize {
    fn validate(self) -> Result<(), InvalidSize> {
        if usize::from(self.columns) < MIN_COLUMNS || usize::from(self.rows) < MIN_SCREEN_LINES {
            Err(InvalidSize(self))
        } else {
            Ok(())
        }
    }
}

impl Dimensions for TerminalSize {
    fn total_lines(&self) -> usize {
        self.screen_lines()
    }

    fn screen_lines(&self) -> usize {
        usize::from(self.rows)
    }

    fn columns(&self) -> usize {
        usize::from(self.columns)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InvalidSize(pub TerminalSize);

impl fmt::Display for InvalidSize {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "terminal size {}x{} requires at least {MIN_COLUMNS} columns and {MIN_SCREEN_LINES} row",
            self.0.columns, self.0.rows,
        )
    }
}

impl std::error::Error for InvalidSize {}

struct EventProxy(mpsc::Sender<Event>);

impl EventListener for EventProxy {
    fn send_event(&self, event: Event) {
        // A dropped receiver means its frontend owner is already gone.
        let _ = self.0.send(event);
    }
}

/// A single terminal grid and persistent parser. No runtime, process, or I/O is created.
///
/// Keep this value in the frontend's session model while output is being consumed,
/// including when its view is hidden. Transport lifetime remains the backend's job.
pub struct Terminal {
    term: Term<EventProxy>,
    parser: Processor,
    directory: directory::DirectoryReport,
    events: mpsc::Receiver<Event>,
    size: TerminalSize,
}

impl Terminal {
    /// Create a grid with a bounded number of scrollback lines. OSC 52 is disabled;
    /// terminal output never reads or writes the system clipboard here.
    pub fn new(size: TerminalSize, scrollback_lines: usize) -> Result<Self, InvalidSize> {
        size.validate()?;
        let (sender, events) = mpsc::channel();
        let config = Config {
            scrolling_history: scrollback_lines,
            osc52: Osc52::Disabled,
            ..Config::default()
        };
        Ok(Self {
            term: Term::new(config, &size, EventProxy(sender)),
            parser: Processor::default(),
            directory: Default::default(),
            events,
            size,
        })
    }

    /// Feed ordered raw output bytes. UTF-8 and escape sequences may span feeds.
    /// Drain host events after each batch so reply and notification queues stay small.
    pub fn feed(&mut self, bytes: &[u8]) {
        self.expire_synchronized_update(Instant::now());
        self.directory.feed(bytes);
        self.parser.advance(&mut self.term, bytes);
    }

    /// The most recent complete OSC 7 report in this terminal's byte stream.
    pub fn directory_uri(&self) -> Option<&str> {
        self.directory.uri.as_deref()
    }

    /// Deadline for an incomplete synchronized update (DEC mode 2026).
    /// The host should schedule this on its existing event loop, including
    /// while no output is arriving, and service it with `expire_synchronized_update`.
    pub fn synchronized_update_deadline(&self) -> Option<Instant> {
        self.parser.sync_timeout().sync_timeout()
    }

    /// Commit an incomplete synchronized frame when the output stream ends.
    pub fn finish_synchronized_update(&mut self) -> bool {
        if self.synchronized_update_deadline().is_none() {
            return false;
        }
        self.parser.stop_sync(&mut self.term);
        true
    }

    /// Flush an overdue synchronized frame and its queued protocol replies.
    /// Returns whether the host should repaint and drain events. No timer or
    /// runtime is created by the adapter; the host supplies the current time.
    pub fn expire_synchronized_update(&mut self, now: Instant) -> bool {
        if self
            .synchronized_update_deadline()
            .is_some_and(|deadline| deadline <= now)
        {
            self.parser.stop_sync(&mut self.term);
            true
        } else {
            false
        }
    }

    pub fn size(&self) -> TerminalSize {
        self.size
    }

    /// Resize emulation only. The caller must also resize its PTY/SSH channel.
    /// Invalid dimensions leave the existing grid unchanged.
    pub fn resize(&mut self, size: TerminalSize) -> Result<(), InvalidSize> {
        size.validate()?;
        self.term.resize(size);
        self.size = size;
        Ok(())
    }

    /// Borrow the visible cells, cursor, modes, selection, and dynamic colors.
    /// Use `point_to_viewport` with `display_offset` when positioning cells.
    pub fn content(&self) -> RenderableContent<'_> {
        let grid = self.term.grid();
        let mode = *self.term.mode();
        let mut point = if mode.contains(TermMode::VI) {
            self.term.vi_mode_cursor.point
        } else {
            grid.cursor.point
        };
        // DCH can leave the cursor on an unpaired spacer, including at column zero.
        if grid[point].flags.contains(Flags::WIDE_CHAR_SPACER)
            && point.column > 0
            && grid[point.line][point.column - 1]
                .flags
                .contains(Flags::WIDE_CHAR)
        {
            point.column -= 1;
        }
        let shape = if mode.intersects(TermMode::VI | TermMode::SHOW_CURSOR) {
            self.term.cursor_style().shape
        } else {
            CursorShape::Hidden
        };
        RenderableContent {
            display_iter: grid.display_iter(),
            cursor: RenderableCursor { point, shape },
            selection: self.selection_range(),
            display_offset: grid.display_offset(),
            colors: self.term.colors(),
            mode,
        }
    }

    pub fn scroll_display(&mut self, scroll: Scroll) {
        self.term.scroll_display(scroll);
    }

    /// Number of lines currently retained above the active screen.
    pub fn history_size(&self) -> usize {
        self.term.history_size()
    }

    /// Begin a selection at a cell side in the current viewport, replacing the previous selection.
    pub fn start_selection(&mut self, kind: SelectionType, row: usize, col: usize, side: Side) {
        let point = self.selection_point(row, col);
        let kind = match kind {
            SelectionType::Simple => AlacrittySelectionType::Simple,
            SelectionType::Semantic => AlacrittySelectionType::Semantic,
            SelectionType::Lines => AlacrittySelectionType::Lines,
        };
        self.term.selection = Some(Selection::new(kind, point, side));
    }

    /// Move the active selection's endpoint, clamping the cell to the current viewport.
    pub fn update_selection(&mut self, row: usize, col: usize, side: Side) {
        let point = self.selection_point(row, col);
        if let Some(selection) = &mut self.term.selection {
            selection.update(point, side);
        }
    }

    fn selection_point(&self, row: usize, col: usize) -> Point {
        let row = row.min(self.term.screen_lines() - 1);
        let col = Column(col.min(self.term.columns() - 1));
        viewport_to_point(self.term.grid().display_offset(), Point::new(row, col))
    }

    /// Remove the active selection.
    pub fn clear_selection(&mut self) {
        self.term.selection = None;
    }

    /// Extract the selected text using the grid's wrap and Unicode cell information.
    pub fn selected_text(&self) -> Option<String> {
        let selection = self.term.selection.as_ref()?;
        let range = self.selection_range()?;
        let mut text = self.range_text(range);
        if selection.ty == AlacrittySelectionType::Lines {
            text.push('\n');
        }
        Some(text)
    }

    /// Text on the live shell cursor's logical line, including soft wraps.
    /// Alternate-screen applications and oversized lines do not supply a shell prompt.
    pub fn cursor_line_text(&self) -> Option<String> {
        if self.term.mode().contains(TermMode::ALT_SCREEN) {
            return None;
        }
        let cursor = self.term.grid().cursor.point;
        let start = self.term.line_search_left(cursor);
        let end = self.term.line_search_right(cursor);
        let rows = (end.line.0 - start.line.0 + 1) as usize;
        if rows.saturating_mul(self.term.columns()) > 16 * 1024 {
            return None;
        }
        Some(self.range_text(SelectionRange::new(start, end, false)))
    }

    fn range_text(&self, range: SelectionRange) -> String {
        let last_col = self.term.last_column();
        let mut text = String::new();
        for line in (range.start.line.0..=range.end.line.0).map(Line) {
            let row = &self.term.grid()[line];
            let mut first = if line == range.start.line {
                range.start.column
            } else {
                Column(0)
            };
            let mut last = if line == range.end.line {
                range.end.column
            } else {
                last_col
            };
            let hard_break = last == last_col && {
                let occupied = row.line_length();
                occupied == 0 || !row[occupied - 1].flags.contains(Flags::WRAPLINE)
            };

            // Alacritty 0.26 looks one column left of a trailing spacer and one
            // row above a wrap placeholder. Skip unpaired spacers and let the
            // following row provide a wrapped glyph (including combining marks).
            while first <= last
                && row[first].flags.contains(Flags::WIDE_CHAR_SPACER)
                && (first == 0 || !row[first - 1].flags.contains(Flags::WIDE_CHAR))
            {
                first += 1;
            }
            if last == last_col && row[last].flags.contains(Flags::LEADING_WIDE_CHAR_SPACER) {
                last -= 1;
            }
            if first <= last {
                text.push_str(
                    &self
                        .term
                        .bounds_to_string(Point::new(line, first), Point::new(line, last)),
                );
            }
            if hard_break {
                text.push('\n');
            }
        }
        if text.ends_with('\n') {
            text.pop();
        }
        text
    }

    fn selection_range(&self) -> Option<SelectionRange> {
        let mut range = self.term.selection.as_ref()?.to_range(&self.term)?;
        let end = range.end;
        let grid = self.term.grid();
        if end.column == self.term.last_column()
            && end.line < self.term.bottommost_line()
            && grid[end]
                .flags
                .contains(Flags::WRAPLINE | Flags::LEADING_WIDE_CHAR_SPACER)
        {
            let glyph = Point::new(end.line + 1, Column(0));
            if grid[glyph].flags.contains(Flags::WIDE_CHAR) {
                range.end = glyph;
            }
        }
        Some(range)
    }

    /// Drain events exactly once, in emission order. `Event::PtyWrite` contains
    /// terminal protocol replies that the caller should send to its backend.
    /// Other events, including color/size queries, are explicit host requests.
    pub fn take_events(&mut self) -> Vec<Event> {
        self.events.try_iter().collect()
    }
}
