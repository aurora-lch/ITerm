use super::*;
use russh::{ChannelMsg, ChannelReadHalf, ChannelWriteHalf, Sig};
use std::future::Future;
use tokio::sync::Mutex;

pub(super) fn validate_options(options: &TerminalOptions) -> Result<(), SshError> {
    options.size.validate()?;
    if options.term.trim().is_empty() || options.term.contains('\0') {
        return Err(SshError::InvalidConfig(
            "terminal type must not be empty or contain NUL",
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
}

impl ChannelSignals {
    pub(super) fn retire(&self, state: TerminalState) {
        self.state.send_if_modified(|current| {
            if *current == TerminalState::Open {
                *current = state.clone();
                true
            } else {
                false
            }
        });
        if let Some(connection) = locked(&self.connection).take() {
            locked(&connection.signals.terminals).remove(&self.channel_id);
        }
    }

    fn connection(&self) -> Option<Arc<ConnectionInner>> {
        locked(&self.connection).clone()
    }
}

pub(crate) struct TerminalControl {
    signals: Arc<ChannelSignals>,
    channel: Arc<ChannelWriteHalf<client::Msg>>,
    input_eof: Mutex<bool>,
    runtime: Handle,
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

    fn close_now(&self) {
        let was_open = self.state() == TerminalState::Open;
        let lease = self.signals.connection();
        self.signals.retire(TerminalState::Closed);
        if was_open {
            let channel = self.channel.clone();
            self.runtime.spawn(async move {
                let _lease = lease;
                let _ = timeout(DISCONNECT_TIMEOUT, channel.close()).await;
            });
        }
    }

    pub(crate) async fn close(&self) -> Result<(), SshError> {
        let was_open = self.state() == TerminalState::Open;
        let _lease = self.signals.connection();
        self.signals.retire(TerminalState::Closed);
        if !was_open {
            return Ok(());
        }
        timeout(DISCONNECT_TIMEOUT, self.channel.close())
            .await
            .map_err(|_| SshError::Timeout)??;
        Ok(())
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
    reader: ChannelReadHalf,
    writer: TerminalWriter,
    pending: VecDeque<TerminalEvent>,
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
        timeout(connection.inner.setup_timeout, async {
            let mut pending_channel = connection.open_channel().await?;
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
            channel.request_shell(true).await?;
            wait_success(channel, "shell", &mut pending, &mut buffered).await?;
            let channel = pending_channel
                .channel
                .take()
                .expect("acknowledged channel exists");
            let (reader, channel) = channel.split();
            let control = Arc::new(TerminalControl {
                signals,
                channel: Arc::new(channel),
                input_eof: Mutex::new(false),
                runtime: Handle::current(),
            });
            opening.1 = false;
            Ok(Self {
                reader,
                writer: TerminalWriter { control },
                pending,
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
        if let Some(event) = self.pending.pop_front() {
            return Ok(Some(event));
        }
        if self.finished {
            return Ok(None);
        }
        loop {
            match self.reader.wait().await {
                Some(message) => {
                    if let Some(event) = terminal_event(message) {
                        if event == TerminalEvent::Closed {
                            self.finished = true;
                            self.writer.control.signals.retire(TerminalState::Closed);
                        }
                        return Ok(Some(event));
                    }
                }
                None => {
                    // The channel receiver can close before russh's disconnect
                    // callback. Wait for the channel signal before classifying
                    // transport failure; cancellation must not swallow it.
                    let mut state = self.subscribe();
                    state
                        .wait_for(|state| *state != TerminalState::Open)
                        .await
                        .map_err(|_| SshError::Closed)?;
                    self.finished = true;
                    return match self.state() {
                        TerminalState::Failed { message } => {
                            Err(SshError::ConnectionLost { message })
                        }
                        _ => Ok(Some(TerminalEvent::Closed)),
                    };
                }
            }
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
                    *buffered += match &event {
                        TerminalEvent::Data(data) | TerminalEvent::ExtendedData { data, .. } => {
                            data.len() + 64
                        }
                        TerminalEvent::ExitSignal {
                            signal, message, ..
                        } => signal.len() + message.len() + 64,
                        _ => 64,
                    };
                    if *buffered > SETUP_OUTPUT_LIMIT {
                        return Err(SshError::SetupOutputLimit);
                    }
                    pending.push_back(event);
                }
            }
        }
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
