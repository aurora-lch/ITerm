#[path = "support/sftp_server.rs"]
mod support;

use std::time::Duration;

use iterm_core::{
    sftp::SftpOptions,
    ssh::{SshError, SshSession, TerminalEvent},
};
use support::{Behavior, DEADLINE, TestServer};
use tokio::time::timeout;

async fn terminal_roundtrip(ssh: &mut SshSession) {
    ssh.writer().write(b"still a terminal\0\xff").await.unwrap();
    assert_eq!(
        timeout(DEADLINE, ssh.next_event()).await.unwrap().unwrap(),
        Some(TerminalEvent::Data(b"still a terminal\0\xff".to_vec()))
    );
}

#[tokio::test]
async fn sftp_lists_and_reads_binary_files_on_the_authenticated_connection() {
    let server = TestServer::start(Behavior::Normal).await;
    let mut ssh = server.connect().await;
    let sftp = ssh.open_sftp().await.unwrap();
    assert_eq!(sftp.canonicalize(".").await.unwrap(), "/");
    let mut names: Vec<_> = sftp
        .read_dir("/")
        .await
        .unwrap()
        .map(|e| e.file_name())
        .collect();
    names.sort();
    assert_eq!(names, ["empty", "hello.bin"]);
    assert_eq!(sftp.metadata("/hello.bin").await.unwrap().size, Some(8));
    assert_eq!(sftp.read("/hello.bin").await.unwrap(), b"hello\0\xff\xfe");
    terminal_roundtrip(&mut ssh).await;
    sftp.close().await.unwrap();
    ssh.disconnect().await.unwrap();
}

#[tokio::test]
async fn closing_an_sftp_channel_preserves_terminal_and_other_sftp_channels() {
    let mut server = TestServer::start(Behavior::Normal).await;
    let mut ssh = server.connect().await;
    let first = ssh.open_sftp().await.unwrap();
    let second = ssh.open_sftp().await.unwrap();
    first.close().await.unwrap();
    server.channel_closed().await;
    terminal_roundtrip(&mut ssh).await;
    terminal_roundtrip(&mut ssh).await;
    assert_eq!(second.read("/hello.bin").await.unwrap(), b"hello\0\xff\xfe");
    drop(second);
    server.channel_closed().await;
    terminal_roundtrip(&mut ssh).await;
    ssh.disconnect().await.unwrap();
}

#[tokio::test]
async fn subsystem_rejection_closes_only_its_channel() {
    let mut server = TestServer::start(Behavior::Reject).await;
    let mut ssh = server.connect().await;
    assert!(matches!(
        ssh.open_sftp().await,
        Err(SshError::RequestRejected("sftp"))
    ));
    server.channel_closed().await;
    terminal_roundtrip(&mut ssh).await;
    terminal_roundtrip(&mut ssh).await;
    ssh.disconnect().await.unwrap();
}

#[tokio::test]
async fn setup_deadline_bounds_acknowledgement_and_protocol_initialization() {
    for behavior in [Behavior::Silent, Behavior::NoVersion] {
        let mut server = TestServer::start(behavior).await;
        let mut ssh = server.connect().await;
        let options = SftpOptions {
            setup_timeout: Duration::from_millis(100),
            ..Default::default()
        };
        assert!(matches!(
            timeout(DEADLINE, ssh.open_sftp_with_options(options))
                .await
                .unwrap(),
            Err(SshError::Timeout)
        ));
        server.channel_closed().await;
        terminal_roundtrip(&mut ssh).await;
        terminal_roundtrip(&mut ssh).await;
        ssh.disconnect().await.unwrap();
    }
}

#[tokio::test]
async fn cancelling_subsystem_setup_releases_the_channel_and_preserves_terminal() {
    let mut server = TestServer::start(Behavior::Silent).await;
    let mut ssh = server.connect().await;
    let mut setup = Box::pin(ssh.open_sftp());
    assert!(
        timeout(Duration::from_millis(100), setup.as_mut())
            .await
            .is_err()
    );
    drop(setup);
    server.channel_closed().await;
    terminal_roundtrip(&mut ssh).await;
    terminal_roundtrip(&mut ssh).await;
    ssh.disconnect().await.unwrap();
}

#[tokio::test]
async fn invalid_sftp_deadlines_are_rejected_without_opening_channels() {
    let server = TestServer::start(Behavior::Normal).await;
    let ssh = server.connect().await;
    for options in [
        SftpOptions {
            setup_timeout: Duration::ZERO,
            ..Default::default()
        },
        SftpOptions {
            request_timeout_secs: 0,
            ..Default::default()
        },
    ] {
        assert!(matches!(
            ssh.open_sftp_with_options(options).await,
            Err(SshError::InvalidConfig(_))
        ));
    }
    assert!(ssh.open_sftp().await.is_ok());
    ssh.disconnect().await.unwrap();
}

#[tokio::test]
async fn owner_shutdown_and_transport_loss_end_sftp_requests() {
    for shutdown in ["drop", "disconnect", "transport"] {
        let server = TestServer::start(Behavior::Normal).await;
        let ssh = server.connect().await;
        let sftp = ssh
            .open_sftp_with_options(SftpOptions {
                request_timeout_secs: 1,
                ..Default::default()
            })
            .await
            .unwrap();
        match shutdown {
            "drop" => drop(ssh),
            "disconnect" => ssh.disconnect().await.unwrap(),
            _ => {
                server.break_transport();
                drop(ssh);
            }
        }
        assert!(
            timeout(DEADLINE, sftp.read("/hello.bin"))
                .await
                .unwrap()
                .is_err()
        );
    }
}

#[tokio::test]
async fn request_timeout_is_applied_after_sftp_setup() {
    let server = TestServer::start(Behavior::SilentRead).await;
    let ssh = server.connect().await;
    let sftp = ssh
        .open_sftp_with_options(SftpOptions {
            request_timeout_secs: 1,
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(
        timeout(DEADLINE, sftp.read("/hello.bin"))
            .await
            .unwrap()
            .is_err()
    );
    ssh.disconnect().await.unwrap();
}
