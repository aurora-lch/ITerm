#[path = "support/sftp_server.rs"]
mod support;

use std::{
    fs, io,
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

use iterm_core::sftp::{
    SftpOptions, TransferError, download_to_file_with_pause, download_to_file_with_progress,
};
use support::{Behavior, TestServer};
use tokio::io::AsyncWriteExt;

#[tokio::test]
async fn premature_eof_after_remote_truncation_is_an_error() {
    let server = TestServer::start(Behavior::Normal).await;
    let size = 4 * 1024 * 1024;
    server
        .files
        .lock()
        .unwrap()
        .insert("/large".into(), vec![7; size]);
    let ssh = server.connect().await;
    let channel = ssh.open_sftp().await.unwrap();
    let output = tempfile::NamedTempFile::new().unwrap();
    let file = tokio::fs::File::create(output.path()).await.unwrap();
    let mut truncated = false;
    let result = download_to_file_with_progress(&channel, "/large", file, |done, total| {
        assert_eq!(total, Some(size as u64));
        if done > 0 && !truncated {
            server
                .files
                .lock()
                .unwrap()
                .get_mut("/large")
                .unwrap()
                .truncate(512 * 1024);
            truncated = true;
        }
    })
    .await;
    assert!(truncated);
    assert!(result.is_err(), "truncated download accepted: {result:?}");
}

#[tokio::test]
async fn resume_rejects_a_same_length_rewrite_of_the_delivered_prefix() {
    for coalesced in [false, true] {
        let server = TestServer::start(Behavior::Normal).await;
        let size = 2 * 1024 * 1024;
        server
            .files
            .lock()
            .unwrap()
            .insert("/large".into(), vec![b'A'; size]);
        let ssh = server.connect().await;
        let channel = ssh.open_sftp().await.unwrap();
        let output = tempfile::NamedTempFile::new().unwrap();
        let file = tokio::fs::File::create(output.path()).await.unwrap();
        let (pause, paused) = tokio::sync::watch::channel(false);
        let mut observed = paused.clone();
        let mut first = true;
        let rewrite = || server.files.lock().unwrap().get_mut("/large").unwrap()[0] = b'B';
        let download = download_to_file_with_pause(
            &channel,
            "/large",
            file,
            |done, _| {
                if done >= 512 * 1024 && first {
                    first = false;
                    pause.send_replace(true);
                    if coalesced {
                        rewrite();
                        pause.send_replace(false);
                    }
                }
            },
            paused,
        );
        tokio::pin!(download);
        if !coalesced {
            tokio::select! {
                result = &mut download => panic!("finished before pause: {result:?}"),
                stopped = observed.wait_for(|value| *value) => { drop(stopped.unwrap()); }
            }
            assert!(
                tokio::time::timeout(Duration::from_millis(20), &mut download)
                    .await
                    .is_err()
            );
            rewrite();
            pause.send_replace(false);
        }
        let result = download.await;
        assert!(
            matches!(result, Err(TransferError::Io(ref error)) if error.kind() == io::ErrorKind::InvalidData),
            "accepted stale prefix: {result:?}"
        );
    }
}

#[tokio::test]
async fn resume_refetches_the_unwritten_suffix_and_preserves_the_destination_position() {
    let server = TestServer::start(Behavior::MissingFileSize).await;
    server
        .files
        .lock()
        .unwrap()
        .insert("/large".into(), vec![b'A'; 512 * 1024]);
    let ssh = server.connect().await;
    let channel = ssh.open_sftp().await.unwrap();
    let output = tempfile::NamedTempFile::new().unwrap();
    let mut file = tokio::fs::File::create(output.path()).await.unwrap();
    file.write_all(b"header").await.unwrap();
    let (pause, paused) = tokio::sync::watch::channel(false);
    let mut observed = paused.clone();
    let offset = AtomicU64::new(0);
    let download = download_to_file_with_pause(
        &channel,
        "/large",
        file,
        |done, total| {
            assert_eq!(total, None);
            if done > 0 && offset.load(Ordering::Relaxed) == 0 {
                offset.store(done, Ordering::Relaxed);
                pause.send_replace(true);
            }
        },
        paused,
    );
    tokio::pin!(download);
    tokio::select! {
        result = &mut download => panic!("finished before pause: {result:?}"),
        stopped = observed.wait_for(|value| *value) => { drop(stopped.unwrap()); }
    }
    let expected = {
        let mut files = server.files.lock().unwrap();
        let source = files.get_mut("/large").unwrap();
        source[offset.load(Ordering::Relaxed) as usize..].fill(b'B');
        [b"header".as_slice(), source].concat()
    };
    pause.send_replace(false);
    assert_eq!(download.await.unwrap(), 512 * 1024);
    let saved = fs::read(output.path()).unwrap();
    assert!(
        saved == expected,
        "resumed download used prefetched bytes from before the pause"
    );
}

#[tokio::test]
async fn pause_interrupts_an_outstanding_read_and_running_downloads_still_time_out() {
    let server = TestServer::start(Behavior::SilentRead).await;
    let ssh = server.connect().await;
    let channel = ssh
        .open_sftp_with_options(SftpOptions {
            request_timeout_secs: 1,
            ..Default::default()
        })
        .await
        .unwrap();
    let output = tempfile::NamedTempFile::new().unwrap();
    let file = tokio::fs::File::create(output.path()).await.unwrap();
    let (pause, paused) = tokio::sync::watch::channel(false);
    let download = download_to_file_with_pause(
        &channel,
        "/hello.bin",
        file,
        |done, _| assert_eq!(done, 0),
        paused,
    );
    tokio::pin!(download);
    tokio::select! {
        result = &mut download => panic!("finished before read: {result:?}"),
        _ = server.read_started.notified() => {}
    }
    pause.send_replace(true);
    assert!(
        tokio::time::timeout(Duration::from_millis(2400), &mut download)
            .await
            .is_err(),
        "download expired while paused"
    );
    pause.send_replace(false);
    let result = tokio::time::timeout(Duration::from_secs(5), download)
        .await
        .unwrap();
    assert!(
        matches!(result, Err(TransferError::Io(ref err)) if err.kind() == io::ErrorKind::TimedOut),
        "expected resumed read timeout: {result:?}"
    );
}

#[tokio::test]
async fn paused_inflight_read_reports_no_bytes_before_resume() {
    let server = TestServer::start(Behavior::SlowRead).await;
    let ssh = server.connect().await;
    let channel = ssh.open_sftp().await.unwrap();
    let output = tempfile::NamedTempFile::new().unwrap();
    let file = tokio::fs::File::create(output.path()).await.unwrap();
    let (pause, paused) = tokio::sync::watch::channel(false);
    let reported = AtomicU64::new(0);
    let start = tokio::sync::Notify::new();
    let download = download_to_file_with_pause(
        &channel,
        "/hello.bin",
        file,
        |done, _| {
            reported.store(done, Ordering::Relaxed);
            if done == 0 {
                start.notify_one()
            }
        },
        paused,
    );
    tokio::pin!(download);
    tokio::select! {
        result = &mut download => panic!("finished before pause: {result:?}"),
        _ = start.notified() => {}
    }
    pause.send_replace(true);
    assert!(
        tokio::time::timeout(Duration::from_millis(300), &mut download)
            .await
            .is_err()
    );
    assert_eq!(reported.load(Ordering::Relaxed), 0);
    pause.send_replace(false);
    assert_eq!(download.await.unwrap(), 8);
}

#[tokio::test]
async fn metadata_check_while_prefetched_reads_are_draining_observes_progress() {
    use tokio::io::AsyncReadExt;

    let server = TestServer::start(Behavior::SlowRead).await;
    let size = 8 * 1024 * 1024;
    server
        .files
        .lock()
        .unwrap()
        .insert("/large".into(), vec![7; size]);
    let ssh = server.connect().await;
    let channel = ssh
        .open_sftp_with_options(SftpOptions {
            request_timeout_secs: 1,
            ..Default::default()
        })
        .await
        .unwrap();
    let mut file = channel.open("/large").await.unwrap();
    file.read_exact(&mut vec![0u8; 300 * 1024]).await.unwrap();
    assert_eq!(file.metadata().await.unwrap().size, Some(size as u64));
}

#[tokio::test]
async fn dropping_an_unpaused_controller_preserves_an_ordinary_download() {
    let server = TestServer::start(Behavior::Normal).await;
    let ssh = server.connect().await;
    let channel = ssh.open_sftp().await.unwrap();
    let output = tempfile::NamedTempFile::new().unwrap();
    let file = tokio::fs::File::create(output.path()).await.unwrap();
    let (control, paused) = tokio::sync::watch::channel(false);
    drop(control);
    let bytes = download_to_file_with_pause(&channel, "/hello.bin", file, |_, _| {}, paused)
        .await
        .unwrap();
    assert_eq!(bytes, 8);
    assert_eq!(fs::read(output.path()).unwrap(), b"hello\0\xff\xfe");
}

#[tokio::test]
async fn changed_modification_time_rejects_a_same_size_file_at_completion() {
    use std::time::UNIX_EPOCH;
    let root = tempfile::tempdir().unwrap();
    let remote = root.path().join("archive");
    fs::write(&remote, vec![42u8; 512 * 1024]).unwrap();
    let server = TestServer::start_filesystem(root.path()).await;
    let ssh = server.connect().await;
    let channel = ssh.open_sftp().await.unwrap();
    let output = tempfile::NamedTempFile::new().unwrap();
    let file = tokio::fs::File::create(output.path()).await.unwrap();
    let mut touched = false;
    let result = download_to_file_with_progress(&channel, "/archive", file, |done, _| {
        if done > 0 && !touched {
            fs::File::options()
                .write(true)
                .open(&remote)
                .unwrap()
                .set_modified(UNIX_EPOCH + Duration::from_secs(1_000_000_000))
                .unwrap();
            touched = true;
        }
    })
    .await;
    assert!(touched);
    assert!(
        matches!(result, Err(TransferError::Io(ref error)) if error.kind() == io::ErrorKind::InvalidData),
        "accepted a changed file: {result:?}"
    );
}

#[tokio::test]
async fn timeout_fetching_the_initial_size_fails_an_otherwise_readable_download() {
    let server = TestServer::start(Behavior::MissingFstatReply).await;
    let ssh = server.connect().await;
    let channel = ssh
        .open_sftp_with_options(SftpOptions {
            request_timeout_secs: 1,
            ..Default::default()
        })
        .await
        .unwrap();
    let output = tempfile::NamedTempFile::new().unwrap();
    let file = tokio::fs::File::create(output.path()).await.unwrap();
    let result = download_to_file_with_progress(&channel, "/hello.bin", file, |_, _| {}).await;
    assert!(
        matches!(result, Err(TransferError::Io(ref error)) if error.kind() == io::ErrorKind::TimedOut),
        "metadata timeout was lost: {result:?}"
    );
    assert_eq!(fs::metadata(output.path()).unwrap().len(), 0);
}

#[tokio::test]
async fn unsupported_fstat_still_allows_downloading_with_unknown_size() {
    let server = TestServer::start(Behavior::UnsupportedFstat).await;
    let ssh = server.connect().await;
    let channel = ssh.open_sftp().await.unwrap();
    let output = tempfile::NamedTempFile::new().unwrap();
    let file = tokio::fs::File::create(output.path()).await.unwrap();
    let count = download_to_file_with_progress(&channel, "/hello.bin", file, |_, total| {
        assert_eq!(total, None)
    })
    .await
    .unwrap();
    assert_eq!(count, 8);
    assert_eq!(fs::read(output.path()).unwrap(), b"hello\0\xff\xfe");
}

#[tokio::test]
async fn a_pause_after_the_last_progress_report_holds_publication() {
    let server = TestServer::start(Behavior::SlowRead).await;
    let ssh = server.connect().await;
    let channel = ssh.open_sftp().await.unwrap();
    let output = tempfile::NamedTempFile::new().unwrap();
    let file = tokio::fs::File::create(output.path()).await.unwrap();
    let (control, paused) = tokio::sync::watch::channel(false);
    let last_chunk = tokio::sync::Notify::new();
    let download = download_to_file_with_pause(
        &channel,
        "/hello.bin",
        file,
        |n, _| {
            if n == 8 {
                last_chunk.notify_one();
            }
        },
        paused,
    );
    tokio::pin!(download);
    tokio::select! {
        result = &mut download => panic!("finished before last report: {result:?}"),
        _ = last_chunk.notified() => {}
    }
    // The first EOF arrives after 125 ms. Later prefetched EOF replies hold
    // the final metadata/close requests in the fixture's sequential queue.
    tokio::select! {
        result = &mut download => panic!("finished before pause: {result:?}"),
        _ = tokio::time::sleep(Duration::from_millis(300)) => {}
    }
    control.send_replace(true);
    assert!(
        tokio::time::timeout(Duration::from_secs(3), &mut download)
            .await
            .is_err(),
        "download was published while paused"
    );
    control.send_replace(false);
    assert_eq!(download.await.unwrap(), 8);
}

#[tokio::test]
async fn early_eof_with_unchanged_metadata_is_an_error() {
    let server = TestServer::start(Behavior::OverstatedFileSize).await;
    let ssh = server.connect().await;
    let channel = ssh.open_sftp().await.unwrap();
    let output = tempfile::NamedTempFile::new().unwrap();
    let file = tokio::fs::File::create(output.path()).await.unwrap();
    let result = download_to_file_with_progress(&channel, "/hello.bin", file, |_, total| {
        assert_eq!(total, Some(9))
    })
    .await;
    assert!(
        matches!(result, Err(TransferError::Io(ref error)) if error.kind() == io::ErrorKind::UnexpectedEof),
        "accepted an eight-byte download of a nine-byte file: {result:?}"
    );
}
