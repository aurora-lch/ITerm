#[path = "support/sftp_server.rs"]
mod support;

use iterm_core::sftp::{SftpOptions, protocol::OpenFlags, upload_resumable};
use std::{
    fs,
    io::{ErrorKind, SeekFrom},
    time::Duration,
};
use support::{Behavior, TestServer};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

fn short_deadline() -> SftpOptions {
    SftpOptions {
        request_timeout_secs: 1,
        ..SftpOptions::default()
    }
}

#[tokio::test]
async fn queued_write_replies_can_span_multiple_request_deadlines() {
    let server = TestServer::start(Behavior::SlowWrite).await;
    let ssh = server.connect().await;
    let session = ssh.open_sftp_with_options(short_deadline()).await.unwrap();
    let source = tempfile::NamedTempFile::new().unwrap();
    let data: Vec<u8> = (0..256 * 1024).map(|i| (i % 251) as u8).collect();
    fs::write(source.path(), &data).unwrap();

    upload_resumable(
        &session,
        source.path(),
        "/.partial",
        "/final",
        false,
        |_, _| Ok(()),
    )
    .await
    .unwrap();
    assert_eq!(server.files.lock().unwrap()["/final"], data);
}

#[tokio::test]
async fn a_lost_write_acknowledgement_times_out_while_later_replies_arrive() {
    let server = TestServer::start(Behavior::LostFirstWriteReply).await;
    let ssh = server.connect().await;
    let session = ssh.open_sftp_with_options(short_deadline()).await.unwrap();
    let mut file = session
        .open_with_flags("/.partial", OpenFlags::CREATE | OpenFlags::WRITE)
        .await
        .unwrap();
    for _ in 0..16 {
        file.write_all(&[42]).await.unwrap();
    }
    // The server acknowledges one later WRITE every 125ms for almost two seconds.
    let error = tokio::time::timeout(Duration::from_millis(1750), file.flush())
        .await
        .expect("later WRITE replies hid the missing acknowledgement")
        .unwrap_err();
    assert_eq!(error.kind(), ErrorKind::TimedOut);
    assert!(server.files.lock().unwrap()["/.partial"].len() > 1);
}

#[tokio::test]
async fn resume_verification_does_not_queue_extra_reads_ahead_of_lstat() {
    let server = TestServer::start(Behavior::SlowRead).await;
    let ssh = server.connect().await;
    let session = ssh.open_sftp_with_options(short_deadline()).await.unwrap();
    let source = tempfile::NamedTempFile::new().unwrap();
    let data: Vec<u8> = (0..512 * 1024).map(|i| (i % 251) as u8).collect();
    fs::write(source.path(), &data).unwrap();
    server
        .files
        .lock()
        .unwrap()
        .insert("/.partial".into(), data[..256 * 1024].to_vec());

    upload_resumable(
        &session,
        source.path(),
        "/.partial",
        "/final",
        true,
        |_, _| Ok(()),
    )
    .await
    .unwrap();
    assert_eq!(server.files.lock().unwrap()["/final"], data);
}

#[tokio::test]
async fn positional_reads_handle_short_replies_and_preserve_the_stream_cursor() {
    // This fixture returns at most one byte per READ before offset sixteen.
    let server = TestServer::start(Behavior::StallLastPrefetchedRead).await;
    let ssh = server.connect().await;
    let session = ssh.open_sftp().await.unwrap();
    let mut file = session.open("/hello.bin").await.unwrap();
    file.seek(SeekFrom::Start(3)).await.unwrap();
    let mut part = [0; 3];
    file.read_exact_at(0, &mut part).await.unwrap();
    assert_eq!(&part, b"hel");
    assert_eq!(file.read_u8().await.unwrap(), b'l');
    let error = file.read_exact_at(7, &mut part).await.unwrap_err();
    assert_eq!(error.kind(), ErrorKind::UnexpectedEof);
}
