use super::*;
use russh::{ChannelMsg, ChannelReadHalf, ChannelWriteHalf, Sig};
use std::future::Future;
use tokio::{
    sync::{Mutex, Notify, OwnedSemaphorePermit},
    task::{AbortHandle, JoinHandle},
};

const OUTPUT_BUFFER_LIMIT: usize = 1024 * 1024;

pub(super) fn validate_options(options: &TerminalOptions) -> Result<(), SshError> {
    options.size.validate()?;
    if options.term.trim().is_empty() || options.term.contains('\0') {
        return Err(SshError::InvalidConfig(
            "terminal type must not be empty or contain NUL",
        ));
    }
    if let Some(command) = &options.command
        && (command.trim().is_empty() || command.contains('\0'))
    {
        return Err(SshError::InvalidConfig(
            "terminal command must not be empty or contain NUL",
        ));
    }
    Ok(())
}

pub(crate) struct ChannelSignals {
    id: TerminalId,
    channel_id: ChannelId,
    connection_id: ConnectionId,
    state: watch::Sender<TerminalState>,
    connection: StdMutex<Option<Arc<ConnectionInner>>>,
    /// This terminal's slot in the connection's channel budget.
    permit: StdMutex<Option<OwnedSemaphorePermit>>,
}

impl ChannelSignals {
    pub(super) fn retire(&self, state: TerminalState) -> bool {
        let changed = self.state.send_if_modified(|current| {
            if *current == TerminalState::Open {
                *current = state.clone();
                true
            } else {
                false
            }
        });
        drop(locked(&self.permit).take());
        let connection = locked(&self.connection).take();
        if let Some(connection) = connection {
            locked(&connection.signals.terminals).remove(&self.channel_id);
        }
        changed
    }
}

struct EventQueue {
    pending: VecDeque<TerminalEvent>,
    bytes: usize,
    done: bool,
    overflow: bool,
}

struct Events {
    queue: StdMutex<EventQueue>,
    changed: Notify,
}

impl Events {
    fn push(&self, event: TerminalEvent) -> Result<(), ()> {
        let mut queue = locked(&self.queue);
        if queue.done {
            return Ok(());
        }
        let size = event_size(&event);
        if queue.bytes + size > OUTPUT_BUFFER_LIMIT {
            queue.overflow = true;
            queue.done = true;
            drop(queue);
            self.changed.notify_one();
            return Err(());
        }
        queue.bytes += size;
        queue.pending.push_back(event);
        drop(queue);
        self.changed.notify_one();
        Ok(())
    }

    fn finish(&self) {
        locked(&self.queue).done = true;
        self.changed.notify_one();
    }
}

struct ChannelClose {
    channel: Arc<ChannelWriteHalf<client::Msg>>,
    connection_state: watch::Receiver<ConnectionState>,
    runtime: Handle,
    started: AtomicBool,
}

impl ChannelClose {
    fn request(&self) -> Option<JoinHandle<Result<(), SshError>>> {
        if self.started.swap(true, Ordering::AcqRel) {
            return None;
        }
        let channel = self.channel.clone();
        let state = self.connection_state.clone();
        Some(self.runtime.spawn(async move {
            match channel.close().await {
                Err(_) if *state.borrow() != ConnectionState::Connected => Ok(()),
                result => result.map_err(SshError::from),
            }
        }))
    }
}

async fn read_output(
    mut reader: ChannelReadHalf,
    signals: Arc<ChannelSignals>,
    events: Arc<Events>,
    close: Arc<ChannelClose>,
) {
    // Always drain russh's bounded receiver so a paused consumer cannot block
    // the shared SSH dispatcher. Overflow retires only this terminal; keep
    // draining/discarding until the peer closes it or the transport ends.
    while let Some(message) = reader.wait().await {
        if let Some(event) = terminal_event(message) {
            let closed = event == TerminalEvent::Closed;
            if events.push(event).is_err() {
                signals.retire(TerminalState::Failed {
                    message: "terminal output buffer exceeded".into(),
                });
                drop(close.request());
            }
            if closed {
                signals.retire(TerminalState::Closed);
                break;
            }
        }
    }
    events.finish();
}

pub(crate) struct TerminalControl {
    signals: Arc<ChannelSignals>,
    channel: Arc<ChannelWriteHalf<client::Msg>>,
    input_eof: Mutex<bool>,
    close: Arc<ChannelClose>,
    events: Arc<Events>,
    reader: AbortHandle,
}

impl TerminalControl {
    pub(crate) fn state(&self) -> TerminalState {
        self.signals.state.borrow().clone()
    }
    pub(crate) fn subscribe(&self) -> watch::Receiver<TerminalState> {
        self.signals.state.subscribe()
    }
    pub(crate) fn connection_id(&self) -> ConnectionId {
        self.signals.connection_id
    }

    fn begin_close(&self) -> Option<JoinHandle<Result<(), SshError>>> {
        let was_open = self.signals.retire(TerminalState::Closed);
        self.events.finish();
        if was_open { self.close.request() } else { None }
    }

    fn close_now(&self) {
        drop(self.begin_close());
    }

    pub(crate) async fn close(&self) -> Result<(), SshError> {
        if let Some(task) = self.begin_close() {
            // Cancellation/timeout detaches the owned request rather than
            // abandoning an unqueued CLOSE. It retains no transport lease.
            timeout(DISCONNECT_TIMEOUT, task)
                .await
                .map_err(|_| SshError::Timeout)???;
        }
        Ok(())
    }
}

impl Drop for TerminalControl {
    fn drop(&mut self) {
        self.reader.abort();
    }
}

/// A cloneable writer does not keep a closed terminal or its transport alive.
#[derive(Clone)]
pub struct TerminalWriter {
    control: Arc<TerminalControl>,
}

impl TerminalWriter {
    fn ensure_open(&self) -> Result<(), SshError> {
        if self.control.state() == TerminalState::Open {
            Ok(())
        } else {
            Err(SshError::Closed)
        }
    }

    async fn until_closed(
        &self,
        operation: impl Future<Output = Result<(), SshError>>,
    ) -> Result<(), SshError> {
        let mut state = self.control.subscribe();
        tokio::select! {
            biased;
            result = operation => result,
            _ = state.wait_for(|state| *state != TerminalState::Open) => Err(SshError::Closed),
        }
    }

    /// Ordered raw input, respecting SSH flow control. Cancellation may send a
    /// prefix; callers must not automatically retry a cancelled write.
    pub async fn write(&self, bytes: &[u8]) -> Result<(), SshError> {
        self.until_closed(async {
            let eof = self.control.input_eof.lock().await;
            self.ensure_open()?;
            if *eof {
                return Err(SshError::Closed);
            }
            self.control.channel.data(bytes).await?;
            Ok(())
        })
        .await
    }

    pub async fn resize(&self, size: TerminalSize) -> Result<(), SshError> {
        size.validate()?;
        self.until_closed(async {
            self.ensure_open()?;
            self.control
                .channel
                .window_change(size.columns, size.rows, size.pixel_width, size.pixel_height)
                .await?;
            Ok(())
        })
        .await
    }

    pub async fn send_eof(&self) -> Result<(), SshError> {
        self.until_closed(async {
            let mut eof = self.control.input_eof.lock().await;
            if *eof {
                return Ok(());
            }
            self.ensure_open()?;
            self.control.channel.eof().await?;
            *eof = true;
            Ok(())
        })
        .await
    }

    pub(crate) fn from_control(control: Arc<TerminalControl>) -> Self {
        Self { control }
    }
}

/// One independent PTY/shell channel. Closing/dropping it never disconnects a
/// sibling terminal or SFTP channel. Its reader remains cancellation-safe.
pub struct TerminalSession {
    events: Arc<Events>,
    writer: TerminalWriter,
    finished: bool,
}

impl fmt::Debug for TerminalSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TerminalSession")
            .field("id", &self.id())
            .field("state", &self.state())
            .finish()
    }
}

impl TerminalSession {
    pub(super) async fn open(
        connection: &SshConnection,
        options: TerminalOptions,
    ) -> Result<Self, SshError> {
        validate_options(&options)?;
        // A terminal is opened on demand: report a full connection at once
        // rather than queueing behind long-running transfers.
        let permit = connection.try_reserve_channel()?;
        timeout(connection.inner.setup_timeout, async {
            let mut pending_channel = connection.open_channel(permit).await?;
            let channel = pending_channel
                .channel
                .as_mut()
                .expect("confirmed channel exists");
            let signals = Arc::new(ChannelSignals {
                id: TerminalId::next(),
                channel_id: channel.id(),
                connection_id: connection.id(),
                state: watch::channel(TerminalState::Open).0,
                connection: StdMutex::new(Some(connection.inner.clone())),
                permit: StdMutex::new(pending_channel.permit.take()),
            });
            struct Opening(Arc<ChannelSignals>, bool);
            impl Drop for Opening {
                fn drop(&mut self) {
                    if self.1 {
                        self.0.retire(TerminalState::Closed);
                    }
                }
            }
            let mut opening = Opening(signals.clone(), true);
            locked(&connection.inner.signals.terminals)
                .insert(channel.id(), Arc::downgrade(&signals));
            if !connection.is_open() {
                return Err(SshError::Closed);
            }
            let mut pending = VecDeque::new();
            let mut buffered = 0;
            let size = options.size;
            channel
                .request_pty(
                    true,
                    &options.term,
                    size.columns,
                    size.rows,
                    size.pixel_width,
                    size.pixel_height,
                    &[],
                )
                .await?;
            wait_success(channel, "PTY", &mut pending, &mut buffered).await?;
            if let Some(command) = &options.command {
                channel.exec(true, command.as_str()).await?;
                wait_success(channel, "command", &mut pending, &mut buffered).await?;
            } else {
                channel.request_shell(true).await?;
                wait_success(channel, "shell", &mut pending, &mut buffered).await?;
            }
            let channel = pending_channel
                .channel
                .take()
                .expect("acknowledged channel exists");
            let (reader, channel) = channel.split();
            let channel = Arc::new(channel);
            let close = Arc::new(ChannelClose {
                channel: channel.clone(),
                connection_state: connection.subscribe(),
                runtime: Handle::current(),
                started: AtomicBool::new(false),
            });
            let events = Arc::new(Events {
                queue: StdMutex::new(EventQueue {
                    pending,
                    bytes: buffered,
                    done: false,
                    overflow: false,
                }),
                changed: Notify::new(),
            });
            let reader = tokio::spawn(read_output(
                reader,
                signals.clone(),
                events.clone(),
                close.clone(),
            ));
            let control = Arc::new(TerminalControl {
                signals,
                channel,
                input_eof: Mutex::new(false),
                close,
                events: events.clone(),
                reader: reader.abort_handle(),
            });
            opening.1 = false;
            Ok(Self {
                events,
                writer: TerminalWriter { control },
                finished: false,
            })
        })
        .await
        .map_err(|_| SshError::Timeout)?
    }

    pub fn id(&self) -> TerminalId {
        self.writer.control.signals.id
    }
    pub fn connection_id(&self) -> ConnectionId {
        self.writer.control.signals.connection_id
    }
    pub fn writer(&self) -> TerminalWriter {
        self.writer.clone()
    }
    pub fn state(&self) -> TerminalState {
        self.writer.control.state()
    }
    pub fn subscribe(&self) -> watch::Receiver<TerminalState> {
        self.writer.control.subscribe()
    }
    pub(crate) fn control(&self) -> Weak<TerminalControl> {
        Arc::downgrade(&self.writer.control)
    }

    pub async fn next_event(&mut self) -> Result<Option<TerminalEvent>, SshError> {
        if self.finished {
            return Ok(None);
        }
        loop {
            let changed = self.events.changed.notified();
            let (event, done, overflow) = {
                let mut queue = locked(&self.events.queue);
                let event = queue.pending.pop_front();
                if let Some(event) = &event {
                    queue.bytes -= event_size(event);
                }
                (event, queue.done, queue.overflow)
            };
            if let Some(event) = event {
                if event == TerminalEvent::Closed {
                    self.finished = true;
                }
                return Ok(Some(event));
            }
            if done {
                // The channel receiver can close before russh's disconnect
                // callback. Wait for the channel signal before classifying
                // transport failure; cancellation must not swallow it.
                let mut state = self.subscribe();
                state
                    .wait_for(|state| *state != TerminalState::Open)
                    .await
                    .map_err(|_| SshError::Closed)?;
                self.finished = true;
                if overflow {
                    return Err(SshError::TerminalOutputLimit);
                }
                return match self.state() {
                    TerminalState::Failed { message } => Err(SshError::ConnectionLost { message }),
                    _ => Ok(Some(TerminalEvent::Closed)),
                };
            }
            changed.await;
        }
    }

    pub async fn close(self) -> Result<(), SshError> {
        self.writer.control.close().await
    }
}

impl Drop for TerminalSession {
    fn drop(&mut self) {
        self.writer.control.close_now();
    }
}
async fn wait_success(
    channel: &mut Channel<client::Msg>,
    request: &'static str,
    pending: &mut VecDeque<TerminalEvent>,
    buffered: &mut usize,
) -> Result<(), SshError> {
    loop {
        match channel.wait().await {
            Some(ChannelMsg::Success) => return Ok(()),
            Some(ChannelMsg::Failure) => return Err(SshError::RequestRejected(request)),
            Some(ChannelMsg::Close) | None => return Err(SshError::Closed),
            Some(message) => {
                if let Some(event) = terminal_event(message) {
                    // Bound count as well as payload, including zero-length events.
                    *buffered += event_size(&event);
                    if *buffered > SETUP_OUTPUT_LIMIT {
                        return Err(SshError::SetupOutputLimit);
                    }
                    pending.push_back(event);
                }
            }
        }
    }
}

fn event_size(event: &TerminalEvent) -> usize {
    match event {
        TerminalEvent::Data(data) | TerminalEvent::ExtendedData { data, .. } => data.len() + 64,
        TerminalEvent::ExitSignal {
            signal, message, ..
        } => signal.len() + message.len() + 64,
        _ => 64,
    }
}

fn terminal_event(message: ChannelMsg) -> Option<TerminalEvent> {
    match message {
        ChannelMsg::Data { data } => Some(TerminalEvent::Data(data.to_vec())),
        ChannelMsg::ExtendedData { data, ext } => Some(TerminalEvent::ExtendedData {
            code: ext,
            data: data.to_vec(),
        }),
        ChannelMsg::Eof => Some(TerminalEvent::Eof),
        ChannelMsg::Close => Some(TerminalEvent::Closed),
        ChannelMsg::ExitStatus { exit_status } => Some(TerminalEvent::ExitStatus(exit_status)),
        ChannelMsg::ExitSignal {
            signal_name,
            core_dumped,
            error_message,
            ..
        } => Some(TerminalEvent::ExitSignal {
            signal: signal_name_string(signal_name),
            core_dumped,
            message: error_message,
        }),
        _ => None,
    }
}

fn signal_name_string(signal: Sig) -> String {
    match signal {
        Sig::ABRT => "ABRT",
        Sig::ALRM => "ALRM",
        Sig::FPE => "FPE",
        Sig::HUP => "HUP",
        Sig::ILL => "ILL",
        Sig::INT => "INT",
        Sig::KILL => "KILL",
        Sig::PIPE => "PIPE",
        Sig::QUIT => "QUIT",
        Sig::SEGV => "SEGV",
        Sig::TERM => "TERM",
        Sig::USR1 => "USR1",
        Sig::Custom(name) => return name,
    }
    .into()
}
