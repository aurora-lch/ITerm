#[path = "support/sftp_server.rs"]
mod support;

use std::time::Duration;

use iterm_core::{
    session::SessionManager,
    ssh::{
        Authentication, CHANNELS_PER_CONNECTION, SshConnection, SshError, TerminalOptions,
        TerminalSession,
    },
};
use support::{Behavior, DEADLINE, TestServer};
use tokio::time::timeout;

fn password() -> Authentication {
    Authentication::Password("secret".into())
}

async fn open_terminals(connection: &SshConnection, count: usize) -> Vec<TerminalSession> {
    let mut terminals = Vec::new();
    for _ in 0..count {
        terminals.push(
            connection
                .open_terminal(TerminalOptions::default())
                .await
                .unwrap(),
        );
    }
    terminals
}

#[tokio::test]
async fn a_full_connection_refuses_terminals_until_one_closes() {
    let server = TestServer::start(Behavior::Normal).await;
    let connection = SshConnection::connect(server.config(), password())
        .await
        .unwrap();
    let mut terminals = open_terminals(&connection, CHANNELS_PER_CONNECTION).await;
    assert_eq!(connection.available_channels(), 0);
    assert!(matches!(
        connection.open_terminal(TerminalOptions::default()).await,
        Err(SshError::ChannelLimit)
    ));

    terminals.pop().unwrap().close().await.unwrap();
    assert_eq!(connection.available_channels(), 1);
    terminals.push(
        connection
            .open_terminal(TerminalOptions::default())
            .await
            .unwrap(),
    );
    connection.disconnect().await.unwrap();
}

#[tokio::test]
async fn sftp_channels_queue_for_a_free_slot_instead_of_failing() {
    let server = TestServer::start(Behavior::Normal).await;
    let connection = SshConnection::connect(server.config(), password())
        .await
        .unwrap();
    let mut terminals = open_terminals(&connection, CHANNELS_PER_CONNECTION).await;

    let mut waiting = Box::pin(connection.open_sftp());
    assert!(
        timeout(Duration::from_millis(300), &mut waiting)
            .await
            .is_err(),
        "an SFTP channel opened beyond the connection budget"
    );
    terminals.pop().unwrap().close().await.unwrap();
    let sftp = timeout(DEADLINE, waiting).await.unwrap().unwrap();
    sftp.metadata("/hello.bin").await.unwrap();
    assert_eq!(connection.available_channels(), 0);

    // Dropping the SFTP owner returns its slot once the channel has closed.
    drop(sftp);
    timeout(DEADLINE, async {
        while connection.available_channels() == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    connection.disconnect().await.unwrap();
}

#[tokio::test]
async fn a_waiting_sftp_channel_ends_with_its_connection() {
    let server = TestServer::start(Behavior::Normal).await;
    let connection = SshConnection::connect(server.config(), password())
        .await
        .unwrap();
    let _terminals = open_terminals(&connection, CHANNELS_PER_CONNECTION).await;
    let waiting = tokio::spawn({
        let connection = connection.clone();
        async move { connection.open_sftp().await.map(drop) }
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    server.break_transport();
    assert!(matches!(
        timeout(DEADLINE, waiting).await.unwrap().unwrap(),
        Err(SshError::Closed)
    ));
}

#[tokio::test]
async fn reuse_skips_a_connection_without_room_for_another_tab() {
    let server = TestServer::start(Behavior::Normal).await;
    let manager = SessionManager::new();
    let first = manager.connect(server.config(), password()).await.unwrap();
    let _terminals = open_terminals(&first, CHANNELS_PER_CONNECTION - 2).await;
    // Two free channels: room for a terminal and a file channel.
    let same = manager.connect(server.config(), password()).await.unwrap();
    assert_eq!(same.id(), first.id());

    let _one_more = open_terminals(&first, 1).await;
    let second = manager.connect(server.config(), password()).await.unwrap();
    assert_ne!(second.id(), first.id());
    // The replacement now owns the reuse slot.
    let again = manager.connect(server.config(), password()).await.unwrap();
    assert_eq!(again.id(), second.id());
    manager.shutdown().await;
}
