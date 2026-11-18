#[path = "support/auth_server.rs"]
mod support;

use iterm_core::ssh::{
    Authentication, ConnectionHandler, HostKeyDecision, HostKeyPolicy, HostKeyPrompt,
    HostKeyRejection, InteractionFuture, SshConnection, SshError,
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
use tokio::{sync::Notify, time::timeout};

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
            result.unwrap().disconnect().await.unwrap();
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
            HostKeyRejection::UnsupportedKnownHosts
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
    let other = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap();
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
