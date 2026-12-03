//! Ordered terminal input shared by local and SSH frontend writers.

use std::collections::VecDeque;

use crate::ssh::TerminalSize;

/// Maximum encoded size of a single user input, including paste delimiters.
pub const MAX_USER_INPUT_BYTES: usize = 1024 * 1024;

#[derive(Debug, PartialEq, Eq)]
pub enum TerminalInput {
    Write(Vec<u8>),
    Resize(TerminalSize),
}

pub struct TerminalInputQueue {
    items: VecDeque<TerminalInput>,
    capacity: usize,
}

impl Default for TerminalInputQueue {
    fn default() -> Self {
        Self::new(128)
    }
}

impl TerminalInputQueue {
    pub fn new(capacity: usize) -> Self {
        assert!(capacity > 0);
        Self {
            items: VecDeque::new(),
            capacity,
        }
    }

    pub fn can_write(&self) -> bool {
        self.items.len() < self.capacity
    }

    /// Return the original input on backpressure, before copying borrowed bytes.
    pub fn try_write<B: Into<Vec<u8>>>(&mut self, bytes: B) -> Result<(), B> {
        if !self.can_write() {
            return Err(bytes);
        }
        self.items.push_back(TerminalInput::Write(bytes.into()));
        Ok(())
    }

    /// Reserve one extra slot for a trailing resize when the regular queue is full.
    /// Only adjacent resizes coalesce, so bytes retain their position between resizes.
    pub fn resize(&mut self, size: TerminalSize) {
        if let Some(TerminalInput::Resize(last)) = self.items.back_mut() {
            *last = size;
        } else {
            self.items.push_back(TerminalInput::Resize(size));
        }
    }

    pub fn pop_front(&mut self) -> Option<TerminalInput> {
        self.items.pop_front()
    }

    pub fn clear(&mut self) {
        self.items.clear();
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}
