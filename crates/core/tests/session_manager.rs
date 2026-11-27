#[path = "support/sftp_server.rs"]
mod support;

use std::{
    future::{Future, poll_fn},
    sync::atomic::Ordering,
    task::Poll,
    time::Duration,
};

use iterm_core::{
    session::{ConnectionReuse, SessionError, SessionManager, TransferState},
    sftp::Overwrite,
    ssh::{Authentication, ConnectionState, SshError, TerminalEvent, TerminalOptions},
};
use support::{Behavior, DEADLINE, TestServer};
use tokio::{io::AsyncReadExt, net::TcpListener, time::timeout};

fn password() -> Authentication {
    Authentication::Password("secret".into())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_and_sequential_connections_reuse_one_authenticated_transport() {
    let server = TestServer::start(Behavior::Normal).await;
    let manager = SessionManager::new();
    let (first, second) = tokio::join!(
        manager.connect(server.config(), password()),
        manager.connect(server.config(), password()),
    );
    let first = first.unwrap();
    let second = second.unwrap();
    let third = manager.connect(server.config(), password()).await.unwrap();
    assert_eq!(first.id(), second.id());
    assert_eq!(first.id(), third.id());
    assert_eq!(server.connections.load(Ordering::SeqCst), 1);
    assert_eq!(manager.connections().len(), 1);

    let terminal = manager
        .open_terminal(first.id(), TerminalOptions::default())
        .await
        .unwrap();
    let mut sibling = manager
        .open_terminal(second.id(), TerminalOptions::default())
        .await
        .unwrap();
    let stale = manager.writer(terminal.id()).unwrap();
    manager.close_terminal(terminal.id()).await.unwrap();
    assert!(matches!(stale.write(b"late").await, Err(SshError::Closed)));
    assert_eq!(manager.terminals().len(), 1);
    manager
        .writer(sibling.id())
        .unwrap()
        .write(b"sibling")
        .await
        .unwrap();
    assert_eq!(
        sibling.next_event().await.unwrap(),
        Some(TerminalEvent::Data(b"sibling".to_vec()))
    );
    manager.shutdown().await;
}

#[tokio::test]
async fn authentication_configuration_and_explicit_independence_bound_reuse() {
    let server = TestServer::start(Behavior::Normal).await;
    let manager = SessionManager::new();
    let first = manager.connect(server.config(), password()).await.unwrap();
    assert!(matches!(
        manager
            .connect(server.config(), Authentication::Password("wrong".into()))
            .await,
        Err(SessionError::Ssh(SshError::AuthenticationRejected))
    ));
    let mut other_config = server.config();
    other_config.username = "other-user".into();
    assert!(matches!(
        manager.connect(other_config, password()).await,
        Err(SessionError::Ssh(SshError::AuthenticationRejected))
    ));
    let mut other_config = server.config();
    other_config.connect_timeout += Duration::from_secs(1);
    let changed = manager.connect(other_config, password()).await.unwrap();
    let independent = manager
        .connect_with_reuse(server.config(), password(), ConnectionReuse::Independent)
        .await
        .unwrap();
    assert_ne!(first.id(), changed.id());
    assert_ne!(first.id(), independent.id());
    assert_eq!(server.connections.load(Ordering::SeqCst), 5);
    manager.shutdown().await;
}

#[tokio::test]
async fn registry_does_not_keep_idle_connections_or_closed_terminal_writers_alive() {
    let server = TestServer::start(Behavior::Normal).await;
    let manager = SessionManager::new();
    let connection = manager.connect(server.config(), password()).await.unwrap();
    let id = connection.id();
    let terminal = manager
        .open_terminal(id, TerminalOptions::default())
        .await
        .unwrap();
    let writer = manager.writer(terminal.id()).unwrap();
    drop(connection);
    drop(terminal);
    server.wait_disconnected(1).await;
    assert!(matches!(writer.write(b"late").await, Err(SshError::Closed)));
    assert!(manager.connections().is_empty());
    assert!(manager.terminals().is_empty());
    assert!(matches!(
        manager.connection(id),
        Err(SessionError::ConnectionNotFound(_))
    ));
    let fresh = manager.connect(server.config(), password()).await.unwrap();
    assert_ne!(fresh.id(), id);
    manager.shutdown().await;
}

#[tokio::test]
async fn managed_upload_and_download_outlive_terminal_and_transfer_handles() {
    for upload in [false, true] {
        let server = TestServer::start(Behavior::DelayedFileOpen).await;
        let manager = SessionManager::new();
        let connection = manager.connect(server.config(), password()).await.unwrap();
        let terminal = manager
            .open_terminal(connection.id(), TerminalOptions::default())
            .await
            .unwrap();
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("payload.bin");
        let bytes = b"hello\0\xff\xfe";
        let transfer = if upload {
            tokio::fs::write(&path, bytes).await.unwrap();
            manager
                .start_upload(connection.id(), &path, "/uploaded.bin", Overwrite::Deny)
                .unwrap()
        } else {
            manager
                .start_download(connection.id(), "/hello.bin", &path, Overwrite::Deny)
                .unwrap()
        };
        let id = transfer.id();
        let mut events = transfer.subscribe();
        timeout(DEADLINE, server.file_open_started.notified())
            .await
            .unwrap();
        drop(transfer);
        drop(terminal);
        drop(connection);
        assert_eq!(manager.transfers()[0].id(), id);
        server.allow_file_open.notify_one();
        let final_state = timeout(DEADLINE, events.wait_for(TransferState::is_finished))
            .await
            .unwrap()
            .unwrap()
            .clone();
        assert!(matches!(final_state, TransferState::Completed { bytes: 8 }));
        if upload {
            assert_eq!(server.files.lock().unwrap()["/uploaded.bin"], bytes);
        } else {
            assert_eq!(tokio::fs::read(&path).await.unwrap(), bytes);
        }
        server.wait_disconnected(1).await;
        assert!(manager.transfers().is_empty());
        manager.shutdown().await;
    }
}

#[tokio::test]
async fn managed_uploads_share_two_slots_in_submission_order() {
    let server = TestServer::start(Behavior::DelayedFileOpen).await;
    let manager = SessionManager::new();
    let connection = manager.connect(server.config(), password()).await.unwrap();
    let source = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(source.path(), b"data").unwrap();
    let upload = |remote| {
        manager
            .start_upload(connection.id(), source.path(), remote, Overwrite::Deny)
            .unwrap()
    };
    let first = upload("/first");
    let local = source.path().to_owned();
    let second = manager
        .upload_scheduler(connection.id())
        .start(move |connection| async move {
            let sftp = connection.open_sftp().await?;
            let bytes =
                iterm_core::sftp::upload_file(&sftp, local, "/second", Overwrite::Deny).await?;
            Ok(Some(bytes))
        })
        .unwrap();
    let third = upload("/third");
    let cancelled = upload("/cancelled");
    let rejected = upload("/hello.bin"); // Already exists on the server.
    let last = upload("/last");

    assert!(matches!(first.state(), TransferState::Running));
    assert!(matches!(second.state(), TransferState::Running));
    assert!(matches!(third.state(), TransferState::Queued));
    assert!(!third.state().is_finished());
    assert_eq!(manager.transfers().len(), 6);

    async fn wait_for_open(server: &TestServer, path: &str) {
        timeout(DEADLINE, async {
            while !server.files.lock().unwrap().contains_key(path) {
                server.file_open_started.notified().await;
            }
        })
        .await
        .unwrap();
    }
    wait_for_open(&server, "/first").await;
    wait_for_open(&server, "/second").await;
    cancelled.cancel();
    assert!(matches!(
        timeout(DEADLINE, cancelled.wait()).await.unwrap(),
        TransferState::Cancelled
    ));
    // Releasing one OPEN admits only the next file. Cancelling an active
    // upload then admits the conflicting destination, whose failure frees a slot.
    server.allow_file_open.notify_one();
    wait_for_open(&server, "/third").await;
    assert!(matches!(last.state(), TransferState::Queued));
    third.cancel();
    assert!(matches!(
        timeout(DEADLINE, third.wait()).await.unwrap(),
        TransferState::Cancelled
    ));
    assert!(matches!(
        timeout(DEADLINE, rejected.wait()).await.unwrap(),
        TransferState::Failed { .. }
    ));
    wait_for_open(&server, "/last").await;
    server.allow_file_open.notify_waiters();
    for completed in [first, second, last] {
        assert!(matches!(
            timeout(DEADLINE, completed.wait()).await.unwrap(),
            TransferState::Completed { bytes: 4 }
        ));
    }
    let files = server.files.lock().unwrap();
    assert!(!files.contains_key("/cancelled"));
    assert_eq!(files["/last"], b"data");
}

#[tokio::test]
async fn upload_slots_are_connection_local_and_shutdown_cancels_waiters() {
    let server = TestServer::start(Behavior::DelayedFileOpen).await;
    let manager = SessionManager::new();
    let connection = manager.connect(server.config(), password()).await.unwrap();
    let other = manager
        .connect_with_reuse(server.config(), password(), ConnectionReuse::Independent)
        .await
        .unwrap();
    let source = tempfile::NamedTempFile::new().unwrap();
    let upload = |connection_id, remote| {
        manager
            .start_upload(connection_id, source.path(), remote, Overwrite::Deny)
            .unwrap()
    };
    let opened = || timeout(DEADLINE, server.file_open_started.notified());
    let first = upload(connection.id(), "/one");
    opened().await.unwrap();
    let second = upload(connection.id(), "/two");
    opened().await.unwrap();
    let queued = upload(connection.id(), "/waiting");

    let independent = upload(other.id(), "/independent");
    opened().await.unwrap();
    let directory = tempfile::tempdir().unwrap();
    let download = manager
        .start_download(
            connection.id(),
            "/hello.bin",
            directory.path().join("copy"),
            Overwrite::Deny,
        )
        .unwrap();
    opened().await.unwrap();
    assert!(matches!(queued.state(), TransferState::Queued));

    timeout(DEADLINE, manager.shutdown()).await.unwrap();
    for task in [first, second, queued, independent, download] {
        assert!(matches!(task.state(), TransferState::Cancelled));
    }
    assert!(manager.transfers().is_empty());
    assert!(!server.files.lock().unwrap().contains_key("/waiting"));
}

#[tokio::test]
async fn cancelling_a_blocked_transfer_preserves_sibling_channels_and_partial_output() {
    let server = TestServer::start(Behavior::SilentRead).await;
    let manager = SessionManager::new();
    let connection = manager.connect(server.config(), password()).await.unwrap();
    let mut terminal = manager
        .open_terminal(connection.id(), TerminalOptions::default())
        .await
        .unwrap();
    let sftp = manager.open_sftp(connection.id()).await.unwrap();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("download.bin");
    let transfer = manager
        .start_download(connection.id(), "/hello.bin", &path, Overwrite::Deny)
        .unwrap();
    timeout(DEADLINE, server.read_started.notified())
        .await
        .unwrap();
    transfer.cancel();
    assert!(matches!(
        timeout(DEADLINE, transfer.wait()).await.unwrap(),
        TransferState::Cancelled
    ));
    assert!(!path.exists());
    assert!(manager.transfers().is_empty());
    assert_eq!(sftp.metadata("/hello.bin").await.unwrap().size, Some(8));
    terminal.writer().write(b"alive").await.unwrap();
    assert_eq!(
        terminal.next_event().await.unwrap(),
        Some(TerminalEvent::Data(b"alive".to_vec()))
    );
    manager.shutdown().await;
}

#[tokio::test]
async fn shutdown_and_last_manager_drop_cancel_tasks_and_close_retained_connections() {
    for explicit in [false, true] {
        let server = TestServer::start(Behavior::SilentRead).await;
        let manager = SessionManager::new();
        let connection = manager.connect(server.config(), password()).await.unwrap();
        let terminal = manager
            .open_terminal(connection.id(), TerminalOptions::default())
            .await
            .unwrap();
        let directory = tempfile::tempdir().unwrap();
        let transfer = manager
            .start_download(
                connection.id(),
                "/hello.bin",
                directory.path().join("out"),
                Overwrite::Deny,
            )
            .unwrap();
        timeout(DEADLINE, server.read_started.notified())
            .await
            .unwrap();
        if explicit {
            timeout(DEADLINE, manager.shutdown()).await.unwrap();
            manager.shutdown().await;
            assert!(matches!(
                manager.connect(server.config(), password()).await,
                Err(SessionError::ShuttingDown)
            ));
            assert!(matches!(
                manager
                    .open_terminal(connection.id(), TerminalOptions::default())
                    .await,
                Err(SessionError::ShuttingDown)
            ));
        }
        drop(manager);
        assert!(matches!(
            timeout(DEADLINE, transfer.wait()).await.unwrap(),
            TransferState::Cancelled
        ));
        assert_eq!(connection.state(), ConnectionState::Disconnected);
        assert!(matches!(
            terminal.writer().write(b"late").await,
            Err(SshError::Closed)
        ));
        server.wait_disconnected(1).await;
    }
}

#[tokio::test]
async fn shutdown_cancels_in_flight_authentication_and_channel_setup() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let server = TestServer::start(Behavior::Normal).await;
    let manager = SessionManager::new();
    let mut config = server.config();
    config.port = listener.local_addr().unwrap().port();
    let mut connecting = Box::pin(manager.connect(config, password()));
    let (mut socket, _) = tokio::select! {
        result = &mut connecting => panic!("setup ended too soon: {result:?}"),
        accepted = timeout(DEADLINE, listener.accept()) => accepted.unwrap().unwrap(),
    };
    manager.shutdown().await;
    let mut bytes = vec![];
    timeout(DEADLINE, socket.read_to_end(&mut bytes))
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(connecting.await, Err(SessionError::ShuttingDown)));

    let server = TestServer::start(Behavior::DelayedOpen).await;
    let manager = SessionManager::new();
    let connection = manager.connect(server.config(), password()).await.unwrap();
    let _terminal = manager
        .open_terminal(connection.id(), TerminalOptions::default())
        .await
        .unwrap();
    let opening = tokio::spawn({
        let manager = manager.clone();
        let id = connection.id();
        async move { manager.open_terminal(id, TerminalOptions::default()).await }
    });
    timeout(DEADLINE, server.open_started.notified())
        .await
        .unwrap();
    manager.shutdown().await;
    assert!(timeout(DEADLINE, opening).await.unwrap().unwrap().is_err());
    server.wait_disconnected(1).await;
}

#[tokio::test]
async fn cancelled_manager_close_wakes_reader_before_peer_acknowledgement() {
    let mut server = TestServer::start(Behavior::Normal).await;
    let manager = SessionManager::new();
    let connection = manager.connect(server.config(), password()).await.unwrap();
    let mut terminal = manager
        .open_terminal(connection.id(), TerminalOptions::default())
        .await
        .unwrap();
    let id = terminal.id();
    let mut reading = Box::pin(terminal.next_event());
    assert!(
        poll_fn(|cx| Poll::Ready(reading.as_mut().poll(cx)))
            .await
            .is_pending()
    );
    let mut closing = Box::pin(manager.close_terminal(id));
    // Poll once, then abandon the close caller without letting the server run.
    poll_fn(|cx| {
        let _ = closing.as_mut().poll(cx);
        Poll::Ready(())
    })
    .await;
    drop(closing);
    assert!(matches!(
        poll_fn(|cx| Poll::Ready(reading.as_mut().poll(cx))).await,
        Poll::Ready(Ok(Some(TerminalEvent::Closed)))
    ));
    server.channel_closed().await;
    assert_eq!(connection.state(), ConnectionState::Connected);
    manager.shutdown().await;
}

#[tokio::test]
async fn transport_loss_reports_failure_without_reconnection_or_transfer_retry() {
    let server = TestServer::start(Behavior::SilentRead).await;
    let manager = SessionManager::new();
    let connection = manager.connect(server.config(), password()).await.unwrap();
    let terminal = manager
        .open_terminal(connection.id(), TerminalOptions::default())
        .await
        .unwrap();
    let directory = tempfile::tempdir().unwrap();
    let transfer = manager
        .start_download(
            connection.id(),
            "/hello.bin",
            directory.path().join("out"),
            Overwrite::Deny,
        )
        .unwrap();
    timeout(DEADLINE, server.read_started.notified())
        .await
        .unwrap();
    server.break_transport();
    assert!(matches!(
        timeout(DEADLINE, transfer.wait()).await.unwrap(),
        TransferState::Failed { .. }
    ));
    assert!(matches!(connection.state(), ConnectionState::Failed { .. }));
    assert!(matches!(
        terminal.writer().write(b"late").await,
        Err(SshError::Closed)
    ));
    assert_eq!(server.connections.load(Ordering::SeqCst), 1);
    assert!(manager.transfers().is_empty());
    manager.shutdown().await;
}
