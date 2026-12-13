#[path = "support/sftp_server.rs"]
mod support;

use iterm_core::sftp::{SftpOptions, UploadLayout, protocol::OpenFlags};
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
    let source = tempfile::NamedTempFile::new().unwrap();
    let data: Vec<u8> = (0..256 * 1024).map(|i| (i % 251) as u8).collect();
    fs::write(source.path(), &data).unwrap();

    ssh.open_upload_with_options(short_deadline())
        .await
        .unwrap()
        .upload_resumable(
            source.path(),
            "/.partial",
            "/final",
            UploadLayout::CURRENT,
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
    let source = tempfile::NamedTempFile::new().unwrap();
    let data: Vec<u8> = (0..512 * 1024).map(|i| (i % 251) as u8).collect();
    fs::write(source.path(), &data).unwrap();
    server
        .files
        .lock()
        .unwrap()
        .insert("/.partial".into(), data[..256 * 1024].to_vec());

    ssh.open_upload_with_options(short_deadline())
        .await
        .unwrap()
        .upload_resumable(
            source.path(),
            "/.partial",
            "/final",
            UploadLayout::CURRENT,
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
    let source = tempfile::NamedTempFile::new().unwrap();
    let data = b"abcdefghij";
    fs::write(source.path(), data).unwrap();
    server
        .files
        .lock()
        .unwrap()
        .insert("/.partial".into(), data[..7].to_vec());
    let mut reports = Vec::new();
    ssh.open_upload()
        .await
        .unwrap()
        .upload_resumable(
            source.path(),
            "/.partial",
            "/final",
            UploadLayout::CURRENT,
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
    // The server drops the reply to the second WRITE of either layout.
    for (layout, block) in [(UploadLayout::V1, 8192), (UploadLayout::V2, 32 * 1024)] {
        let server = TestServer::start(Behavior::LostWindowWriteReply).await;
        let ssh = server.connect().await;
        let source = tempfile::NamedTempFile::new().unwrap();
        fs::write(source.path(), vec![42; 256 * 1024]).unwrap();
        let mut confirmed = 0;
        let result = tokio::time::timeout(
            Duration::from_secs(3),
            ssh.open_upload_with_options(short_deadline())
                .await
                .unwrap()
                .upload_resumable(
                    source.path(),
                    "/.partial",
                    "/final",
                    layout,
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
        assert_eq!(confirmed, block, "{layout:?}");
        let files = server.files.lock().unwrap();
        assert!(files["/.partial"].len() > confirmed as usize);
        assert!(!files.contains_key("/final"));
    }
}

#[tokio::test]
async fn cancelling_an_upload_retires_its_channel_and_never_publishes() {
    let server = TestServer::start(Behavior::DelayedFileOpen).await;
    let ssh = server.connect().await;
    let session = ssh.open_upload().await.unwrap();
    let source = tempfile::NamedTempFile::new().unwrap();
    fs::write(source.path(), b"data").unwrap();
    let mut upload = Box::pin(session.upload_resumable(
        source.path(),
        "/.partial",
        "/final",
        UploadLayout::CURRENT,
        false,
        |_, _| Ok(()),
    ));
    tokio::select! {
        result = &mut upload => panic!("upload returned before OPEN reply: {result:?}"),
        () = server.file_open_started.notified() => {}
    }
    // Dropping the transfer future is the only way to cancel it: the session
    // moved into it, so no other handle can keep the channel alive.
    drop(upload);
    server.allow_file_open.notify_one();
    // The SSH connection itself stays usable for a fresh upload channel.
    // (Avoid OPEN here: this server holds every OPEN until notified.)
    let fresh = ssh.open_upload().await.unwrap();
    fresh.canonicalize(b"/").await.unwrap();
    assert!(!server.files.lock().unwrap().contains_key("/final"));
}
