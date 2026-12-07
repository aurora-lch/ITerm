#[path = "support/sftp_server.rs"]
mod support;

use iterm_core::sftp::{SftpOptions, protocol::OpenFlags, upload_resumable};
use std::{fs, io::ErrorKind, time::Duration};
use support::{Behavior, TestServer};
use tokio::io::AsyncWriteExt;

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
async fn upload_resume_verifies_short_read_replies_before_appending() {
    let server = TestServer::start(Behavior::StallLastPrefetchedRead).await;
    let ssh = server.connect().await;
    let session = ssh.open_sftp().await.unwrap();
    let source = tempfile::NamedTempFile::new().unwrap();
    let data = b"abcdefghij";
    fs::write(source.path(), data).unwrap();
    server
        .files
        .lock()
        .unwrap()
        .insert("/.partial".into(), data[..7].to_vec());
    let mut reports = Vec::new();
    upload_resumable(
        &session,
        source.path(),
        "/.partial",
        "/final",
        true,
        |done, _| {
            reports.push(done);
            Ok(())
        },
    )
    .await
    .unwrap();
    assert_eq!(reports, [7, 10]);
    assert_eq!(server.files.lock().unwrap()["/final"], data);
}

#[tokio::test]
async fn missing_window_reply_never_counts_later_writes_or_publishes() {
    let server = TestServer::start(Behavior::LostWindowWriteReply).await;
    let ssh = server.connect().await;
    let session = ssh.open_sftp_with_options(short_deadline()).await.unwrap();
    let source = tempfile::NamedTempFile::new().unwrap();
    fs::write(source.path(), vec![42; 256 * 1024]).unwrap();
    let mut confirmed = 0;
    let result = tokio::time::timeout(
        Duration::from_secs(3),
        upload_resumable(
            &session,
            source.path(),
            "/.partial",
            "/final",
            false,
            |done, _| {
                confirmed = done;
                Ok(())
            },
        ),
    )
    .await
    .unwrap();
    assert!(matches!(
        result,
        Err(iterm_core::sftp::TransferError::Sftp(
            iterm_core::sftp::SftpError::Timeout
        ))
    ));
    assert_eq!(confirmed, 8192);
    let files = server.files.lock().unwrap();
    assert!(files["/.partial"].len() > confirmed as usize);
    assert!(!files.contains_key("/final"));
}

#[tokio::test]
async fn closing_the_filesystem_session_cancels_its_resumable_upload() {
    let server = TestServer::start(Behavior::DelayedFileOpen).await;
    let ssh = server.connect().await;
    let session = ssh.open_sftp().await.unwrap();
    let source = tempfile::NamedTempFile::new().unwrap();
    fs::write(source.path(), b"data").unwrap();
    let upload = upload_resumable(
        &session,
        source.path(),
        "/.partial",
        "/final",
        false,
        |_, _| Ok(()),
    );
    tokio::pin!(upload);
    tokio::select! {
        result = &mut upload => panic!("upload returned before OPEN reply: {result:?}"),
        () = server.file_open_started.notified() => {}
    }
    session.close().await.unwrap();
    assert!(
        tokio::time::timeout(Duration::from_secs(2), upload)
            .await
            .unwrap()
            .is_err()
    );
    server.allow_file_open.notify_one();
    assert!(!server.files.lock().unwrap().contains_key("/final"));
}
