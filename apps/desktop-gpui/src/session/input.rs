use std::sync::Mutex;

use async_channel::TrySendError;
use iterm_core::terminal_input::TerminalInputQueue;
use tokio::sync::Notify;

use super::{Command, InputError};

#[derive(Default)]
struct State {
    input: TerminalInputQueue,
    closed: bool,
}

/// One terminal writer drains the FIFO. Only the protocol parser waits for space.
#[derive(Default)]
pub(super) struct CommandQueue {
    state: Mutex<State>,
    available: Notify,
    space: Notify,
}

impl CommandQueue {
    pub(super) fn try_send(&self, command: Command) -> Result<(), TrySendError<Command>> {
        let mut state = self.state.lock().unwrap();
        if state.closed {
            return Err(TrySendError::Closed(command));
        }
        match command {
            Command::Write(bytes) => state
                .input
                .try_write(bytes)
                .map_err(|bytes| TrySendError::Full(Command::Write(bytes)))?,
            Command::Resize(size) => state.input.resize(size),
        }
        drop(state);
        self.available.notify_one();
        Ok(())
    }

    pub(super) async fn send(&self, mut command: Command) -> Result<(), InputError> {
        loop {
            match self.try_send(command) {
                Ok(()) => return Ok(()),
                Err(TrySendError::Closed(_)) => return Err(InputError::Closed),
                Err(TrySendError::Full(pending)) => command = pending,
            }
            self.space.notified().await;
        }
    }

    pub(super) async fn recv(&self) -> Option<Command> {
        loop {
            {
                let mut state = self.state.lock().unwrap();
                if let Some(command) = state.input.pop_front() {
                    self.space.notify_one();
                    return Some(command);
                }
                if state.closed {
                    return None;
                }
            }
            self.available.notified().await;
        }
    }

    pub(super) fn close(&self) {
        let mut state = self.state.lock().unwrap();
        state.closed = true;
        state.input.clear();
        drop(state);
        self.available.notify_one();
        self.space.notify_one();
    }

    #[cfg(test)]
    pub(super) fn with_capacity(capacity: usize) -> Self {
        Self {
            state: Mutex::new(State {
                input: TerminalInputQueue::new(capacity),
                closed: false,
            }),
            ..Self::default()
        }
    }

    #[cfg(test)]
    pub(super) fn is_empty(&self) -> bool {
        self.state.lock().unwrap().input.is_empty()
    }
}
