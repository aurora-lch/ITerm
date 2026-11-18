#[path = "support/sftp_server.rs"]
mod support;

use std::time::Duration;

use iterm_core::{
    sftp::{Overwrite, SftpOptions, download_file, upload_file},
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
async fn invalid_sftp_deadlines_are_rejected() {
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
        let server = TestServer::start(Behavior::SilentRead).await;
        let ssh = server.connect().await;
        let sftp = ssh
            .open_sftp_with_options(SftpOptions {
                request_timeout_secs: 30,
                ..Default::default()
            })
            .await
            .unwrap();
        let mut pending = Box::pin(sftp.read("/hello.bin"));
        assert!(
            timeout(Duration::from_millis(20), pending.as_mut())
                .await
                .is_err()
        );
        match shutdown {
            "drop" => drop(ssh),
            "disconnect" => ssh.disconnect().await.unwrap(),
            _ => {
                server.break_transport();
                drop(ssh);
            }
        }
        assert!(timeout(DEADLINE, pending).await.unwrap().is_err());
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

#[tokio::test]
async fn file_helpers_stream_large_binary_payloads_without_corruption() {
    let server = TestServer::start(Behavior::Normal).await;
    let ssh = server.connect().await;
    let sftp = ssh.open_sftp().await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("source.bin");
    let output = dir.path().join("download.bin");
    let bytes: Vec<u8> = (0..1_048_791).map(|i| (i % 251) as u8).collect();
    tokio::fs::write(&input, &bytes).await.unwrap();
    assert_eq!(
        upload_file(&sftp, &input, "/uploaded.bin", Overwrite::Deny)
            .await
            .unwrap(),
        1_048_791
    );
    assert_eq!(
        server.files.lock().unwrap().get("/uploaded.bin").unwrap(),
        &bytes
    );
    assert_eq!(
        download_file(&sftp, "/uploaded.bin", &output, Overwrite::Deny)
            .await
            .unwrap(),
        1_048_791
    );
    assert_eq!(tokio::fs::read(output).await.unwrap(), bytes);
    ssh.disconnect().await.unwrap();
}

#[tokio::test]
async fn empty_files_are_created_and_report_zero_bytes() {
    let server = TestServer::start(Behavior::Normal).await;
    let ssh = server.connect().await;
    let sftp = ssh.open_sftp().await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("source");
    let output = dir.path().join("output");
    tokio::fs::write(&input, []).await.unwrap();
    assert_eq!(
        upload_file(&sftp, &input, "/new-empty", Overwrite::Deny)
            .await
            .unwrap(),
        0
    );
    assert!(
        server
            .files
            .lock()
            .unwrap()
            .get("/new-empty")
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        download_file(&sftp, "/empty", &output, Overwrite::Deny)
            .await
            .unwrap(),
        0
    );
    assert!(tokio::fs::read(output).await.unwrap().is_empty());
    ssh.disconnect().await.unwrap();
}

#[tokio::test]
async fn upload_refuses_existing_targets_unless_overwrite_is_explicit() {
    let server = TestServer::start(Behavior::Normal).await;
    let ssh = server.connect().await;
    let sftp = ssh.open_sftp().await.unwrap();
    let input = tempfile::NamedTempFile::new().unwrap();
    tokio::fs::write(input.path(), b"new").await.unwrap();
    assert!(
        upload_file(&sftp, input.path(), "/hello.bin", Overwrite::Deny)
            .await
            .is_err()
    );
    assert_eq!(
        server.files.lock().unwrap().get("/hello.bin").unwrap(),
        b"hello\0\xff\xfe"
    );
    assert_eq!(
        upload_file(&sftp, input.path(), "/hello.bin", Overwrite::Allow)
            .await
            .unwrap(),
        3
    );
    assert_eq!(
        server.files.lock().unwrap().get("/hello.bin").unwrap(),
        b"new"
    );
    ssh.disconnect().await.unwrap();
}

#[tokio::test]
async fn download_refuses_existing_targets_unless_overwrite_is_explicit() {
    let server = TestServer::start(Behavior::Normal).await;
    let ssh = server.connect().await;
    let sftp = ssh.open_sftp().await.unwrap();
    let output = tempfile::NamedTempFile::new().unwrap();
    tokio::fs::write(output.path(), b"keep this longer local file")
        .await
        .unwrap();
    assert!(
        download_file(&sftp, "/hello.bin", output.path(), Overwrite::Deny)
            .await
            .is_err()
    );
    assert_eq!(
        tokio::fs::read(output.path()).await.unwrap(),
        b"keep this longer local file"
    );
    assert_eq!(
        download_file(&sftp, "/hello.bin", output.path(), Overwrite::Allow)
            .await
            .unwrap(),
        8
    );
    assert_eq!(
        tokio::fs::read(output.path()).await.unwrap(),
        b"hello\0\xff\xfe"
    );
    ssh.disconnect().await.unwrap();
}

#[tokio::test]
async fn missing_sources_do_not_create_or_truncate_destinations() {
    let server = TestServer::start(Behavior::Normal).await;
    let ssh = server.connect().await;
    let sftp = ssh.open_sftp().await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let output = dir.path().join("output");
    tokio::fs::write(&output, b"keep").await.unwrap();
    assert!(
        download_file(&sftp, "/missing", &output, Overwrite::Allow)
            .await
            .is_err()
    );
    assert_eq!(tokio::fs::read(&output).await.unwrap(), b"keep");
    assert!(
        upload_file(
            &sftp,
            dir.path().join("missing"),
            "/hello.bin",
            Overwrite::Allow
        )
        .await
        .is_err()
    );
    assert_eq!(
        server.files.lock().unwrap().get("/hello.bin").unwrap(),
        b"hello\0\xff\xfe"
    );
    ssh.disconnect().await.unwrap();
}

#[tokio::test]
async fn local_directories_are_rejected_before_remote_truncation() {
    let server = TestServer::start(Behavior::Normal).await;
    let ssh = server.connect().await;
    let sftp = ssh.open_sftp().await.unwrap();
    let directory = tempfile::tempdir().unwrap();
    assert!(
        upload_file(&sftp, directory.path(), "/hello.bin", Overwrite::Allow)
            .await
            .is_err()
    );
    assert_eq!(
        server.files.lock().unwrap().get("/hello.bin").unwrap(),
        b"hello\0\xff\xfe"
    );
    ssh.disconnect().await.unwrap();
}

#[tokio::test]
async fn rejected_write_or_close_acknowledgements_never_report_upload_success() {
    for behavior in [Behavior::RejectWrite, Behavior::RejectClose] {
        let server = TestServer::start(behavior).await;
        let mut ssh = server.connect().await;
        let sftp = ssh.open_sftp().await.unwrap();
        let input = tempfile::NamedTempFile::new().unwrap();
        tokio::fs::write(input.path(), b"sent to the server")
            .await
            .unwrap();
        assert!(
            upload_file(&sftp, input.path(), "/uploaded", Overwrite::Deny)
                .await
                .is_err()
        );
        if matches!(behavior, Behavior::RejectClose) {
            assert_eq!(
                server.files.lock().unwrap().get("/uploaded").unwrap(),
                b"sent to the server"
            );
        }
        terminal_roundtrip(&mut ssh).await;
        ssh.disconnect().await.unwrap();
    }
}

#[tokio::test]
async fn rejected_remote_close_is_reported_after_download() {
    let server = TestServer::start(Behavior::RejectClose).await;
    let ssh = server.connect().await;
    let sftp = ssh.open_sftp().await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    assert!(
        download_file(
            &sftp,
            "/hello.bin",
            dir.path().join("output"),
            Overwrite::Deny
        )
        .await
        .is_err()
    );
    ssh.disconnect().await.unwrap();
}
