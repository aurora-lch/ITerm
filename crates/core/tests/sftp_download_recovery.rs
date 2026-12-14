#[path = "support/sftp_server.rs"]
mod support;

use std::{fs, io, time::Duration};

use iterm_core::sftp::{SftpOptions, TransferError, download_to_file_with_progress};
use support::{Behavior, TestServer};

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
            // The fixture answers one READ per 125 ms in order; keep the
            // read-ahead's queueing delay inside the 1 s request deadline.
            max_concurrent_reads: 4,
            ..Default::default()
        })
        .await
        .unwrap();
    let mut file = channel.open("/large").await.unwrap();
    file.read_exact(&mut vec![0u8; 300 * 1024]).await.unwrap();
    assert_eq!(file.metadata().await.unwrap().size, Some(size as u64));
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
