use std::{path::PathBuf, sync::Arc, time::Duration};

use iterm_core::ssh::{
    Authentication, HostKeyPolicy, SshConfig, SshError, SshSession, TerminalEvent, TerminalOptions,
    TerminalSize,
};
use russh::{
    Channel, ChannelId, Pty, Sig,
    keys::{HashAlg, PrivateKey, ssh_key::Algorithm},
    server::{self, Auth, ChannelOpenHandle, Msg, Session, VerifiedPublicKey},
};
use tokio::{net::TcpListener, sync::mpsc, task::JoinHandle, time::timeout};

const DEADLINE: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Default)]
enum Behavior {
    #[default]
    Echo,
    RejectPty,
    RejectShell,
    SilentShell,
    Exit,
    Signal,
    FloodSetup,
    Backpressure,
}

#[derive(Debug, PartialEq, Eq)]
enum Observed {
    Password(String, String),
    PublicKey(String),
    Pty(String, u32, u32, u32, u32),
    Resize(u32, u32, u32, u32),
    Command(String),
    Eof,
    Disconnected,
}

struct TestServer {
    port: u16,
    key: PrivateKey,
    events: mpsc::UnboundedReceiver<Observed>,
    task: JoinHandle<()>,
    transport: Arc<std::sync::Mutex<Option<std::net::TcpStream>>>,
}

impl TestServer {
    async fn start(behavior: Behavior) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let key = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap();
        let config = Arc::new(server::Config {
            keys: vec![key.clone()],
            auth_rejection_time: Duration::ZERO,
            auth_rejection_time_initial: Some(Duration::ZERO),
            window_size: if matches!(behavior, Behavior::Backpressure) {
                0
            } else {
                2_097_152
            },
            ..Default::default()
        });
        let (tx, events) = mpsc::unbounded_channel();
        let handler = TestHandler {
            behavior,
            events: tx.clone(),
            client_key: key.public_key().clone(),
            channel: None,
        };
        let transport = Arc::new(std::sync::Mutex::new(None));
        let server_transport = transport.clone();
        let task = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let socket = stream.into_std().unwrap();
            *server_transport.lock().unwrap() = Some(socket.try_clone().unwrap());
            let stream = tokio::net::TcpStream::from_std(socket).unwrap();
            if let Ok(running) = server::run_stream(config, stream, handler).await {
                let _ = running.await;
            }
            let _ = tx.send(Observed::Disconnected);
        });
        Self {
            port,
            key,
            events,
            task,
            transport,
        }
    }

    fn config(&self) -> SshConfig {
        let mut config = SshConfig::new(
            "127.0.0.1",
            "tester",
            HostKeyPolicy::Sha256Fingerprint(
                self.key
                    .public_key()
                    .fingerprint(HashAlg::Sha256)
                    .to_string(),
            ),
        );
        config.port = self.port;
        config.connect_timeout = DEADLINE;
        config
    }

    async fn connect(&self) -> SshSession {
        SshSession::connect(self.config(), password(), TerminalOptions::default())
            .await
            .unwrap()
    }

    async fn observed(&mut self) -> Observed {
        timeout(DEADLINE, self.events.recv())
            .await
            .unwrap()
            .unwrap()
    }

    async fn wait_disconnected(&mut self) {
        timeout(DEADLINE, async {
            while self.events.recv().await.unwrap() != Observed::Disconnected {}
        })
        .await
        .unwrap();
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        if let Some(socket) = self.transport.lock().unwrap().take() {
            let _ = socket.shutdown(std::net::Shutdown::Both);
        }
        self.task.abort();
    }
}

struct TestHandler {
    behavior: Behavior,
    events: mpsc::UnboundedSender<Observed>,
    client_key: russh::keys::PublicKey,
    channel: Option<Channel<Msg>>,
}

impl server::Handler for TestHandler {
    type Error = russh::Error;

    async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
        self.events
            .send(Observed::Password(user.into(), password.into()))
            .unwrap();
        Ok(if user == "tester" && password == "secret" {
            Auth::Accept
        } else {
            Auth::reject()
        })
    }

    async fn auth_publickey(
        &mut self,
        user: &str,
        key: VerifiedPublicKey<'_>,
    ) -> Result<Auth, Self::Error> {
        self.events.send(Observed::PublicKey(user.into())).unwrap();
        Ok(if user == "tester" && key.public_key == &self.client_key {
            Auth::Accept
        } else {
            Auth::reject()
        })
    }

    async fn channel_open_session(
        &mut self,
        channel: Channel<Msg>,
        reply: ChannelOpenHandle,
        _: &mut Session,
    ) -> Result<(), Self::Error> {
        self.channel = Some(channel);
        reply.accept().await;
        Ok(())
    }

    async fn pty_request(
        &mut self,
        channel: ChannelId,
        term: &str,
        cols: u32,
        rows: u32,
        width: u32,
        height: u32,
        _: &[(Pty, u32)],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.events
            .send(Observed::Pty(term.into(), cols, rows, width, height))
            .unwrap();
        if matches!(self.behavior, Behavior::RejectPty) {
            session.channel_failure(channel)?;
        } else if matches!(self.behavior, Behavior::FloodSetup) {
            // Deliberately never acknowledge setup while sending > 1 MiB.
            for _ in 0..40 {
                session.data(channel, vec![b'x'; 32768])?;
            }
        } else {
            // Output before acknowledgement must not disappear during setup.
            session.data(channel, b"early\xff".to_vec())?;
            session.channel_success(channel)?;
        }
        Ok(())
    }

    async fn exec_request(
        &mut self,
        channel: ChannelId,
        command: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.events
            .send(Observed::Command(String::from_utf8_lossy(command).into()))
            .unwrap();
        if matches!(self.behavior, Behavior::RejectShell) {
            session.channel_failure(channel)
        } else {
            session.channel_success(channel)
        }
    }

    async fn shell_request(
        &mut self,
        channel: ChannelId,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        match self.behavior {
            Behavior::RejectShell => session.channel_failure(channel)?,
            Behavior::SilentShell => {}
            Behavior::Exit => {
                session.channel_success(channel)?;
                session.exit_status_request(channel, 23)?;
                session.data(channel, b"trailing\xfe".to_vec())?;
                session.eof(channel)?;
                session.close(channel)?;
            }
            Behavior::Signal => {
                session.channel_success(channel)?;
                session.exit_signal_request(channel, Sig::TERM, false, "terminated", "en")?;
                session.eof(channel)?;
                session.close(channel)?;
            }
            _ => session.channel_success(channel)?,
        }
        Ok(())
    }

    async fn data(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        session.data(channel, data.to_vec())?;
        session.extended_data(channel, 1, b"stderr\xff".to_vec())?;
        Ok(())
    }

    async fn window_change_request(
        &mut self,
        _: ChannelId,
        cols: u32,
        rows: u32,
        width: u32,
        height: u32,
        _: &mut Session,
    ) -> Result<(), Self::Error> {
        self.events
            .send(Observed::Resize(cols, rows, width, height))
            .unwrap();
        Ok(())
    }

    async fn channel_eof(
        &mut self,
        channel: ChannelId,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.events.send(Observed::Eof).unwrap();
        session.data(channel, b"after eof".to_vec())?;
        session.exit_status_request(channel, 0)?;
        session.eof(channel)?;
        session.close(channel)?;
        Ok(())
    }
}

fn password() -> Authentication {
    Authentication::Password("secret".into())
}

async fn next(session: &mut SshSession) -> TerminalEvent {
    timeout(DEADLINE, session.next_event())
        .await
        .unwrap()
        .unwrap()
        .unwrap()
}

#[tokio::test]
async fn password_pty_bytes_and_concurrent_input_resize() {
    let mut server = TestServer::start(Behavior::Echo).await;
    let options = TerminalOptions {
        term: "screen-256color".into(),
        size: TerminalSize {
            columns: 132,
            rows: 43,
            pixel_width: 1200,
            pixel_height: 800,
        },
        ..Default::default()
    };
    let mut session = SshSession::connect(server.config(), password(), options)
        .await
        .unwrap();
    assert_eq!(
        server.observed().await,
        Observed::Password("tester".into(), "secret".into())
    );
    assert_eq!(
        server.observed().await,
        Observed::Pty("screen-256color".into(), 132, 43, 1200, 800)
    );
    assert_eq!(
        next(&mut session).await,
        TerminalEvent::Data(b"early\xff".to_vec())
    );
    assert!(
        timeout(Duration::from_millis(10), session.next_event())
            .await
            .is_err()
    );
    let writer = session.writer();
    assert!(matches!(
        writer
            .resize(TerminalSize {
                columns: 0,
                ..Default::default()
            })
            .await,
        Err(SshError::InvalidConfig(_))
    ));
    let (event, ()) = tokio::join!(next(&mut session), async {
        writer
            .resize(TerminalSize {
                columns: 90,
                rows: 31,
                pixel_width: 900,
                pixel_height: 620,
            })
            .await
            .unwrap();
        writer.write(b"\x1b[31mhello\x00\xff").await.unwrap();
    });
    assert_eq!(
        event,
        TerminalEvent::Data(b"\x1b[31mhello\x00\xff".to_vec())
    );
    assert_eq!(server.observed().await, Observed::Resize(90, 31, 900, 620));
    assert_eq!(
        next(&mut session).await,
        TerminalEvent::ExtendedData {
            code: 1,
            data: b"stderr\xff".to_vec()
        }
    );
    session.disconnect().await.unwrap();
    assert!(matches!(writer.write(b"late").await, Err(SshError::Closed)));
    server.wait_disconnected().await;
}

#[tokio::test]
async fn exit_status_does_not_discard_trailing_output() {
    let server = TestServer::start(Behavior::Exit).await;
    let mut session = server.connect().await;
    assert_eq!(
        next(&mut session).await,
        TerminalEvent::Data(b"early\xff".to_vec())
    );
    assert_eq!(next(&mut session).await, TerminalEvent::ExitStatus(23));
    assert_eq!(
        next(&mut session).await,
        TerminalEvent::Data(b"trailing\xfe".to_vec())
    );
    assert_eq!(next(&mut session).await, TerminalEvent::Eof);
    assert_eq!(next(&mut session).await, TerminalEvent::Closed);
    assert_eq!(session.next_event().await.unwrap(), None);
}

#[tokio::test]
async fn exit_signal_is_reported() {
    let server = TestServer::start(Behavior::Signal).await;
    let mut session = server.connect().await;
    assert_eq!(
        next(&mut session).await,
        TerminalEvent::Data(b"early\xff".to_vec())
    );
    assert_eq!(
        next(&mut session).await,
        TerminalEvent::ExitSignal {
            signal: "TERM".into(),
            core_dumped: false,
            message: "terminated".into()
        }
    );
}

#[tokio::test]
async fn eof_keeps_reading_until_remote_close() {
    let mut server = TestServer::start(Behavior::Echo).await;
    let mut session = server.connect().await;
    let writer = session.writer();
    assert_eq!(
        next(&mut session).await,
        TerminalEvent::Data(b"early\xff".to_vec())
    );
    writer.send_eof().await.unwrap();
    writer.send_eof().await.unwrap();
    assert!(matches!(writer.write(b"late").await, Err(SshError::Closed)));
    assert_eq!(
        next(&mut session).await,
        TerminalEvent::Data(b"after eof".to_vec())
    );
    assert_eq!(next(&mut session).await, TerminalEvent::ExitStatus(0));
    assert_eq!(next(&mut session).await, TerminalEvent::Eof);
    assert_eq!(next(&mut session).await, TerminalEvent::Closed);
    assert_eq!(
        server.observed().await,
        Observed::Password("tester".into(), "secret".into())
    );
    assert!(matches!(server.observed().await, Observed::Pty(..)));
    assert_eq!(server.observed().await, Observed::Eof);
}

#[tokio::test]
async fn unknown_or_changed_host_keys_are_rejected_before_authentication() {
    for known_hosts in [false, true] {
        let mut server = TestServer::start(Behavior::Echo).await;
        let mut config = server.config();
        let other = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap();
        let file = tempfile::NamedTempFile::new().unwrap();
        config.host_key = if known_hosts {
            std::fs::write(
                file.path(),
                format!(
                    "[127.0.0.1]:{} {}\n",
                    server.port,
                    other.public_key().to_openssh().unwrap()
                ),
            )
            .unwrap();
            HostKeyPolicy::KnownHosts(file.path().into())
        } else {
            HostKeyPolicy::Sha256Fingerprint(
                other.public_key().fingerprint(HashAlg::Sha256).to_string(),
            )
        };
        let result = SshSession::connect(config, password(), TerminalOptions::default()).await;
        assert!(
            matches!(result, Err(SshError::HostKeyRejected { .. })),
            "unexpected result: {result:?}"
        );
        assert_eq!(server.observed().await, Observed::Disconnected);
    }
}

#[tokio::test]
async fn known_hosts_accepts_only_recorded_host_and_port() {
    for recorded in [true, false] {
        let mut server = TestServer::start(Behavior::Echo).await;
        let file = tempfile::NamedTempFile::new().unwrap();
        if recorded {
            std::fs::write(
                file.path(),
                format!(
                    "[127.0.0.1]:{} {}\n",
                    server.port,
                    server.key.public_key().to_openssh().unwrap()
                ),
            )
            .unwrap();
        }
        let mut config = server.config();
        config.host_key = HostKeyPolicy::KnownHosts(file.path().into());
        let result = SshSession::connect(config, password(), TerminalOptions::default()).await;
        if recorded {
            result.unwrap().disconnect().await.unwrap();
        } else {
            assert!(matches!(result, Err(SshError::HostKeyRejected { .. })));
            assert_eq!(server.observed().await, Observed::Disconnected);
        }
    }
}

#[tokio::test]
async fn private_key_files_support_passphrases() {
    for encrypted in [false, true] {
        let mut server = TestServer::start(Behavior::Echo).await;
        let file = tempfile::NamedTempFile::new().unwrap();
        let key = if encrypted {
            server.key.encrypt(&mut rand::rng(), "key-secret").unwrap()
        } else {
            server.key.clone()
        };
        std::fs::write(
            file.path(),
            key.to_openssh(russh::keys::ssh_key::LineEnding::LF)
                .unwrap()
                .as_bytes(),
        )
        .unwrap();
        let auth = Authentication::PrivateKey {
            path: file.path().into(),
            passphrase: encrypted.then(|| "key-secret".into()),
        };
        let session = SshSession::connect(server.config(), auth, TerminalOptions::default())
            .await
            .unwrap();
        assert_eq!(
            server.observed().await,
            Observed::PublicKey("tester".into())
        );
        session.disconnect().await.unwrap();
    }
}

#[tokio::test]
async fn rejected_authentication_and_setup_return_errors_and_disconnect() {
    for behavior in [
        Behavior::Echo,
        Behavior::RejectPty,
        Behavior::RejectShell,
        Behavior::SilentShell,
        Behavior::FloodSetup,
    ] {
        let mut server = TestServer::start(behavior).await;
        let mut config = server.config();
        if matches!(behavior, Behavior::SilentShell) {
            config.connect_timeout = Duration::from_millis(500);
        }
        let auth = if matches!(behavior, Behavior::Echo) {
            Authentication::Password("wrong".into())
        } else {
            password()
        };
        let result = SshSession::connect(config, auth, TerminalOptions::default()).await;
        let matches = match behavior {
            Behavior::Echo => matches!(result, Err(SshError::AuthenticationRejected)),
            Behavior::SilentShell => matches!(result, Err(SshError::Timeout)),
            Behavior::FloodSetup => matches!(result, Err(SshError::SetupOutputLimit)),
            _ => matches!(result, Err(SshError::RequestRejected(_))),
        };
        assert!(matches, "unexpected result: {result:?}");
        server.wait_disconnected().await;
    }
}

#[tokio::test]
async fn dropping_session_invalidates_writers_and_disconnects() {
    let mut server = TestServer::start(Behavior::Echo).await;
    let session = server.connect().await;
    let writer = session.writer();
    std::thread::spawn(move || drop(session)).join().unwrap();
    assert!(matches!(
        writer.resize(TerminalSize::default()).await,
        Err(SshError::Closed)
    ));
    server.wait_disconnected().await;
}

#[tokio::test]
async fn unexpected_transport_loss_is_observable() {
    let server = TestServer::start(Behavior::Echo).await;
    let mut session = server.connect().await;
    assert_eq!(
        next(&mut session).await,
        TerminalEvent::Data(b"early\xff".to_vec())
    );
    // Stop the real SSH transport without sending channel close.
    server
        .transport
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .shutdown(std::net::Shutdown::Both)
        .unwrap();
    let result = timeout(DEADLINE, session.next_event()).await.unwrap();
    assert!(result.is_err(), "unexpected result: {result:?}");
    assert_eq!(session.next_event().await.unwrap(), None);
    assert!(matches!(
        session.writer().write(b"late").await,
        Err(SshError::Closed)
    ));
}

#[tokio::test]
async fn handshake_timeout_and_cancel_release_the_tcp_connection() {
    use tokio::io::AsyncReadExt;

    for cancel in [false, true] {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let mut config = SshConfig::new(
            "127.0.0.1",
            "tester",
            HostKeyPolicy::Sha256Fingerprint(
                "SHA256:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".into(),
            ),
        );
        config.port = listener.local_addr().unwrap().port();
        config.connect_timeout = Duration::from_millis(100);
        let connection = tokio::spawn(SshSession::connect(
            config,
            password(),
            TerminalOptions::default(),
        ));
        let (mut peer, _) = timeout(DEADLINE, listener.accept()).await.unwrap().unwrap();
        // The peer never sends an SSH greeting.
        if cancel {
            connection.abort();
            assert!(connection.await.unwrap_err().is_cancelled());
        } else {
            let error = connection.await.unwrap().unwrap_err();
            assert!(matches!(error, SshError::Timeout));
            assert_eq!(error.kind(), iterm_core::ssh::SshErrorKind::Timeout);
        }
        timeout(DEADLINE, peer.read_to_end(&mut Vec::new()))
            .await
            .unwrap()
            .unwrap();
    }
}

#[tokio::test]
async fn private_key_loading_errors_disconnect_without_authenticating() {
    for missing in [false, true] {
        let mut server = TestServer::start(Behavior::Echo).await;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("key");
        if !missing {
            let key = server.key.encrypt(&mut rand::rng(), "key-secret").unwrap();
            std::fs::write(
                &path,
                key.to_openssh(russh::keys::ssh_key::LineEnding::LF)
                    .unwrap()
                    .as_bytes(),
            )
            .unwrap();
        }
        let auth = Authentication::PrivateKey {
            path,
            passphrase: Some("wrong".into()),
        };
        assert!(matches!(
            SshSession::connect(server.config(), auth, TerminalOptions::default()).await,
            Err(SshError::Key(_))
        ));
        assert_eq!(server.observed().await, Observed::Disconnected);
    }
}

#[tokio::test]
async fn invalid_configuration_is_rejected_before_connecting() {
    let good = || {
        SshConfig::new(
            "127.0.0.1",
            "tester",
            HostKeyPolicy::Sha256Fingerprint(
                "SHA256:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".into(),
            ),
        )
    };
    for field in [
        "host",
        "user",
        "port",
        "timeout",
        "fingerprint",
        "term",
        "columns",
        "rows",
    ] {
        let mut config = good();
        let mut options = TerminalOptions::default();
        match field {
            "host" => config.host.clear(),
            "user" => config.username.clear(),
            "port" => config.port = 0,
            "timeout" => config.connect_timeout = Duration::ZERO,
            "fingerprint" => config.host_key = HostKeyPolicy::Sha256Fingerprint("invalid".into()),
            "term" => options.term.clear(),
            "columns" => options.size.columns = 0,
            "rows" => options.size.rows = 0,
            _ => unreachable!(),
        }
        assert!(
            matches!(
                SshSession::connect(config, password(), options).await,
                Err(SshError::InvalidConfig(_))
            ),
            "field: {field}"
        );
    }
}

#[test]
fn authentication_debugging_redacts_passwords_and_passphrases() {
    assert!(!format!("{:?}", password()).contains("secret"));
    let key = Authentication::PrivateKey {
        path: PathBuf::from("test-key"),
        passphrase: Some("private-secret".into()),
    };
    assert!(!format!("{key:?}").contains("private-secret"));
}

#[tokio::test]
async fn revoked_known_hosts_keys_never_receive_credentials() {
    let mut server = TestServer::start(Behavior::Echo).await;
    let file = tempfile::NamedTempFile::new().unwrap();
    let key = server.key.public_key().to_openssh().unwrap();
    std::fs::write(
        file.path(),
        format!("[127.0.0.1]:{} {key}\n@revoked * {key}\n", server.port),
    )
    .unwrap();
    let mut config = server.config();
    config.host_key = HostKeyPolicy::KnownHosts(file.path().into());
    let result = SshSession::connect(config, password(), TerminalOptions::default()).await;
    assert!(
        matches!(result, Err(SshError::HostKeyRejected { .. })),
        "unexpected result: {result:?}"
    );
    assert_eq!(server.observed().await, Observed::Disconnected);
}

#[tokio::test]
async fn shutdown_cancels_window_blocked_and_queued_writers() {
    for shutdown in ["disconnect", "drop", "transport"] {
        let server = TestServer::start(Behavior::Backpressure).await;
        let session = server.connect().await;
        let writer = session.writer();
        let mut blocked = Box::pin(writer.write(b"blocked"));
        let mut queued = Box::pin(writer.write(b"queued"));
        let mut eof = Box::pin(writer.send_eof());
        let short = Duration::from_millis(20);
        assert!(timeout(short, blocked.as_mut()).await.is_err());
        assert!(timeout(short, queued.as_mut()).await.is_err());
        assert!(timeout(short, eof.as_mut()).await.is_err());
        match shutdown {
            "disconnect" => session.disconnect().await.unwrap(),
            "drop" => drop(session),
            "transport" => {
                server
                    .transport
                    .lock()
                    .unwrap()
                    .as_ref()
                    .unwrap()
                    .shutdown(std::net::Shutdown::Both)
                    .unwrap();
                // Keep the session alive: transport loss alone must cancel input.
                assert!(matches!(
                    timeout(DEADLINE, blocked.as_mut())
                        .await
                        .expect("write stuck after transport loss"),
                    Err(SshError::Closed)
                ));
                drop(session);
                assert!(matches!(
                    timeout(DEADLINE, queued).await.unwrap(),
                    Err(SshError::Closed)
                ));
                assert!(matches!(
                    timeout(DEADLINE, eof).await.unwrap(),
                    Err(SshError::Closed)
                ));
                continue;
            }
            _ => unreachable!(),
        }
        assert!(matches!(
            timeout(DEADLINE, blocked)
                .await
                .expect("write stuck after shutdown"),
            Err(SshError::Closed)
        ));
        assert!(matches!(
            timeout(DEADLINE, queued).await.unwrap(),
            Err(SshError::Closed)
        ));
        assert!(matches!(
            timeout(DEADLINE, eof).await.unwrap(),
            Err(SshError::Closed)
        ));
    }
}

#[tokio::test]
async fn remote_close_invalidates_writers_without_reading_events() {
    let server = TestServer::start(Behavior::Exit).await;
    let mut session = server.connect().await;
    let writer = session.writer();
    timeout(DEADLINE, async {
        loop {
            if matches!(writer.write(b"late").await, Err(SshError::Closed)) {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("remote close did not invalidate writer");
    assert_eq!(
        next(&mut session).await,
        TerminalEvent::Data(b"early\xff".to_vec())
    );
    assert_eq!(next(&mut session).await, TerminalEvent::ExitStatus(23));
    assert_eq!(
        next(&mut session).await,
        TerminalEvent::Data(b"trailing\xfe".to_vec())
    );
    assert_eq!(next(&mut session).await, TerminalEvent::Eof);
    assert_eq!(next(&mut session).await, TerminalEvent::Closed);
}

#[tokio::test]
async fn a_terminal_command_replaces_the_login_shell_and_keeps_its_pty() {
    let mut server = TestServer::start(Behavior::Echo).await;
    let options = TerminalOptions {
        command: Some("exec tmux attach".into()),
        ..Default::default()
    };
    let mut session = SshSession::connect(server.config(), password(), options)
        .await
        .unwrap();
    assert!(matches!(server.observed().await, Observed::Password(..)));
    assert!(matches!(server.observed().await, Observed::Pty(..)));
    assert_eq!(
        server.observed().await,
        Observed::Command("exec tmux attach".into())
    );
    assert_eq!(
        next(&mut session).await,
        TerminalEvent::Data(b"early\xff".to_vec())
    );
    session.writer().write(b"typed").await.unwrap();
    assert_eq!(
        next(&mut session).await,
        TerminalEvent::Data(b"typed".to_vec())
    );
}

#[tokio::test]
async fn a_refused_or_invalid_terminal_command_opens_nothing() {
    let server = TestServer::start(Behavior::RejectShell).await;
    let options = |command: &str| TerminalOptions {
        command: Some(command.into()),
        ..Default::default()
    };
    let refused = SshSession::connect(server.config(), password(), options("tmux")).await;
    assert!(
        matches!(refused, Err(SshError::RequestRejected(_))),
        "unexpected result: {refused:?}"
    );
    for command in ["", "  ", "tmux\0"] {
        let invalid = SshSession::connect(server.config(), password(), options(command)).await;
        assert!(
            matches!(invalid, Err(SshError::InvalidConfig(_))),
            "unexpected result for {command:?}: {invalid:?}"
        );
    }
}
