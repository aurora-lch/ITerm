//! UI-owned, bounded bridge to the application-owned Tokio runtime.

use std::sync::Arc;

use async_channel::{Receiver, Sender};
use iterm_core::{
    session::{ConnectOptions, SessionManager},
    ssh::{
        ConnectionHandler, HostKeyDecision, HostKeyPrompt, InteractionFuture, TerminalEvent,
        TerminalOptions, TerminalSize,
    },
};
use tokio::{runtime::Handle, sync::watch};

use crate::connection::ConnectRequest;

pub enum Command {
    Write(Vec<u8>),
    Resize(TerminalSize),
}

#[derive(Clone)]
pub struct HostKeyConfirmation {
    pub key: HostKeyPrompt,
    pub reply: Sender<HostKeyDecision>,
}

struct DesktopHandler(Sender<SessionEvent>);

impl ConnectionHandler for DesktopHandler {
    fn confirm_host_key(&self, key: HostKeyPrompt) -> InteractionFuture<'_, HostKeyDecision> {
        Box::pin(async move {
            let (reply, decision) = async_channel::bounded(1);
            let prompt = HostKeyConfirmation { key, reply };
            if self
                .0
                .send(SessionEvent::ConfirmHostKey(prompt))
                .await
                .is_err()
            {
                return HostKeyDecision::Reject;
            }
            decision.recv().await.unwrap_or(HostKeyDecision::Reject)
        })
    }
}

pub enum SessionEvent {
    ConfirmHostKey(HostKeyConfirmation),
    Ready,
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
    pub fn message(&self) -> &'static str {
        match self {
            Self::Closed => "The session has ended.",
            Self::Full => {
                "Input could not be queued. The session was closed; reconnect to continue."
            }
            Self::TooLarge => "Input exceeds the 1 MiB limit. The session was closed.",
        }
    }
}

pub struct Session {
    commands: Sender<Command>,
    pub events: Receiver<SessionEvent>,
    cancel: watch::Sender<bool>,
}

impl Session {
    pub fn start(runtime: &Handle, request: ConnectRequest, size: TerminalSize) -> Self {
        let (commands, command_rx) = async_channel::bounded(128);
        let (event_tx, events) = async_channel::bounded(64);
        let (cancel, mut cancelled) = watch::channel(false);
        runtime.spawn(async move {
            let manager = SessionManager::new();
            tokio::select! {
                biased;
                _ = cancelled.changed() => {},
                result = run(&manager, request, size, command_rx, &event_tx) => {
                    if let Err(error) = result {
                        tokio::select! {
                            _ = cancelled.changed() => {},
                            _ = event_tx.send(SessionEvent::Failed(error)) => {},
                        }
                    }
                }
            }
            // Also cancels core-owned setup that outlives a dropped connect future.
            manager.shutdown().await;
            if *cancelled.borrow() {
                return;
            }
            tokio::select! {
                _ = cancelled.changed() => {},
                _ = event_tx.send(SessionEvent::Ended) => {},
            }
        });
        Self {
            commands,
            events,
            cancel,
        }
    }

    pub fn send(&self, command: Command) -> Result<(), InputError> {
        if matches!(&command, Command::Write(bytes) if bytes.len() > 1024 * 1024) {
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
        self.cancel.send_replace(true);
    }
}

async fn run(
    manager: &SessionManager,
    request: ConnectRequest,
    size: TerminalSize,
    commands: Receiver<Command>,
    events: &Sender<SessionEvent>,
) -> Result<(), String> {
    let connection = manager
        .connect_with_options(
            request.config,
            request.auth,
            ConnectOptions {
                handler: Some(Arc::new(DesktopHandler(events.clone()))),
                ..Default::default()
            },
        )
        .await
        .map_err(|error| error.to_string())?;
    let terminal = manager
        .open_terminal(
            connection.id(),
            TerminalOptions {
                size,
                ..Default::default()
            },
        )
        .await
        .map_err(|error| error.to_string())?;
    events
        .send(SessionEvent::Ready)
        .await
        .map_err(|_| "Window closed.")?;
    pump(terminal, commands, events).await
}

async fn pump(
    mut terminal: iterm_core::ssh::TerminalSession,
    commands: Receiver<Command>,
    events: &Sender<SessionEvent>,
) -> Result<(), String> {
    let writer = terminal.writer();
    // Drain output while writes wait for SSH flow control, so neither side can
    // deadlock the other. Only this writer loop submits input and resize.
    let read = async {
        while let Some(event) = terminal
            .next_event()
            .await
            .map_err(|error| error.to_string())?
        {
            let closed = matches!(event, TerminalEvent::Closed);
            events
                .send(SessionEvent::Terminal(event))
                .await
                .map_err(|_| "Window closed.")?;
            if closed {
                break;
            }
        }
        Ok(())
    };
    let write = async {
        while let Ok(command) = commands.recv().await {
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
            // Core invalidates writers as soon as CLOSE is received, before
            // its ordered output queue has drained. The reader is authoritative.
            read.await?;
            match result {
                Ok(()) | Err(iterm_core::ssh::SshError::Closed) => Ok(()),
                Err(error) => Err(error.to_string()),
            }
        }
    }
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
        channel: Option<Channel<Msg>>,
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
            channel: Channel<Msg>,
            reply: server::ChannelOpenHandle,
            _: &mut server::Session,
        ) -> Result<(), Self::Error> {
            self.channel = Some(channel);
            reply.accept().await;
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
            if let Ok(server) = server::run_stream(
                config,
                stream,
                EchoServer {
                    observed,
                    channel: None,
                },
            )
            .await
            {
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
            let session = Session::start(&Handle::current(), request, TerminalSize::default());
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
                    assert!(matches!(event, SessionEvent::Failed(_)));
                } else {
                    assert!(matches!(event, SessionEvent::Ready));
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
        let (commands, input) = async_channel::bounded(4);
        let (output, events) = async_channel::bounded(1);
        let pump = tokio::spawn(async move { pump(terminal, input, &output).await });
        timeout(DEADLINE, async {
            commands
                .send(Command::Write(b"exit\r".to_vec()))
                .await
                .unwrap();
            state
                .wait_for(|state| *state == TerminalState::Closed)
                .await
                .unwrap();
            commands
                .send(Command::Resize(TerminalSize::default()))
                .await
                .unwrap();
            while !commands.is_empty() {
                tokio::task::yield_now().await;
            }
            let mut bytes = Vec::new();
            let mut status = None;
            while let Ok(event) = events.recv().await {
                match event {
                    SessionEvent::Terminal(TerminalEvent::Data(data)) => bytes.extend(data),
                    SessionEvent::Terminal(TerminalEvent::ExitStatus(code)) => status = Some(code),
                    _ => {}
                }
            }
            assert!(
                pump.await.unwrap().is_ok(),
                "a closed writer must leave the reader draining"
            );
            assert_eq!(bytes, "ready 界\r\nexit\rtrailing output".as_bytes());
            assert_eq!(status, Some(7));
            drop(connection);
            server.await.unwrap();
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn bridge_preserves_order_resize_and_output_after_exit_status() {
        let (session, mut observed, server) = start().await;
        timeout(DEADLINE, async {
            assert!(matches!(
                session.events.recv().await.unwrap(),
                SessionEvent::Ready
            ));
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
            let mut bytes = Vec::new();
            let mut status = None;
            while let Ok(event) = session.events.recv().await {
                match event {
                    SessionEvent::Terminal(TerminalEvent::Data(data)) => bytes.extend(data),
                    SessionEvent::Terminal(TerminalEvent::ExitStatus(code)) => status = Some(code),
                    SessionEvent::Ended => break,
                    SessionEvent::Failed(error) => panic!("{error}"),
                    _ => {}
                }
            }
            assert_eq!(
                bytes,
                "ready 界\r\none 界twoexit\rtrailing output".as_bytes()
            );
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
            assert!(matches!(
                session.events.recv().await.unwrap(),
                SessionEvent::Ready
            ));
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
