//! Frontend-owned Alacritty terminal emulation, independent of transport and UI.
#![doc = include_str!("../README.md")]

use std::{fmt, sync::mpsc, time::Instant};

use alacritty_terminal::{
    event::EventListener,
    grid::Dimensions,
    term::{Config, MIN_COLUMNS, MIN_SCREEN_LINES, Osc52, Term},
    vte::ansi::Processor,
};

pub use alacritty_terminal::{
    event::{Event, WindowSize},
    grid::Scroll,
    term::{
        RenderableContent, TermMode,
        cell::{Cell, Flags},
        color::Colors,
        point_to_viewport,
    },
    vte::ansi::{Color, CursorShape, NamedColor, Rgb},
};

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
            events,
            size,
        })
    }

    /// Feed ordered raw output bytes. UTF-8 and escape sequences may span feeds.
    /// Drain host events after each batch so reply and notification queues stay small.
    pub fn feed(&mut self, bytes: &[u8]) {
        self.expire_synchronized_update(Instant::now());
        self.parser.advance(&mut self.term, bytes);
    }

    /// Deadline for an incomplete synchronized update (DEC mode 2026).
    /// The host should schedule this on its existing event loop, including
    /// while no output is arriving, and service it with `expire_synchronized_update`.
    pub fn synchronized_update_deadline(&self) -> Option<Instant> {
        self.parser.sync_timeout().sync_timeout()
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
        self.term.renderable_content()
    }

    pub fn scroll_display(&mut self, scroll: Scroll) {
        self.term.scroll_display(scroll);
    }

    /// Drain events exactly once, in emission order. `Event::PtyWrite` contains
    /// terminal protocol replies that the caller should send to its backend.
    /// Other events, including color/size queries, are explicit host requests.
    pub fn take_events(&mut self) -> Vec<Event> {
        self.events.try_iter().collect()
    }
}
