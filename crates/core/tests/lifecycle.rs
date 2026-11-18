#[path = "support/sftp_server.rs"]
mod support;

use std::time::Duration;

use iterm_core::{
    sftp::SftpOptions,
    ssh::{
        Authentication, ConnectionState, SshConnection, SshError, TerminalEvent, TerminalOptions,
        TerminalSession, TerminalState,
    },
};
use support::{Behavior, DEADLINE, TestServer};
use tokio::time::timeout;

fn password() -> Authentication {
    Authentication::Password("secret".into())
}

async fn connect(server: &TestServer) -> SshConnection {
    SshConnection::connect(server.config(), password())
        .await
        .unwrap()
}

async fn echo(terminal: &mut TerminalSession, bytes: &[u8]) {
    terminal.writer().write(bytes).await.unwrap();
    assert_eq!(
        timeout(DEADLINE, terminal.next_event())
            .await
            .unwrap()
            .unwrap(),
        Some(TerminalEvent::Data(bytes.to_vec()))
    );
}

#[tokio::test]
async fn terminals_are_independent_on_one_transport() {
    let server = TestServer::start(Behavior::Normal).await;
    let connection = connect(&server).await;
    let mut first = connection
        .open_terminal(TerminalOptions::default())
        .await
        .unwrap();
    let mut second = connection
        .open_terminal(TerminalOptions::default())
        .await
        .unwrap();
    assert_ne!(first.id(), second.id());
    assert_eq!(first.connection_id(), connection.id());
    assert_eq!(second.connection_id(), connection.id());
    echo(&mut first, b"first\0\xff").await;
    echo(&mut second, b"second\0\xfe").await;
    let stale_writer = first.writer();
    first.close().await.unwrap();
    assert!(matches!(
        stale_writer.write(b"late").await,
        Err(SshError::Closed)
    ));
    echo(&mut second, b"still alive").await;
    assert_eq!(connection.state(), ConnectionState::Connected);
    connection.disconnect().await.unwrap();
}

#[tokio::test]
async fn sftp_can_open_without_a_terminal_and_keeps_the_transport_alive() {
    let server = TestServer::start(Behavior::Normal).await;
    let connection = connect(&server).await;
    let mut state = connection.subscribe();
    let sftp = connection.open_sftp().await.unwrap();
    drop(connection);
    assert_eq!(sftp.read("/hello.bin").await.unwrap(), b"hello\0\xff\xfe");
    sftp.close().await.unwrap();
    timeout(
        DEADLINE,
        state.wait_for(|state| *state == ConnectionState::Disconnected),
    )
    .await
    .unwrap()
    .unwrap();
    server.wait_disconnected(1).await;
}

#[tokio::test]
async fn dropping_a_terminal_preserves_sftp_and_invalidates_retained_writers() {
    let server = TestServer::start(Behavior::Normal).await;
    let connection = connect(&server).await;
    let terminal = connection
        .open_terminal(TerminalOptions::default())
        .await
        .unwrap();
    let writer = terminal.writer();
    let sftp = connection.open_sftp().await.unwrap();
    drop(connection);
    std::thread::spawn(move || drop(terminal)).join().unwrap();
    assert!(matches!(writer.write(b"late").await, Err(SshError::Closed)));
    assert_eq!(sftp.read("/hello.bin").await.unwrap(), b"hello\0\xff\xfe");
    drop(sftp);
    server.wait_disconnected(1).await;
}

#[tokio::test]
async fn dropping_the_last_terminal_closes_transport_despite_writer_clones() {
    let server = TestServer::start(Behavior::Normal).await;
    let connection = connect(&server).await;
    let terminal = connection
        .open_terminal(TerminalOptions::default())
        .await
        .unwrap();
    let writer = terminal.writer();
    let state = connection.subscribe();
    drop(connection);
    drop(terminal);
    assert_eq!(*state.borrow(), ConnectionState::Disconnected);
    server.wait_disconnected(1).await;
    assert!(matches!(writer.write(b"late").await, Err(SshError::Closed)));
}

#[tokio::test]
async fn paused_terminal_overflow_preserves_siblings_and_bounds_output() {
    let server = TestServer::start(Behavior::BurstTerminal).await;
    let connection = connect(&server).await;
    let mut noisy = connection
        .open_terminal(TerminalOptions::default())
        .await
        .unwrap();
    let mut sibling = connection
        .open_terminal(TerminalOptions::default())
        .await
        .unwrap();
    let sftp = connection.open_sftp().await.unwrap();
    noisy.writer().write(b"burst").await.unwrap();
    let mut state = noisy.subscribe();
    timeout(
        DEADLINE,
        state.wait_for(|state| matches!(state, TerminalState::Failed { .. })),
    )
    .await
    .unwrap()
    .unwrap();
    echo(&mut sibling, b"not blocked").await;
    assert_eq!(sftp.read("/hello.bin").await.unwrap(), b"hello\0\xff\xfe");
    let mut buffered = 0;
    loop {
        match timeout(DEADLINE, noisy.next_event()).await.unwrap() {
            Ok(Some(TerminalEvent::Data(bytes))) => buffered += bytes.len(),
            Err(_) => break,
            other => panic!("expected overflow failure, got {other:?}"),
        }
    }
    assert!(buffered > 0 && buffered <= 1024 * 1024);
    assert_eq!(noisy.next_event().await.unwrap(), None);
    server.break_transport();
    let mut state = sibling.subscribe();
    timeout(
        DEADLINE,
        state.wait_for(|state| matches!(state, TerminalState::Failed { .. })),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(matches!(
        sibling.writer().write(b"late").await,
        Err(SshError::Closed)
    ));
}

#[tokio::test]
async fn active_consumer_reads_more_than_the_terminal_buffer_limit() {
    let server = TestServer::start(Behavior::BurstTerminal).await;
    let connection = connect(&server).await;
    let mut terminal = connection
        .open_terminal(TerminalOptions::default())
        .await
        .unwrap();
    terminal.writer().write(b"burst").await.unwrap();
    timeout(DEADLINE, async {
        let mut received = 0;
        while received < 200 * 8 * 1024 {
            match terminal.next_event().await.unwrap() {
                Some(TerminalEvent::Data(bytes)) => {
                    assert!(bytes.iter().all(|byte| *byte == b'x'));
                    received += bytes.len();
                }
                other => panic!("output ended early: {other:?}"),
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(terminal.state(), TerminalState::Open);
    connection.disconnect().await.unwrap();
}

#[tokio::test]
async fn disconnect_and_transport_loss_invalidate_every_channel_without_reading() {
    for unexpected in [false, true] {
        let server = TestServer::start(Behavior::SilentRead).await;
        let connection = connect(&server).await;
        let mut state = connection.subscribe();
        let mut first = connection
            .open_terminal(TerminalOptions::default())
            .await
            .unwrap();
        let second = connection
            .open_terminal(TerminalOptions::default())
            .await
            .unwrap();
        let sftp = connection
            .open_sftp_with_options(SftpOptions {
                request_timeout_secs: 30,
                ..Default::default()
            })
            .await
            .unwrap();
        let mut read = Box::pin(sftp.read("/hello.bin"));
        tokio::select! {
            result = read.as_mut() => panic!("read ended too soon: {result:?}"),
            _ = server.read_started.notified() => {},
        }
        if unexpected {
            server.break_transport();
        } else {
            connection.disconnect().await.unwrap();
        }
        timeout(
            DEADLINE,
            state.wait_for(|s| *s != ConnectionState::Connected),
        )
        .await
        .unwrap()
        .unwrap();
        if unexpected {
            assert!(matches!(connection.state(), ConnectionState::Failed { .. }));
        }
        assert!(matches!(
            first.writer().write(b"late").await,
            Err(SshError::Closed)
        ));
        assert!(matches!(
            second.writer().write(b"late").await,
            Err(SshError::Closed)
        ));
        assert!(matches!(
            second.state(),
            TerminalState::Closed | TerminalState::Failed { .. }
        ));
        assert!(timeout(DEADLINE, read).await.unwrap().is_err());
        if unexpected {
            assert!(
                timeout(DEADLINE, first.next_event())
                    .await
                    .unwrap()
                    .is_err()
            );
            assert_eq!(first.next_event().await.unwrap(), None);
        }
    }
}

#[tokio::test]
async fn cancelled_late_terminal_setup_closes_only_the_unreturned_channel() {
    let mut server = TestServer::start(Behavior::DelayedOpen).await;
    let connection = connect(&server).await;
    let mut first = connection
        .open_terminal(TerminalOptions::default())
        .await
        .unwrap();
    assert!(
        timeout(
            Duration::from_millis(100),
            connection.open_terminal(TerminalOptions::default())
        )
        .await
        .is_err()
    );
    server.allow_open.notify_one();
    server.channel_closed().await;
    echo(&mut first, b"after cancelled setup").await;
    connection.disconnect().await.unwrap();
}
