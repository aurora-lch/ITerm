//! UI-owned, bounded bridge to the application-owned Tokio runtime.

mod input;
mod local;

use input::CommandQueue;

use std::sync::Arc;

use async_channel::{Receiver, Sender};
use iterm_core::{
    session::{ConnectOptions, SessionManager},
    ssh::{
        ConnectionHandler, ConnectionId, HostKeyDecision, HostKeyPrompt, InteractionFuture,
        SshConnection, SshErrorKind, TerminalEvent, TerminalOptions, TerminalSize,
    },
    terminal_input::MAX_USER_INPUT_BYTES,
};
use tokio::{runtime::Handle, task::JoinHandle};

use crate::i18n::tr;
use crate::terminal_output::{OUTPUT_CHUNK_SIZE, SharedTerminal, TerminalOutput};
use crate::{connection::ConnectRequest, files_backend::FilesBackend};

pub enum TerminalTarget {
    Local,
    Ssh(SessionManager, ConnectRequest),
}

pub use iterm_core::terminal_input::TerminalInput as Command;

#[derive(Clone)]
pub struct HostKeyConfirmation {
    pub key: HostKeyPrompt,
    pub reply: Sender<HostKeyDecision>,
}

struct DesktopHandler<E> {
    events: Sender<E>,
    prompt_event: fn(HostKeyConfirmation) -> E,
}

impl<E: Send + 'static> ConnectionHandler for DesktopHandler<E> {
    fn confirm_host_key(&self, key: HostKeyPrompt) -> InteractionFuture<'_, HostKeyDecision> {
        Box::pin(async move {
            let (reply, decision) = async_channel::bounded(1);
            let prompt = HostKeyConfirmation { key, reply };
            if self.events.send((self.prompt_event)(prompt)).await.is_err() {
                return HostKeyDecision::Reject;
            }
            decision.recv().await.unwrap_or(HostKeyDecision::Reject)
        })
    }
}

/// Endpoint identity comes from the user's SSH request and the authenticated
/// manager entry. Keeping its ID here does not prolong a finished transport.
#[derive(Clone)]
pub struct RemoteShell {
    id: ConnectionId,
    host: String,
    port: u16,
    username: String,
}

pub enum SessionEvent {
    ConfirmHostKey(HostKeyConfirmation),
    Ready(Option<RemoteShell>),
    Terminal(TerminalEvent),
    Failed(String),
    Ended,
}

#[derive(Debug, PartialEq, Eq)]
pub enum InputError {
    Closed,
    Full,
    TooLarge,
}

impl InputError {
    pub fn message(&self) -> String {
        match self {
            Self::Closed => tr("session-ended"),
            Self::Full => tr("session-input-full"),
            Self::TooLarge => tr("session-input-too-large"),
        }
    }
}

pub struct Session {
    commands: Arc<CommandQueue>,
    pub events: Receiver<SessionEvent>,
    pub redraws: Receiver<()>,
    task: JoinHandle<()>,
}

impl Session {
    #[cfg(test)]
    pub fn start(
        runtime: &Handle,
        request: ConnectRequest,
        size: TerminalSize,
        model: SharedTerminal,
    ) -> Self {
        Self::start_shared(runtime, SessionManager::new(), request, size, model)
    }

    #[cfg(test)]
    pub fn start_shared(
        runtime: &Handle,
        manager: SessionManager,
        request: ConnectRequest,
        size: TerminalSize,
        model: SharedTerminal,
    ) -> Self {
        Self::open(runtime, TerminalTarget::Ssh(manager, request), size, model)
    }

    pub fn open(
        runtime: &Handle,
        target: TerminalTarget,
        size: TerminalSize,
        model: SharedTerminal,
    ) -> Self {
        let commands = Arc::new(CommandQueue::default());
        let (event_tx, events) = async_channel::bounded(64);
        let (redraw_tx, redraws) = async_channel::bounded(1);
        let output = TerminalOutput::new(model, redraw_tx);
        let input = commands.clone();
        let task = runtime.spawn(async move {
            let result = match target {
                TerminalTarget::Local => local::run(size, input.clone(), &event_tx, output).await,
                TerminalTarget::Ssh(manager, request) => {
                    run(&manager, request, size, input.clone(), &event_tx, output).await
                }
            };
            input.close();
            if let Err(error) = result {
                let _ = event_tx.send(SessionEvent::Failed(error)).await;
            }
            let _ = event_tx.send(SessionEvent::Ended).await;
        });
        Self {
            commands,
            events,
            redraws,
            task,
        }
    }

    pub fn send(&self, command: Command) -> Result<(), InputError> {
        if matches!(&command, Command::Write(bytes) if bytes.len() > MAX_USER_INPUT_BYTES) {
            return Err(InputError::TooLarge);
        }
        self.commands
            .try_send(command)
            .map_err(|error| match error {
                async_channel::TrySendError::Closed(_) => InputError::Closed,
                async_channel::TrySendError::Full(_) => InputError::Full,
            })
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.task.abort();
        self.commands.close();
        self.events.close();
    }
}

pub enum FilesSessionEvent {
    ConfirmHostKey(HostKeyConfirmation),
    Ready(Box<FilesBackend>),
    Failed(String),
}

/// A cancellable SFTP setup. On success the backend owns the transport lease.
pub struct FilesSession {
    pub events: Receiver<FilesSessionEvent>,
    task: JoinHandle<()>,
}

pub enum FilesTarget {
    Connect(ConnectRequest),
    Shell(RemoteShell),
}

impl FilesSession {
    pub fn start(runtime: &Handle, manager: SessionManager, request: ConnectRequest) -> Self {
        Self::open(runtime, manager, FilesTarget::Connect(request))
    }

    pub fn open(runtime: &Handle, manager: SessionManager, target: FilesTarget) -> Self {
        let (sender, events) = async_channel::bounded(2);
        let task = runtime.spawn(async move {
            let result = async {
                let (connection, shell) = match target {
                    FilesTarget::Connect(request) => {
                        connect(
                            &manager,
                            request,
                            &sender,
                            FilesSessionEvent::ConfirmHostKey,
                        )
                        .await?
                    }
                    FilesTarget::Shell(shell) => {
                        let connection = manager
                            .connection(shell.id)
                            .map_err(|err| err.to_string())?;
                        (connection, shell)
                    }
                };
                let backend = FilesBackend::open(
                    shell.host,
                    shell.port,
                    shell.username,
                    connection,
                    &manager,
                )
                .await?;
                #[cfg(test)]
                let backend = {
                    static ROOT: std::sync::LazyLock<tempfile::TempDir> =
                        std::sync::LazyLock::new(|| tempfile::tempdir().unwrap());
                    backend.with_journal_root(ROOT.path())
                };
                Ok::<_, String>(backend)
            }
            .await;
            let event = match result {
                Ok(backend) => FilesSessionEvent::Ready(Box::new(backend)),
                Err(error) => FilesSessionEvent::Failed(error),
            };
            let _ = sender.send(event).await;
        });
        Self { events, task }
    }
}

impl Drop for FilesSession {
    fn drop(&mut self) {
        self.task.abort();
        self.events.close();
    }
}

fn ssh_failure(kind: SshErrorKind, detail: &str) -> String {
    let message = match kind {
        SshErrorKind::Generic => tr("error-connection"),
        SshErrorKind::Timeout => tr("error-timeout"),
        SshErrorKind::HostKeyRejected => {
            format!("{}\n{}", tr("error-host-key"), tr("error-host-key-help"))
        }
        SshErrorKind::AuthenticationRejected => tr("error-authentication"),
    };
    format!("{message}\n{detail}")
}

async fn connect<E: Send + 'static>(
    manager: &SessionManager,
    request: ConnectRequest,
    events: &Sender<E>,
    prompt_event: fn(HostKeyConfirmation) -> E,
) -> Result<(SshConnection, RemoteShell), String> {
    let host = request.config.host.clone();
    let port = request.config.port;
    let username = request.config.username.clone();
    let connection = manager
        .connect_with_options(
            request.config,
            request.auth,
            ConnectOptions {
                handler: Some(Arc::new(DesktopHandler {
                    events: events.clone(),
                    prompt_event,
                })),
                ..Default::default()
            },
        )
        .await
        .map_err(|error| ssh_failure(error.kind(), &error.to_string()))?;
    let shell = RemoteShell {
        id: connection.id(),
        host,
        port,
        username,
    };
    Ok((connection, shell))
}

async fn run(
    manager: &SessionManager,
    request: ConnectRequest,
    size: TerminalSize,
    commands: Arc<CommandQueue>,
    events: &Sender<SessionEvent>,
    output: TerminalOutput,
) -> Result<(), String> {
    let (connection, shell) =
        connect(manager, request, events, SessionEvent::ConfirmHostKey).await?;
    let terminal = manager
        .open_terminal(
            connection.id(),
            TerminalOptions {
                size,
                ..Default::default()
            },
        )
        .await
        .map_err(|error| ssh_failure(error.kind(), &error.to_string()))?;
    events
        .send(SessionEvent::Ready(Some(shell)))
        .await
        .map_err(|_| tr("session-window-closed"))?;
    pump(terminal, commands, events, output).await
}

async fn pump(
    terminal: iterm_core::ssh::TerminalSession,
    commands: Arc<CommandQueue>,
    events: &Sender<SessionEvent>,
    output: TerminalOutput,
) -> Result<(), String> {
    let writer = terminal.writer();
    // Drain output while writes wait for SSH flow control, so neither side can
    // deadlock the other. Only this writer loop submits input and resize.
    let read = pump_output(TerminalReader::Ssh(terminal), &commands, events, output);
    let write = async {
        while let Some(command) = commands.recv().await {
            match command {
                Command::Write(bytes) => writer.write(&bytes).await,
                Command::Resize(size) => writer.resize(size).await,
            }?;
        }
        Ok::<_, iterm_core::ssh::SshError>(())
    };
    tokio::pin!(read);
    tokio::select! {
        result = &mut read => result,
        result = write => {
            // Wake a parser backpressured on replies if this writer has ended.
            // It must still drain queued output after remote CLOSE.
            commands.close();
            // Core invalidates writers as soon as CLOSE is received, before
            // its ordered output queue has drained. The reader is authoritative.
            read.await?;
            match result {
                Ok(()) | Err(iterm_core::ssh::SshError::Closed) => Ok(()),
                Err(error) => Err(ssh_failure(error.kind(), &error.to_string())),
            }
        }
    }
}

enum TerminalReader {
    Ssh(iterm_core::ssh::TerminalSession),
    Local(Receiver<Result<TerminalEvent, String>>),
}

impl TerminalReader {
    async fn next_event(&mut self) -> Result<Option<TerminalEvent>, String> {
        match self {
            Self::Ssh(terminal) => terminal
                .next_event()
                .await
                .map_err(|error| ssh_failure(error.kind(), &error.to_string())),
            Self::Local(packets) => packets.recv().await.map_err(local::failure)?.map(Some),
        }
    }
}

async fn pump_output(
    mut reader: TerminalReader,
    replies: &CommandQueue,
    events: &Sender<SessionEvent>,
    mut output: TerminalOutput,
) -> Result<(), String> {
    let result = async {
        let mut budget = 0;
        let mut packets = 0;
        loop {
            let deadline = output.deadline();
            let event = tokio::select! {
                event = reader.next_event() => event?,
                _ = async {
                    match deadline {
                        Some(deadline) => tokio::time::sleep_until(deadline.into()).await,
                        None => std::future::pending::<()>().await,
                    }
                } => {
                    queue_replies(replies, output.expire(std::time::Instant::now())).await;
                    continue;
                }
            };
            let Some(event) = event else { break };
            match event {
                TerminalEvent::Data(bytes) | TerminalEvent::ExtendedData { data: bytes, .. } => {
                    for chunk in bytes.chunks(OUTPUT_CHUNK_SIZE) {
                        queue_replies(replies, output.feed_chunk(chunk)).await;
                        budget += chunk.len();
                        if budget >= OUTPUT_CHUNK_SIZE {
                            budget = 0;
                            tokio::task::yield_now().await;
                        }
                    }
                }
                event => {
                    let closed = matches!(event, TerminalEvent::Closed);
                    events.try_send(SessionEvent::Terminal(event)).map_err(
                        |error| match error {
                            async_channel::TrySendError::Closed(_) => tr("session-window-closed"),
                            async_channel::TrySendError::Full(_) => {
                                tr("session-lifecycle-overflow")
                            }
                        },
                    )?;
                    if closed {
                        break;
                    }
                }
            }
            // Bound work for tiny/empty packets and non-data events too.
            packets += 1;
            if packets >= 64 {
                packets = 0;
                tokio::task::yield_now().await;
            }
        }
        Ok(())
    }
    .await;
    // Preserve buffered synchronized-frame output even on EOF or failure.
    queue_replies(replies, output.finish()).await;
    result
}

async fn queue_replies(commands: &CommandQueue, mut replies: Vec<Vec<u8>>) {
    if replies.is_empty() {
        return;
    }
    // A packet can contain hundreds of queries. Submit their ordered replies
    // as one write, yielding to the writer if keyboard input fills the queue.
    let bytes = if replies.len() == 1 {
        replies.pop().unwrap()
    } else {
        replies.concat()
    };
    // A closed writer is normal for queries in output queued before CLOSE.
    let _ = commands.send(Command::Write(bytes)).await;
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::connection::ConnectRequest;
    use iterm_core::ssh::{Authentication, HostKeyPolicy, SshConfig};
    use russh::{
        Channel, ChannelId,
        keys::{HashAlg, PrivateKey, ssh_key::Algorithm},
        server::{self, Auth, Msg},
    };
    use std::{sync::Arc, time::Duration};
    use tokio::{net::TcpListener, sync::mpsc, time::timeout};

    const DEADLINE: Duration = Duration::from_secs(10);

    struct EchoServer {
        observed: mpsc::UnboundedSender<Vec<u8>>,
    }

    impl server::Handler for EchoServer {
        type Error = russh::Error;

        async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
            Ok(if user == "tester" && password == "secret" {
                Auth::Accept
            } else {
                Auth::reject()
            })
        }

        async fn channel_open_session(
            &mut self,
            mut channel: Channel<Msg>,
            reply: server::ChannelOpenHandle,
            _: &mut server::Session,
        ) -> Result<(), Self::Error> {
            reply.accept().await;
            // russh also delivers each request to this channel's bounded inbox.
            // Drain it while this handler records requests and produces echoes.
            tokio::spawn(async move { while channel.wait().await.is_some() {} });
            Ok(())
        }

        async fn pty_request(
            &mut self,
            channel: ChannelId,
            _: &str,
            columns: u32,
            rows: u32,
            _: u32,
            _: u32,
            _: &[(russh::Pty, u32)],
            session: &mut server::Session,
        ) -> Result<(), Self::Error> {
            assert_eq!((columns, rows), (80, 24));
            session.channel_success(channel)?;
            Ok(())
        }

        async fn shell_request(
            &mut self,
            channel: ChannelId,
            session: &mut server::Session,
        ) -> Result<(), Self::Error> {
            session.channel_success(channel)?;
            session.data(channel, "ready 界\r\n".as_bytes().to_vec())?;
            Ok(())
        }

        async fn data(
            &mut self,
            channel: ChannelId,
            bytes: &[u8],
            session: &mut server::Session,
        ) -> Result<(), Self::Error> {
            self.observed.send(bytes.to_vec()).unwrap();
            if bytes == b"sync\r" {
                session.data(channel, b"\x1b[?2026hidle\x1b[6n".to_vec())?;
                return Ok(());
            }
            if bytes == b"queries\r" {
                let mut bytes = b"\x1b[6n".repeat(129);
                bytes.extend_from_slice(b"all replies survived");
                session.data(channel, bytes)?;
                return Ok(());
            }
            if bytes == b"statuses\r" {
                for code in 0..128 {
                    session.exit_status_request(channel, code)?;
                }
                session.data(channel, b"after statuses".to_vec())?;
                return Ok(());
            }
            if bytes == b"query\r" {
                session.data(channel, b"\x1b[6n\x1b[18t\x1b[14t\x1b]10;?\x07".to_vec())?;
                return Ok(());
            }
            if bytes.starts_with(b"\x1b") {
                return Ok(());
            }
            if bytes == b"burst\r" {
                for index in 0..4096 {
                    session.data(channel, format!("{index:04}\r\n").into_bytes())?;
                }
                session.extended_data(channel, 1, "tail 界".as_bytes().to_vec())?;
                session.exit_status_request(channel, 7)?;
                session.data(channel, b" after exit".to_vec())?;
                session.eof(channel)?;
                session.close(channel)?;
                return Ok(());
            }
            session.data(channel, bytes.to_vec())?;
            if bytes == b"exit\r" {
                session.exit_status_request(channel, 7)?;
                session.data(channel, b"trailing output".to_vec())?;
                session.eof(channel)?;
                session.close(channel)?;
            }
            Ok(())
        }

        async fn window_change_request(
            &mut self,
            _: ChannelId,
            columns: u32,
            rows: u32,
            _: u32,
            _: u32,
            _: &mut server::Session,
        ) -> Result<(), Self::Error> {
            self.observed
                .send(format!("resize:{columns}x{rows}").into_bytes())
                .unwrap();
            Ok(())
        }
    }

    async fn fixture() -> (
        ConnectRequest,
        mpsc::UnboundedReceiver<Vec<u8>>,
        tokio::task::JoinHandle<()>,
    ) {
        let key = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap();
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let mut config = SshConfig::new(
            "127.0.0.1",
            "tester",
            HostKeyPolicy::Sha256Fingerprint(
                key.public_key().fingerprint(HashAlg::Sha256).to_string(),
            ),
        );
        config.port = listener.local_addr().unwrap().port();
        let (observed, rx) = mpsc::unbounded_channel();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let config = Arc::new(server::Config {
                keys: vec![key],
                auth_rejection_time: Duration::ZERO,
                ..Default::default()
            });
            if let Ok(server) = server::run_stream(config, stream, EchoServer { observed }).await {
                let _ = server.await;
            }
        });
        (
            ConnectRequest {
                config,
                auth: Authentication::Password("secret".into()),
            },
            rx,
            server,
        )
    }

    pub(crate) async fn start() -> (
        Session,
        mpsc::UnboundedReceiver<Vec<u8>>,
        tokio::task::JoinHandle<()>,
    ) {
        let (request, observed, server) = fixture().await;
        (
            Session::start(
                &tokio::runtime::Handle::current(),
                request,
                TerminalSize::default(),
                crate::terminal_output::new_terminal(terminal_alacritty::TerminalSize {
                    columns: 80,
                    rows: 24,
                }),
            ),
            observed,
            server,
        )
    }

    #[tokio::test]
    async fn new_host_waits_for_the_desktop_trust_decision() {
        for decision in [
            HostKeyDecision::Reject,
            HostKeyDecision::AcceptOnce,
            HostKeyDecision::AcceptAndStore,
        ] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("known_hosts");
            let (mut request, _observed, server) = fixture().await;
            let HostKeyPolicy::Sha256Fingerprint(expected) = request.config.host_key else {
                panic!("fixture must pin its server key");
            };
            request.config.host_key = HostKeyPolicy::ConfirmUnknown(path.clone());
            let model = crate::terminal_output::new_terminal(terminal_alacritty::TerminalSize {
                columns: 80,
                rows: 24,
            });
            let session =
                Session::start(&Handle::current(), request, TerminalSize::default(), model);
            timeout(DEADLINE, async {
                let SessionEvent::ConfirmHostKey(prompt) = session.events.recv().await.unwrap()
                else {
                    panic!("expected the server key before authentication");
                };
                assert_eq!(prompt.key.fingerprint, expected);
                assert!(!path.exists());
                prompt.reply.send(decision).await.unwrap();
                let event = session.events.recv().await.unwrap();
                if decision == HostKeyDecision::Reject {
                    let SessionEvent::Failed(message) = event else {
                        panic!("expected a host key rejection");
                    };
                    assert!(message.starts_with(&tr("error-host-key")));
                    assert!(message.contains(&tr("error-host-key-help")));
                    assert!(message.contains(&expected));
                } else {
                    assert!(matches!(event, SessionEvent::Ready(_)));
                }
                assert_eq!(path.exists(), decision == HostKeyDecision::AcceptAndStore);
            })
            .await
            .unwrap();
            drop(session);
            server.abort();
        }
    }

    #[tokio::test]
    async fn rejected_credentials_keep_the_diagnostic_with_the_localized_message() {
        let (mut request, _observed, server) = fixture().await;
        request.auth = Authentication::Password("incorrect".into());
        let model = crate::terminal_output::new_terminal(terminal_alacritty::TerminalSize {
            columns: 80,
            rows: 24,
        });
        let session = Session::start(&Handle::current(), request, TerminalSize::default(), model);
        let event = timeout(DEADLINE, session.events.recv())
            .await
            .unwrap()
            .unwrap();
        let SessionEvent::Failed(message) = event else {
            panic!("expected authentication rejection");
        };
        assert!(message.starts_with(&tr("error-authentication")));
        assert!(message.contains(&iterm_core::ssh::SshError::AuthenticationRejected.to_string()));
        drop(session);
        server.abort();
    }

    #[tokio::test]
    async fn output_is_parsed_without_consuming_ui_redraws() {
        use crate::terminal_output::{SharedTerminal, new_terminal};
        fn screen(model: &SharedTerminal) -> String {
            model
                .lock()
                .content()
                .display_iter
                .filter(|cell| {
                    !cell
                        .flags
                        .contains(terminal_alacritty::Flags::WIDE_CHAR_SPACER)
                })
                .map(|cell| cell.c)
                .collect()
        }
        let (request, _observed, server) = fixture().await;
        let model = new_terminal(terminal_alacritty::TerminalSize {
            columns: 80,
            rows: 24,
        });
        let session = Session::start(
            &Handle::current(),
            request,
            TerminalSize::default(),
            model.clone(),
        );
        timeout(DEADLINE, async {
            assert!(matches!(
                session.events.recv().await.unwrap(),
                SessionEvent::Ready(_)
            ));
            session.send(Command::Write(b"burst\r".to_vec())).unwrap();
            // No GPUI event loop or redraw receiver runs during this transfer.
            loop {
                match session.events.recv().await.unwrap() {
                    SessionEvent::Ended => break,
                    SessionEvent::Failed(error) => panic!("{error}"),
                    SessionEvent::Terminal(
                        TerminalEvent::Data(_) | TerminalEvent::ExtendedData { .. },
                    ) => {
                        panic!("raw output must not enter the UI queue")
                    }
                    _ => {}
                }
            }
            assert_eq!(session.redraws.len(), 1);
            assert!(screen(&model).contains("4095"));
            assert!(screen(&model).contains("tail 界 after exit"));
            assert_eq!(model.lock().history_size(), 4074);
            server.await.unwrap();
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn protocol_replies_and_sync_timeout_work_without_ui_consumption() {
        let (session, mut observed, server) = start().await;
        timeout(DEADLINE, async {
            assert!(matches!(
                session.events.recv().await.unwrap(),
                SessionEvent::Ready(_)
            ));
            session.send(Command::Write(b"query\r".to_vec())).unwrap();
            assert_eq!(observed.recv().await.unwrap(), b"query\r");
            // SSH may group consecutive input writes. Assert the ordered stream.
            let expected = b"\x1b[2;1R\x1b[8;24;80t\x1b[4;480;640t\x1b]10;rgb:eded/f0f0/fafa\x07";
            let mut replies = Vec::new();
            while replies.len() < expected.len() {
                let chunk = timeout(Duration::from_secs(2), observed.recv())
                    .await
                    .unwrap_or_else(|_| {
                        panic!("partial replies: {:?}", String::from_utf8_lossy(&replies))
                    })
                    .unwrap();
                replies.extend(chunk);
            }
            assert_eq!(replies, expected);
            session.send(Command::Write(b"sync\r".to_vec())).unwrap();
            assert_eq!(observed.recv().await.unwrap(), b"sync\r");
            assert_eq!(observed.recv().await.unwrap(), b"\x1b[2;5R");
            assert_eq!(session.redraws.len(), 1);
            drop(session);
            server.await.unwrap();
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn full_input_queue_keeps_the_shell_and_delivers_the_final_resize() {
        let (session, mut observed, server) = start().await;
        timeout(DEADLINE, async {
            assert!(matches!(
                session.events.recv().await.unwrap(),
                SessionEvent::Ready(_)
            ));
            // The current-thread runtime cannot drain the writer until the next await.
            let mut expected = Vec::new();
            for n in 0..128 {
                let byte = b'a' + n % 26;
                expected.push(byte);
                session.send(Command::Write(vec![byte])).unwrap();
            }
            assert_eq!(
                session.send(Command::Write(vec![b'!'])),
                Err(InputError::Full)
            );
            for columns in 81..=200 {
                session
                    .send(Command::Resize(TerminalSize {
                        columns,
                        ..TerminalSize::default()
                    }))
                    .unwrap();
            }
            let mut actual = Vec::new();
            let mut resize_count = 0;
            loop {
                let packet = observed.recv().await.unwrap();
                if packet.starts_with(b"resize:") {
                    assert_eq!(actual, expected);
                    resize_count += 1;
                    if packet == b"resize:200x24" {
                        break;
                    }
                } else {
                    actual.extend(packet);
                }
            }
            assert_eq!(resize_count, 1);
            session
                .send(Command::Write(b"still here".to_vec()))
                .unwrap();
            assert_eq!(observed.recv().await.unwrap(), b"still here");
            drop(session);
            server.await.unwrap();
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn reply_backpressure_preserves_input_order() {
        let commands = CommandQueue::with_capacity(1);
        let input = &commands;
        commands
            .send(Command::Write(b"keyboard".to_vec()))
            .await
            .unwrap();
        timeout(DEADLINE, async {
            tokio::join!(
                queue_replies(&commands, vec![b"one".to_vec(), b"two".to_vec()]),
                async {
                    let Command::Write(first) = input.recv().await.unwrap() else {
                        panic!("expected input")
                    };
                    assert_eq!(first, b"keyboard");
                    let Command::Write(replies) = input.recv().await.unwrap() else {
                        panic!("expected replies")
                    };
                    assert_eq!(replies, b"onetwo");
                },
            );
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn one_packet_with_many_queries_keeps_the_session_alive() {
        let (request, mut observed, server) = fixture().await;
        let model = crate::terminal_output::new_terminal(terminal_alacritty::TerminalSize {
            columns: 80,
            rows: 24,
        });
        let session = Session::start(
            &Handle::current(),
            request,
            TerminalSize::default(),
            model.clone(),
        );
        timeout(DEADLINE, async {
            assert!(matches!(
                session.events.recv().await.unwrap(),
                SessionEvent::Ready(_)
            ));
            session.send(Command::Write(b"queries\r".to_vec())).unwrap();
            assert_eq!(observed.recv().await.unwrap(), b"queries\r");
            let expected = b"\x1b[2;1R".repeat(129);
            let mut actual = Vec::new();
            while actual.len() < expected.len() {
                actual.extend(
                    observed
                        .recv()
                        .await
                        .expect("session closed before query replies"),
                );
            }
            assert_eq!(actual, expected);
            let text: String = model
                .lock()
                .content()
                .display_iter
                .map(|cell| cell.c)
                .collect();
            assert!(text.contains("all replies survived"));
            drop(session);
            server.await.unwrap();
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn lifecycle_overflow_closes_transport_before_ui_resumes() {
        let (session, mut observed, server) = start().await;
        timeout(Duration::from_secs(2), async {
            assert!(matches!(
                session.events.recv().await.unwrap(),
                SessionEvent::Ready(_)
            ));
            session
                .send(Command::Write(b"statuses\r".to_vec()))
                .unwrap();
            assert_eq!(observed.recv().await.unwrap(), b"statuses\r");
            // A peer flooding non-coalescible events must fail explicitly,
            // rather than park the parser and keep its transport alive.
            server.await.unwrap();
            let mut failed = false;
            while let Ok(event) = session.events.recv().await {
                match event {
                    SessionEvent::Failed(error) => {
                        assert!(error.contains("lifecycle"));
                        failed = true;
                    }
                    SessionEvent::Ended => break,
                    _ => {}
                }
            }
            assert!(failed);
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn closed_writer_does_not_discard_queued_terminal_events() {
        use iterm_core::ssh::{SshConnection, TerminalState};
        let (request, _observed, server) = fixture().await;
        let connection = SshConnection::connect(request.config, request.auth)
            .await
            .unwrap();
        let terminal = connection
            .open_terminal(TerminalOptions::default())
            .await
            .unwrap();
        let mut state = terminal.subscribe();
        let commands = Arc::new(CommandQueue::with_capacity(4));
        let input = commands.clone();
        let (output, events) = async_channel::bounded(64);
        let model = crate::terminal_output::new_terminal(terminal_alacritty::TerminalSize {
            columns: 80,
            rows: 24,
        });
        let inspect = model.clone();
        let (redraws, _) = async_channel::bounded(1);
        let pump = tokio::spawn(async move {
            let result = pump(
                terminal,
                input.clone(),
                &output,
                TerminalOutput::new(model, redraws),
            )
            .await;
            input.close();
            result
        });
        timeout(DEADLINE, async {
            commands
                .send(Command::Write(b"exit\r".to_vec()))
                .await
                .unwrap();
            state
                .wait_for(|state| *state == TerminalState::Closed)
                .await
                .unwrap();
            // A writer that already saw CLOSE may have closed its receiver.
            let _ = commands
                .send(Command::Resize(TerminalSize::default()))
                .await;
            while !commands.is_empty() {
                tokio::task::yield_now().await;
            }
            let mut status = None;
            while let Ok(event) = events.recv().await {
                if let SessionEvent::Terminal(TerminalEvent::ExitStatus(code)) = event {
                    status = Some(code);
                }
            }
            assert!(
                pump.await.unwrap().is_ok(),
                "a closed writer must leave the reader draining"
            );
            let text: String = inspect
                .lock()
                .content()
                .display_iter
                .map(|cell| cell.c)
                .collect();
            assert!(text.contains("ready 界"));
            assert!(text.contains("trailing output"));
            assert_eq!(status, Some(7));
            drop(connection);
            server.await.unwrap();
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn bridge_preserves_order_resize_and_output_after_exit_status() {
        let (request, mut observed, server) = fixture().await;
        let model = crate::terminal_output::new_terminal(terminal_alacritty::TerminalSize {
            columns: 80,
            rows: 24,
        });
        let session = Session::start(
            &Handle::current(),
            request,
            TerminalSize::default(),
            model.clone(),
        );
        timeout(DEADLINE, async {
            let SessionEvent::Ready(_) = session.events.recv().await.unwrap() else {
                panic!("expected an authenticated connection")
            };
            session
                .send(Command::Write("one 界".as_bytes().to_vec()))
                .unwrap();
            session.send(Command::Write(b"two".to_vec())).unwrap();
            session
                .send(Command::Resize(TerminalSize {
                    columns: 100,
                    rows: 30,
                    ..Default::default()
                }))
                .unwrap();
            session.send(Command::Write(b"exit\r".to_vec())).unwrap();
            assert_eq!(observed.recv().await.unwrap(), "one 界".as_bytes());
            assert_eq!(observed.recv().await.unwrap(), b"two");
            assert_eq!(observed.recv().await.unwrap(), b"resize:100x30");
            assert_eq!(observed.recv().await.unwrap(), b"exit\r");
            let mut status = None;
            while let Ok(event) = session.events.recv().await {
                match event {
                    SessionEvent::Terminal(TerminalEvent::ExitStatus(code)) => status = Some(code),
                    SessionEvent::Ended => break,
                    SessionEvent::Failed(error) => panic!("{error}"),
                    _ => {}
                }
            }
            let text: String = model
                .lock()
                .content()
                .display_iter
                .map(|cell| cell.c)
                .collect();
            assert!(text.contains("ready 界"));
            assert!(text.contains("trailing output"));
            assert_eq!(status, Some(7));
            server.await.unwrap();
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn dropping_session_closes_live_transport() {
        let (session, _, server) = start().await;
        timeout(DEADLINE, async {
            let SessionEvent::Ready(_) = session.events.recv().await.unwrap() else {
                panic!("expected an authenticated connection")
            };
            drop(session);
            server.await.unwrap();
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn dropping_session_cancels_a_pending_handshake() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let mut config = SshConfig::new(
            "127.0.0.1",
            "tester",
            HostKeyPolicy::KnownHosts("/unused".into()),
        );
        config.port = listener.local_addr().unwrap().port();
        let session = Session::start(
            &tokio::runtime::Handle::current(),
            ConnectRequest {
                config,
                auth: Authentication::Password("secret".into()),
            },
            TerminalSize::default(),
            crate::terminal_output::new_terminal(terminal_alacritty::TerminalSize {
                columns: 80,
                rows: 24,
            }),
        );
        timeout(DEADLINE, async {
            let (mut stream, _) = listener.accept().await.unwrap();
            drop(session);
            use tokio::io::AsyncReadExt;
            let mut bytes = Vec::new();
            stream.read_to_end(&mut bytes).await.unwrap();
        })
        .await
        .unwrap();
    }
}
