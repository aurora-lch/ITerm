#[path = "support/sftp_server.rs"]
mod sftp_support;
#[path = "support/auth_server.rs"]
mod support;

use iterm_core::ssh::{
    Authentication, ConnectionHandler, HostKeyDecision, HostKeyPolicy, HostKeyPrompt,
    HostKeyRejection, InteractionFuture, SshConnection, SshError,
};
use iterm_core::{
    session::SessionManager,
    ssh::{ConnectionState, KeepaliveConfig, TerminalOptions},
};
use russh::keys::{HashAlg, PrivateKey, ssh_key::Algorithm};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use support::{DEADLINE, Mode, TestServer};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::Notify,
    task::JoinHandle,
    time::timeout,
};

fn password() -> Authentication {
    Authentication::Password("secret".into())
}

struct Handler {
    decision: HostKeyDecision,
    keys: Mutex<Vec<HostKeyPrompt>>,
    entered: Notify,
    resume: Option<Notify>,
    dropped: Notify,
    calls: AtomicUsize,
}

impl Handler {
    fn new(decision: HostKeyDecision) -> Arc<Self> {
        Arc::new(Self {
            decision,
            keys: Mutex::new(vec![]),
            entered: Notify::new(),
            resume: None,
            dropped: Notify::new(),
            calls: AtomicUsize::new(0),
        })
    }
    fn blocking() -> Arc<Self> {
        Arc::new(Self {
            decision: HostKeyDecision::AcceptAndStore,
            keys: Mutex::new(vec![]),
            entered: Notify::new(),
            resume: Some(Notify::new()),
            dropped: Notify::new(),
            calls: AtomicUsize::new(0),
        })
    }
}

impl ConnectionHandler for Handler {
    fn confirm_host_key(&self, key: HostKeyPrompt) -> InteractionFuture<'_, HostKeyDecision> {
        Box::pin(async move {
            struct Dropped<'a>(&'a Notify);
            impl Drop for Dropped<'_> {
                fn drop(&mut self) {
                    self.0.notify_one();
                }
            }
            let _drop = Dropped(&self.dropped);
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.keys.lock().unwrap().push(key);
            self.entered.notify_one();
            if let Some(resume) = &self.resume {
                resume.notified().await;
            }
            self.decision
        })
    }
}

#[tokio::test]
async fn unknown_host_accept_once_preserves_trust_file_and_reject_never_sends_credentials() {
    for accept in [false, true] {
        let server = TestServer::start(Mode::Password).await;
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("known_hosts");
        let mut config = server.config();
        config.host_key = HostKeyPolicy::ConfirmUnknown(path.clone());
        let handler = Handler::new(if accept {
            HostKeyDecision::AcceptOnce
        } else {
            HostKeyDecision::Reject
        });
        let result = SshConnection::connect_with_handler(config, password(), handler.clone()).await;
        if accept {
            let connection = result.unwrap();
            assert_eq!(
                connection.server_fingerprint(),
                handler.keys.lock().unwrap()[0].fingerprint
            );
            connection.disconnect().await.unwrap();
        } else {
            assert!(matches!(
                result,
                Err(SshError::HostKeyRejected {
                    reason: HostKeyRejection::RejectedByUser,
                    ..
                })
            ));
        }
        server.wait_disconnected(1).await;
        assert_eq!(
            server.credentials.load(Ordering::SeqCst),
            usize::from(accept)
        );
        assert!(!path.exists());
        let keys = handler.keys.lock().unwrap();
        assert_eq!(keys[0].host, "127.0.0.1");
        assert_eq!(
            keys[0].fingerprint,
            server
                .host_key
                .public_key()
                .fingerprint(HashAlg::Sha256)
                .to_string()
        );
        assert_eq!(keys[0].algorithm, "ssh-ed25519");
    }
}

#[tokio::test]
async fn accepted_host_is_persisted_once_and_strict_reconnect_needs_no_confirmation() {
    let server = TestServer::start(Mode::Password).await;
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("known_hosts");
    std::fs::write(&path, "# preserve this comment\n").unwrap();
    let mut config = server.config();
    config.host_key = HostKeyPolicy::ConfirmUnknown(path.clone());
    let handler = Handler::new(HostKeyDecision::AcceptAndStore);
    let (first, second) = tokio::join!(
        SshConnection::connect_with_handler(config.clone(), password(), handler.clone()),
        SshConnection::connect_with_handler(config.clone(), password(), handler.clone()),
    );
    first.unwrap().disconnect().await.unwrap();
    second.unwrap().disconnect().await.unwrap();
    let contents = std::fs::read_to_string(&path).unwrap();
    assert!(contents.starts_with("# preserve this comment\n"));
    assert_eq!(
        contents
            .lines()
            .filter(|line| !line.starts_with('#') && !line.is_empty())
            .count(),
        1
    );
    config.host_key = HostKeyPolicy::KnownHosts(path);
    SshConnection::connect(config, password())
        .await
        .unwrap()
        .disconnect()
        .await
        .unwrap();
    server.wait_disconnected(3).await;
}

#[tokio::test]
async fn changed_keys_and_marker_files_are_never_confirmed_or_overwritten() {
    for marker in [false, true] {
        let server = TestServer::start(Mode::Password).await;
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("known_hosts");
        let config = server.config();
        let key = if marker {
            server.host_key.clone()
        } else {
            PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap()
        };
        let contents = format!(
            "{}[127.0.0.1]:{} {}\n",
            if marker { "@revoked " } else { "" },
            config.port,
            key.public_key().to_openssh().unwrap()
        );
        std::fs::write(&path, &contents).unwrap();
        let mut config = config;
        config.host_key = HostKeyPolicy::ConfirmUnknown(path.clone());
        let handler = Handler::new(HostKeyDecision::AcceptAndStore);
        let result = SshConnection::connect_with_handler(config, password(), handler.clone()).await;
        let expected = if marker {
            HostKeyRejection::Revoked
        } else {
            HostKeyRejection::Changed
        };
        assert!(
            matches!(result, Err(SshError::HostKeyRejected { reason, .. }) if reason == expected)
        );
        server.wait_disconnected(1).await;
        assert_eq!(server.credentials.load(Ordering::SeqCst), 0);
        assert_eq!(handler.calls.load(Ordering::SeqCst), 0);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), contents);
    }
}

#[tokio::test]
async fn trust_file_is_rechecked_after_user_confirmation() {
    let server = TestServer::start(Mode::Password).await;
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("known_hosts");
    let mut config = server.config();
    config.host_key = HostKeyPolicy::ConfirmUnknown(path.clone());
    let handler = Handler::blocking();
    let mut connecting = Box::pin(SshConnection::connect_with_handler(
        config.clone(),
        password(),
        handler.clone(),
    ));
    tokio::select! {
        _ = handler.entered.notified() => {},
        result = &mut connecting => panic!("setup ended before confirmation: {result:?}"),
    }
    let other = PrivateKey::random(
        &mut rand::rng(),
        Algorithm::Ecdsa {
            curve: russh::keys::ssh_key::EcdsaCurve::NistP256,
        },
    )
    .unwrap();
    let contents = format!(
        "[127.0.0.1]:{} {}\n",
        config.port,
        other.public_key().to_openssh().unwrap()
    );
    std::fs::write(&path, &contents).unwrap();
    handler.resume.as_ref().unwrap().notify_one();
    assert!(matches!(
        connecting.await,
        Err(SshError::HostKeyRejected {
            reason: HostKeyRejection::Changed,
            ..
        })
    ));
    server.wait_disconnected(1).await;
    assert_eq!(server.credentials.load(Ordering::SeqCst), 0);
    assert_eq!(std::fs::read_to_string(path).unwrap(), contents);
}

#[tokio::test]
async fn pending_confirmation_is_dropped_on_cancellation_and_setup_timeout() {
    for expires in [false, true] {
        let server = TestServer::start(Mode::Password).await;
        let directory = tempfile::tempdir().unwrap();
        let mut config = server.config();
        config.host_key = HostKeyPolicy::ConfirmUnknown(directory.path().join("known_hosts"));
        if expires {
            config.connect_timeout = Duration::from_millis(150);
        }
        let handler = Handler::blocking();
        let mut connecting = Box::pin(SshConnection::connect_with_handler(
            config,
            password(),
            handler.clone(),
        ));
        tokio::select! {
            _ = handler.entered.notified() => {},
            result = &mut connecting => panic!("setup ended before confirmation: {result:?}"),
        }
        if expires {
            assert!(matches!(connecting.await, Err(SshError::Timeout)));
        } else {
            drop(connecting);
        }
        timeout(DEADLINE, handler.dropped.notified()).await.unwrap();
        server.wait_disconnected(1).await;
        assert_eq!(server.credentials.load(Ordering::SeqCst), 0);
    }
}

#[tokio::test]
async fn missing_confirmation_handler_and_persistence_errors_stop_before_authentication() {
    let server = TestServer::start(Mode::Password).await;
    let directory = tempfile::tempdir().unwrap();
    let mut config = server.config();
    config.host_key = HostKeyPolicy::ConfirmUnknown(directory.path().join("known_hosts"));
    assert!(matches!(
        SshConnection::connect(config.clone(), password()).await,
        Err(SshError::InteractionRequired)
    ));
    server.wait_disconnected(1).await;
    let parent = directory.path().join("regular-file");
    std::fs::write(&parent, "not a directory").unwrap();
    config.host_key = HostKeyPolicy::ConfirmUnknown(parent.join("known_hosts"));
    assert!(
        SshConnection::connect_with_handler(
            config,
            password(),
            Handler::new(HostKeyDecision::AcceptAndStore)
        )
        .await
        .is_err()
    );
    server.wait_disconnected(2).await;
    assert_eq!(server.credentials.load(Ordering::SeqCst), 0);
}

struct Relay {
    port: u16,
    pause: Arc<Notify>,
    paused: Arc<Notify>,
    task: JoinHandle<()>,
}

impl Relay {
    async fn start(port: u16) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let relay_port = listener.local_addr().unwrap().port();
        let pause = Arc::new(Notify::new());
        let paused = Arc::new(Notify::new());
        let task = tokio::spawn({
            let pause = pause.clone();
            let paused = paused.clone();
            async move {
                let (mut client, _) = listener.accept().await.unwrap();
                let mut upstream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
                // Only the first connection can be paused. Later ones, such as a
                // replacement transport, pass straight through.
                struct AbortOnDrop(JoinHandle<()>);
                impl Drop for AbortOnDrop {
                    fn drop(&mut self) {
                        self.0.abort();
                    }
                }
                let _later = AbortOnDrop(tokio::spawn(async move {
                    while let Ok((mut client, _)) = listener.accept().await {
                        tokio::spawn(async move {
                            if let Ok(mut upstream) = TcpStream::connect(("127.0.0.1", port)).await
                            {
                                let _ =
                                    tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
                            }
                        });
                    }
                }));
                tokio::select! {
                    _ = tokio::io::copy_bidirectional(&mut client, &mut upstream) => return,
                    _ = pause.notified() => {},
                }
                paused.notify_one();
                // Keep TCP open while discarding neither side: simulate a route
                // that silently stops delivering packets, rather than EOF.
                std::future::pending::<()>().await;
                drop((client, upstream));
            }
        });
        Self {
            port: relay_port,
            pause,
            paused,
            task,
        }
    }
}

#[tokio::test]
async fn known_host_with_different_algorithm_or_tabs_is_never_first_use() {
    for format in 0..4 {
        let server = TestServer::start(Mode::Password).await;
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("known_hosts");
        let mut config = server.config();
        let algorithm = if format == 0 {
            Algorithm::Ecdsa {
                curve: russh::keys::ssh_key::EcdsaCurve::NistP256,
            }
        } else {
            Algorithm::Ed25519
        };
        let key = PrivateKey::random(&mut rand::rng(), algorithm).unwrap();
        let host = match format {
            2 => format!("[127.0.0.?]:{}", config.port),
            3 => format!("![elsewhere]:{},[127.0.0.1]:{}", config.port, config.port),
            _ => format!("[127.0.0.1]:{}", config.port),
        };
        let contents = format!(
            "{host}{}{}\n",
            if format == 1 { "\t" } else { " " },
            key.public_key().to_openssh().unwrap()
        );
        std::fs::write(&path, &contents).unwrap();
        config.host_key = HostKeyPolicy::ConfirmUnknown(path.clone());
        let handler = Handler::new(HostKeyDecision::AcceptAndStore);
        let result = SshConnection::connect_with_handler(config, password(), handler.clone()).await;
        // Wildcard and negated patterns that still match this host record it.
        assert!(matches!(
            result,
            Err(SshError::HostKeyRejected {
                reason: HostKeyRejection::Changed,
                ..
            })
        ));
        server.wait_disconnected(1).await;
        assert_eq!(handler.calls.load(Ordering::SeqCst), 0);
        assert_eq!(server.credentials.load(Ordering::SeqCst), 0);
        assert_eq!(std::fs::read_to_string(path).unwrap(), contents);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn strict_trust_accepts_tab_records_and_openssh_hashed_hostnames() {
    for hashed in [false, true] {
        let server = TestServer::start(Mode::Password).await;
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("known_hosts");
        let mut config = server.config();
        let key = server.host_key.public_key().to_openssh().unwrap();
        std::fs::write(
            &path,
            format!(
                "[127.0.0.1]:{}{}{}\n",
                config.port,
                if hashed { " " } else { "\t" },
                if hashed { key } else { key.replace(' ', "\t") }
            ),
        )
        .unwrap();
        if hashed {
            assert!(
                std::process::Command::new("ssh-keygen")
                    .args(["-q", "-H", "-f"])
                    .arg(&path)
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status()
                    .unwrap()
                    .success()
            );
        }
        config.host_key = HostKeyPolicy::KnownHosts(path);
        SshConnection::connect(config, password())
            .await
            .unwrap()
            .disconnect()
            .await
            .unwrap();
        server.wait_disconnected(1).await;
        assert_eq!(server.credentials.load(Ordering::SeqCst), 1);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn trust_inspection_never_mixes_marker_and_key_snapshots() {
    use std::io::Write;
    let server = TestServer::start(Mode::Password).await;
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("known_hosts");
    let fifo = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
    let mut config = server.config();
    let replacement = format!(
        "[127.0.0.1]:{} {}\n@revoked [127.0.0.1]:{} {}\n",
        config.port,
        server.host_key.public_key().to_openssh().unwrap(),
        config.port,
        server.host_key.public_key().to_openssh().unwrap()
    );
    let writer = std::thread::spawn({
        let path = path.clone();
        move || {
            std::fs::OpenOptions::new()
                .write(true)
                .open(&path)
                .unwrap()
                .write_all(b"# initial snapshot\n")
                .unwrap();
            std::thread::sleep(Duration::from_millis(25));
            std::fs::OpenOptions::new()
                .write(true)
                .open(path)
                .unwrap()
                .write_all(replacement.as_bytes())
                .unwrap();
        }
    });
    config.host_key = HostKeyPolicy::ConfirmUnknown(path);
    let result = SshConnection::connect_with_handler(
        config,
        password(),
        Handler::new(HostKeyDecision::AcceptOnce),
    )
    .await;
    writer.join().unwrap();
    assert!(matches!(
        result,
        Err(SshError::HostKeyRejected {
            reason: HostKeyRejection::Revoked,
            ..
        })
    ));
    server.wait_disconnected(1).await;
    assert_eq!(server.credentials.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn entries_for_other_hosts_never_block_trust() {
    let server = TestServer::start(Mode::Password).await;
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("known_hosts");
    let mut config = server.config();
    let other = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519)
        .unwrap()
        .public_key()
        .to_openssh()
        .unwrap();
    let ours = server.host_key.public_key().to_openssh().unwrap();
    let port = config.port;
    std::fs::write(
        &path,
        format!(
            "@cert-authority *.corp {other}\n\
             @revoked * {other}\n\
             *.example.com,!db.example.com {other}\n\
             this line is not a known_hosts entry\n\
             [127.0.0.1]:{port} ssh-ed25519 not-base64\n\
             @future-marker [127.0.0.1]:{port} {other}\n\
             [127.0.0.1]:{port} {ours}\n"
        ),
    )
    .unwrap();
    config.host_key = HostKeyPolicy::KnownHosts(path);
    SshConnection::connect(config, password())
        .await
        .unwrap()
        .disconnect()
        .await
        .unwrap();
    server.wait_disconnected(1).await;
}

#[tokio::test]
async fn unreadable_or_negated_entries_for_this_host_fail_closed_or_do_not_apply() {
    for case in 0..2 {
        let server = TestServer::start(Mode::Password).await;
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("known_hosts");
        let mut config = server.config();
        let port = config.port;
        let ours = server.host_key.public_key().to_openssh().unwrap();
        let contents = match case {
            // An entry for this host that cannot be parsed is never first use.
            0 => format!("[127.0.0.1]:{port} ssh-ed25519 not-base64\n"),
            // A matching negation excludes the line: the host is unknown.
            _ => format!("*,![127.0.0.1]:{port} {ours}\n"),
        };
        std::fs::write(&path, &contents).unwrap();
        config.host_key = HostKeyPolicy::ConfirmUnknown(path.clone());
        let handler = Handler::new(HostKeyDecision::Reject);
        let result = SshConnection::connect_with_handler(config, password(), handler.clone()).await;
        let (expected, prompts) = if case == 0 {
            (HostKeyRejection::UnsupportedKnownHosts, 0)
        } else {
            (HostKeyRejection::RejectedByUser, 1)
        };
        assert!(
            matches!(result, Err(SshError::HostKeyRejected { reason, .. }) if reason == expected),
            "case {case}: {result:?}"
        );
        server.wait_disconnected(1).await;
        assert_eq!(handler.calls.load(Ordering::SeqCst), prompts);
        assert_eq!(std::fs::read_to_string(path).unwrap(), contents);
    }
}

#[tokio::test]
async fn keepalive_also_ends_an_already_backpressured_transport_write() {
    let server = TestServer::start_with_window(Mode::Password, 64 * 1024 * 1024).await;
    let mut config = server.config();
    let relay = Relay::start(config.port).await;
    config.port = relay.port;
    config.keepalive = Some(KeepaliveConfig {
        interval: Duration::from_millis(40),
        max_missed: 2,
    });
    let connection = SshConnection::connect(config, password()).await.unwrap();
    let first = connection
        .open_terminal(TerminalOptions::default())
        .await
        .unwrap();
    let sibling = connection
        .open_terminal(TerminalOptions::default())
        .await
        .unwrap();
    relay.pause.notify_one();
    timeout(DEADLINE, relay.paused.notified()).await.unwrap();
    let writer = first.writer();
    let writing = tokio::spawn(async move { writer.write(&vec![7; 32 * 1024 * 1024]).await });
    let mut state = connection.subscribe();
    timeout(
        Duration::from_secs(2),
        state.wait_for(|state| matches!(state, ConnectionState::Failed { .. })),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(timeout(DEADLINE, writing).await.unwrap().unwrap().is_err());
    assert!(matches!(
        sibling.writer().resize(Default::default()).await,
        Err(SshError::Closed)
    ));
    assert_eq!(server.connections.load(Ordering::SeqCst), 1);
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[tokio::test]
async fn invalid_keepalive_settings_fail_before_connecting() {
    let server = TestServer::start(Mode::Password).await;
    for keepalive in [
        KeepaliveConfig {
            interval: Duration::ZERO,
            max_missed: 1,
        },
        KeepaliveConfig {
            interval: Duration::from_secs(1),
            max_missed: 0,
        },
    ] {
        let mut config = server.config();
        config.keepalive = Some(keepalive);
        assert!(matches!(
            SshConnection::connect(config, password()).await,
            Err(SshError::InvalidConfig(_))
        ));
    }
    assert_eq!(server.connections.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn responding_idle_peer_survives_keepalive_and_settings_bound_reuse() {
    let server = TestServer::start(Mode::Password).await;
    let manager = SessionManager::new();
    let first = manager.connect(server.config(), password()).await.unwrap();
    let mut config = server.config();
    config.keepalive = Some(KeepaliveConfig {
        interval: Duration::from_millis(50),
        max_missed: 3,
    });
    let second = manager.connect(config.clone(), password()).await.unwrap();
    let same = manager.connect(config, password()).await.unwrap();
    assert_ne!(first.id(), second.id());
    assert_eq!(second.id(), same.id());
    tokio::time::sleep(Duration::from_millis(350)).await;
    assert_eq!(second.state(), ConnectionState::Connected);
    second
        .open_terminal(TerminalOptions::default())
        .await
        .unwrap()
        .close()
        .await
        .unwrap();
    manager.shutdown().await;
}

#[tokio::test]
async fn keepalive_detects_blackhole_and_invalidates_every_channel_without_reconnect() {
    let server = sftp_support::TestServer::start(sftp_support::Behavior::SilentRead).await;
    let mut config = server.config();
    let relay = Relay::start(config.port).await;
    config.port = relay.port;
    config.keepalive = Some(KeepaliveConfig {
        interval: Duration::from_millis(40),
        max_missed: 2,
    });
    let manager = SessionManager::new();
    let connection = manager.connect(config, password()).await.unwrap();
    let first = manager
        .open_terminal(connection.id(), TerminalOptions::default())
        .await
        .unwrap();
    let second = manager
        .open_terminal(connection.id(), TerminalOptions::default())
        .await
        .unwrap();
    let sftp = manager.open_sftp(connection.id()).await.unwrap();
    let mut reading = Box::pin(sftp.read("/hello.bin"));
    tokio::select! {
        result = &mut reading => panic!("request ended before blackhole: {result:?}"),
        _ = server.read_started.notified() => {},
    }
    relay.pause.notify_one();
    let mut state = connection.subscribe();
    timeout(
        DEADLINE,
        state.wait_for(|state| matches!(state, ConnectionState::Failed { .. })),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(matches!(
        first.writer().write(b"late").await,
        Err(SshError::Closed)
    ));
    assert!(matches!(
        second.writer().write(b"late").await,
        Err(SshError::Closed)
    ));
    assert!(timeout(DEADLINE, reading).await.unwrap().is_err());
    assert_eq!(server.connections.load(Ordering::SeqCst), 1);
    manager.shutdown().await;
}

#[test]
fn keepalive_is_enabled_by_default() {
    let config = iterm_core::ssh::SshConfig::new(
        "example.com",
        "user",
        HostKeyPolicy::Sha256Fingerprint("SHA256:unused".into()),
    );
    assert_eq!(config.keepalive, Some(KeepaliveConfig::default()));
    assert_eq!(
        KeepaliveConfig::default(),
        KeepaliveConfig {
            interval: Duration::from_secs(15),
            max_missed: 3,
        }
    );
}

#[tokio::test]
async fn reuse_replaces_a_half_open_transport_that_no_longer_answers() {
    let server = TestServer::start(Mode::Password).await;
    let mut config = server.config();
    let relay = Relay::start(config.port).await;
    config.port = relay.port;
    // Bound the liveness probe (min of this and 5 s) to keep the test short.
    config.connect_timeout = Duration::from_secs(2);
    let manager = SessionManager::new();
    let stale = manager.connect(config.clone(), password()).await.unwrap();
    relay.pause.notify_one();
    timeout(DEADLINE, relay.paused.notified()).await.unwrap();

    let fresh = timeout(DEADLINE, manager.connect(config.clone(), password()))
        .await
        .expect("reuse waited on a transport that stopped answering")
        .unwrap();
    assert_ne!(fresh.id(), stale.id());
    // The stale transport is left to its keepalive, not closed by reuse.
    assert_eq!(stale.state(), ConnectionState::Connected);
    assert_eq!(server.connections.load(Ordering::SeqCst), 2);

    let again = manager.connect(config, password()).await.unwrap();
    assert_eq!(again.id(), fresh.id());
    again
        .open_terminal(TerminalOptions::default())
        .await
        .unwrap()
        .close()
        .await
        .unwrap();
    manager.shutdown().await;
}
