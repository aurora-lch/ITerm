use std::sync::atomic::Ordering;

use iterm_core::{
    session::SessionManager,
    ssh::{Authentication, HostKeyDecision, HostKeyPolicy, TerminalEvent, TerminalSize},
};
use tokio::{runtime::Handle, time::timeout};

use super::{
    server::{Behavior, DEADLINE, TestServer},
    transfer_tests::{open, request},
};
use crate::{
    session::{Command, FilesSession, FilesSessionEvent, Session, SessionEvent},
    terminal_output::{SharedTerminal, new_terminal},
};

async fn shell(server: &TestServer, manager: &SessionManager) -> (Session, SharedTerminal) {
    let model = new_terminal(terminal_alacritty::TerminalSize {
        columns: 80,
        rows: 24,
    });
    let session = Session::start_shared(
        &Handle::current(),
        manager.clone(),
        request(server),
        TerminalSize::default(),
        model.clone(),
    );
    assert!(matches!(
        session.events.recv().await.unwrap(),
        SessionEvent::Ready(_)
    ));
    (session, model)
}

async fn echo(session: &Session, model: &SharedTerminal, input: &str) -> String {
    session
        .send(Command::Write(input.as_bytes().to_vec()))
        .unwrap();
    loop {
        session.redraws.recv().await.unwrap();
        let text: String = model
            .lock()
            .content()
            .display_iter
            .map(|cell| cell.c)
            .collect();
        if text.contains(input) {
            return text;
        }
    }
}

#[tokio::test]
async fn saved_private_key_opens_sftp_and_terminal_without_a_password_attempt() {
    use crate::saved_connections::SavedConnection;
    use russh::keys::{
        PrivateKey,
        ssh_key::{Algorithm, LineEnding},
    };

    let key = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap();
    let server = TestServer::start_with_user_key(key.public_key().clone()).await;
    let file = tempfile::NamedTempFile::new().unwrap();
    let passphrase = " unlock this key ";
    let encrypted = key.encrypt(&mut rand::rng(), passphrase).unwrap();
    std::fs::write(
        file.path(),
        encrypted.to_openssh(LineEnding::LF).unwrap().as_bytes(),
    )
    .unwrap();
    let config = server.config();
    let HostKeyPolicy::Sha256Fingerprint(pin) = config.host_key else {
        unreachable!()
    };
    let profile = SavedConnection {
        id: uuid::Uuid::new_v4(),
        name: String::new(),
        host: config.host,
        port: config.port,
        username: config.username,
        fingerprint: pin,
        private_key: Some(file.path().to_str().unwrap().into()),
        remember_password: false,
    };
    let request = |passphrase: &str| {
        profile
            .form(passphrase.into())
            .connect_request(None)
            .unwrap()
    };
    timeout(DEADLINE * 4, async {
        let manager = SessionManager::new();
        let wrong = "incorrect passphrase";
        let rejected = FilesSession::start(&Handle::current(), manager.clone(), request(wrong));
        let FilesSessionEvent::Failed(message) = rejected.events.recv().await.unwrap() else {
            panic!("expected the encrypted key to reject an incorrect passphrase");
        };
        assert!(!message.contains(wrong));
        let files = FilesSession::start(&Handle::current(), manager.clone(), request(passphrase));
        let backend = match files.events.recv().await.unwrap() {
            FilesSessionEvent::Ready(backend) => backend,
            FilesSessionEvent::Failed(error) => panic!("{error}"),
            _ => panic!("expected pinned host"),
        };
        assert_eq!(backend.list("/".into()).await.unwrap().0, "/");
        let model = new_terminal(terminal_alacritty::TerminalSize {
            columns: 80,
            rows: 24,
        });
        let shell = Session::start_shared(
            &Handle::current(),
            manager,
            request(passphrase),
            TerminalSize::default(),
            model.clone(),
        );
        assert!(matches!(
            shell.events.recv().await.unwrap(),
            SessionEvent::Ready(_)
        ));
        echo(&shell, &model, "key-login").await;
        assert_eq!(server.connections.load(Ordering::SeqCst), 2);
        assert_eq!(server.password_attempts.load(Ordering::SeqCst), 0);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn files_first_reuses_one_transport_until_the_last_idle_tab_closes() {
    timeout(DEADLINE, async {
        let server = TestServer::start(Behavior::Nested).await;
        let manager = SessionManager::new();
        let files = open(&server, &manager).await;
        assert!(manager.terminals().is_empty());
        let (first, first_model) = shell(&server, &manager).await;
        let (second, second_model) = shell(&server, &manager).await;
        let sibling = open(&server, &manager).await;
        assert_eq!(server.connections.load(Ordering::SeqCst), 1);
        assert_eq!(server.password_attempts.load(Ordering::SeqCst), 1);
        assert_eq!(manager.terminals().len(), 2);
        echo(&first, &first_model, "alpha").await;
        assert!(!echo(&second, &second_model, "beta").await.contains("alpha"));
        assert_eq!(files.list("/".into()).await.unwrap().0, "/");
        assert_eq!(sibling.list("/nested".into()).await.unwrap().0, "/nested");

        first.send(Command::Write(b"exit\r".to_vec())).unwrap();
        let mut exited = false;
        loop {
            match first.events.recv().await.unwrap() {
                SessionEvent::Terminal(TerminalEvent::ExitStatus(0)) => exited = true,
                SessionEvent::Failed(error) => panic!("{error}"),
                SessionEvent::Ended => break,
                _ => {}
            }
        }
        assert!(exited);
        assert_eq!(manager.terminals().len(), 1);
        drop(files);
        echo(&second, &second_model, "alive").await;
        drop(second);
        assert!(sibling.list(".".into()).await.is_ok());
        assert_eq!(server.connections.load(Ordering::SeqCst), 1);
        drop(sibling);
        server.wait_disconnected(1).await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn transport_loss_reaches_every_tab_on_that_connection() {
    timeout(DEADLINE, async {
        let server = TestServer::start(Behavior::Normal).await;
        let unaffected = TestServer::start(Behavior::Normal).await;
        let manager = SessionManager::new();
        let files = open(&server, &manager).await;
        let other_files = open(&server, &manager).await;
        let independent = open(&unaffected, &manager).await;
        let (first, _) = shell(&server, &manager).await;
        let (second, _) = shell(&server, &manager).await;

        server.break_transport();
        tokio::join!(files.wait_closed(), other_files.wait_closed());
        assert!(!files.is_open() && !other_files.is_open());
        for shell in [first, second] {
            // A broken transport must keep the tab and must never look like "exit".
            assert!(matches!(
                shell.events.recv().await.unwrap(),
                SessionEvent::Failed(_)
            ));
            assert!(matches!(
                shell.events.recv().await.unwrap(),
                SessionEvent::Ended
            ));
        }
        assert!(independent.list(".".into()).await.is_ok());
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn rejected_or_cancelled_file_setup_does_not_end_an_existing_shell() {
    timeout(DEADLINE, async {
        let server = TestServer::start(Behavior::DelayedOpen).await;
        let manager = SessionManager::new();
        let (session, model) = shell(&server, &manager).await;
        let mut different = request(&server);
        different.auth = Authentication::Password("incorrect".into());
        let rejected = FilesSession::start(&Handle::current(), manager.clone(), different);
        assert!(matches!(
            rejected.events.recv().await.unwrap(),
            FilesSessionEvent::Failed(_)
        ));
        assert_eq!(server.connections.load(Ordering::SeqCst), 2);
        assert_eq!(server.password_attempts.load(Ordering::SeqCst), 2);

        let pending = FilesSession::start(&Handle::current(), manager, request(&server));
        server.open_started.notified().await;
        drop(pending);
        server.allow_open.notify_one();
        echo(&session, &model, "alive").await;
        drop(session);
        server.wait_disconnected(2).await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn sftp_requests_trust_before_opening_a_subsystem() {
    timeout(DEADLINE, async {
        let server = TestServer::start(Behavior::Normal).await;
        let dir = tempfile::tempdir().unwrap();
        let manager = SessionManager::new();
        for decision in [HostKeyDecision::Reject, HostKeyDecision::AcceptOnce] {
            let mut request = request(&server);
            request.config.host_key = HostKeyPolicy::ConfirmUnknown(dir.path().join("hosts"));
            let pending = FilesSession::start(&Handle::current(), manager.clone(), request);
            let FilesSessionEvent::ConfirmHostKey(prompt) = pending.events.recv().await.unwrap()
            else {
                panic!("expected a file tab host-key prompt")
            };
            prompt.reply.send(decision).await.unwrap();
            let event = pending.events.recv().await.unwrap();
            match decision {
                HostKeyDecision::Reject => assert!(matches!(event, FilesSessionEvent::Failed(_))),
                HostKeyDecision::AcceptOnce => {
                    assert!(matches!(event, FilesSessionEvent::Ready(_)))
                }
                _ => unreachable!(),
            }
        }
        assert!(manager.terminals().is_empty());
    })
    .await
    .unwrap();
}
