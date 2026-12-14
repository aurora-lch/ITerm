#[path = "support/sftp_server.rs"]
mod support;

use iterm_core::sftp::{UploadLayout, download_to_file_with_progress};
use std::{fs, io};
use support::{Behavior, TestServer};

#[tokio::test]
async fn interrupted_upload_resumes_on_another_connection_with_the_confirmed_offset() {
    // Reject writes anywhere but the current EOF, including rewriting an
    // already-present prefix with identical bytes on the second attempt.
    let server = TestServer::start(Behavior::AppendOnlyWrites).await;
    let ssh = server.connect().await;
    let input = tempfile::NamedTempFile::new().unwrap();
    let body: Vec<_> = (0..925_015).map(|i| (i % 251) as u8).collect();
    fs::write(input.path(), &body).unwrap();
    let mut first = Vec::new();
    assert!(
        ssh.open_upload()
            .await
            .unwrap()
            .upload_resumable(
                input.path(),
                "/.partial",
                "/final",
                UploadLayout::CURRENT,
                false,
                |n, total| {
                    assert_eq!(total, Some(body.len() as u64));
                    first.push(n);
                    if n > 0 {
                        return Err(io::Error::other("stop this attempt").into());
                    }
                    Ok(())
                }
            )
            .await
            .is_err()
    );
    let offset = *first.last().unwrap();
    assert_eq!(first[0], 0);
    assert!(offset > 0 && offset < body.len() as u64);
    assert_eq!(
        server.files.lock().unwrap()["/.partial"],
        body[..offset as usize]
    );
    assert!(!server.files.lock().unwrap().contains_key("/final"));
    ssh.disconnect().await.unwrap();

    let ssh = server.connect().await;
    let channel = ssh.open_sftp().await.unwrap();
    let mut resumed = Vec::new();
    assert_eq!(
        ssh.open_upload()
            .await
            .unwrap()
            .upload_resumable(
                input.path(),
                "/.partial",
                "/final",
                UploadLayout::CURRENT,
                true,
                |n, total| {
                    assert_eq!(total, Some(body.len() as u64));
                    resumed.push(n);
                    Ok(())
                }
            )
            .await
            .unwrap(),
        body.len() as u64
    );
    assert_eq!(resumed[0], offset);
    assert!(resumed.windows(2).all(|v| v[0] < v[1]));
    assert_eq!(resumed.last(), Some(&(body.len() as u64)));
    assert!(!server.files.lock().unwrap().contains_key("/.partial"));
    assert_eq!(server.files.lock().unwrap()["/final"], body);

    let out = tempfile::NamedTempFile::new().unwrap();
    let file = tokio::fs::File::create(out.path()).await.unwrap();
    let mut downloaded = Vec::new();
    let size = download_to_file_with_progress(&channel, "/final", file, |n, total| {
        assert_eq!(total, Some(body.len() as u64));
        downloaded.push(n);
    })
    .await
    .unwrap();
    assert_eq!(downloaded[0], 0);
    assert!(downloaded.len() > 2);
    assert!(downloaded.windows(2).all(|v| v[0] < v[1]));
    assert_eq!(downloaded.last(), Some(&size));
    assert_eq!(fs::read(out.path()).unwrap(), body);
}

#[tokio::test]
async fn new_upload_refuses_an_existing_partial_and_resume_rejects_invalid_boundaries() {
    let server = TestServer::start(Behavior::Normal).await;
    let ssh = server.connect().await;
    let input = tempfile::NamedTempFile::new().unwrap();
    fs::write(input.path(), b"abcdefgh").unwrap();
    for (resume, contents) in [(false, &b"ab"[..]), (true, b"ax"), (true, b"abcdefghi")] {
        server
            .files
            .lock()
            .unwrap()
            .insert("/.partial".into(), contents.to_vec());
        assert!(
            ssh.open_upload()
                .await
                .unwrap()
                .upload_resumable(
                    input.path(),
                    "/.partial",
                    "/final",
                    UploadLayout::CURRENT,
                    resume,
                    |_, _| panic!("unverified partial adopted")
                )
                .await
                .is_err()
        );
        assert_eq!(server.files.lock().unwrap()["/.partial"], contents);
        assert!(!server.files.lock().unwrap().contains_key("/final"));
    }
}

#[tokio::test]
async fn final_publication_preserves_a_destination_created_during_upload() {
    let server = TestServer::start(Behavior::Normal).await;
    let ssh = server.connect().await;
    let input = tempfile::NamedTempFile::new().unwrap();
    fs::write(input.path(), b"payload").unwrap();
    assert!(
        ssh.open_upload()
            .await
            .unwrap()
            .upload_resumable(
                input.path(),
                "/.partial",
                "/final",
                UploadLayout::CURRENT,
                false,
                |_, _| {
                    server
                        .files
                        .lock()
                        .unwrap()
                        .insert("/final".into(), b"other writer".to_vec());
                    Ok(())
                }
            )
            .await
            .is_err()
    );
    assert_eq!(server.files.lock().unwrap()["/final"], b"other writer");
    assert_eq!(server.files.lock().unwrap()["/.partial"], b"payload");
}

#[tokio::test]
async fn an_existing_destination_is_refused_before_any_progress() {
    use iterm_core::sftp::{TransferError, UploadStart};
    let server = TestServer::start(Behavior::Normal).await;
    let ssh = server.connect().await;
    let input = tempfile::NamedTempFile::new().unwrap();
    fs::write(input.path(), b"payload").unwrap();
    server
        .files
        .lock()
        .unwrap()
        .insert("/final".into(), b"existing".to_vec());
    for start in [
        UploadStart::Create,
        UploadStart::Resume,
        UploadStart::FromCheckpoint(3),
    ] {
        if !matches!(start, UploadStart::Create) {
            server
                .files
                .lock()
                .unwrap()
                .insert("/.partial".into(), b"pay".to_vec());
        }
        let result = ssh
            .open_upload()
            .await
            .unwrap()
            .upload_resumable(
                input.path(),
                "/.partial",
                "/final",
                UploadLayout::CURRENT,
                start,
                |_, _| panic!("no progress may be reported for an existing destination"),
            )
            .await;
        assert!(
            matches!(&result, Err(TransferError::Io(error)) if error.kind() == io::ErrorKind::AlreadyExists),
            "{start:?}: {result:?}"
        );
        let files = server.files.lock().unwrap();
        assert_eq!(files["/final"], b"existing");
        // A partial created by the refused attempt is removed again; an
        // existing partial is left for its task.
        match start {
            UploadStart::Create => assert!(!files.contains_key("/.partial")),
            _ => assert_eq!(files["/.partial"], b"pay"),
        }
    }
}

#[tokio::test]
async fn unacknowledged_writes_and_close_leave_final_name_unpublished() {
    for behavior in [Behavior::RejectWrite, Behavior::RejectClose] {
        let server = TestServer::start(behavior).await;
        let ssh = server.connect().await;
        let input = tempfile::NamedTempFile::new().unwrap();
        fs::write(input.path(), b"payload").unwrap();
        assert!(
            ssh.open_upload()
                .await
                .unwrap()
                .upload_resumable(
                    input.path(),
                    "/.partial",
                    "/final",
                    UploadLayout::CURRENT,
                    false,
                    |_, _| Ok(())
                )
                .await
                .is_err()
        );
        assert!(!server.files.lock().unwrap().contains_key("/final"));
    }
}

#[cfg(unix)]
#[tokio::test]
async fn resume_rejects_a_symlink_even_if_its_target_matches() {
    let root = tempfile::tempdir().unwrap();
    fs::write(root.path().join("target"), b"prefix").unwrap();
    std::os::unix::fs::symlink("target", root.path().join(".partial")).unwrap();
    let server = TestServer::start_filesystem(root.path()).await;
    let ssh = server.connect().await;
    let input = tempfile::NamedTempFile::new().unwrap();
    fs::write(input.path(), b"prefix and more").unwrap();
    assert!(
        ssh.open_upload()
            .await
            .unwrap()
            .upload_resumable(
                input.path(),
                "/.partial",
                "/final",
                UploadLayout::CURRENT,
                true,
                |_, _| panic!("symlink adopted")
            )
            .await
            .is_err()
    );
    assert_eq!(fs::read(root.path().join("target")).unwrap(), b"prefix");
    assert!(!root.path().join("final").exists());
}

#[tokio::test]
async fn unknown_download_size_still_reports_progress_and_zero_length() {
    let server = TestServer::start(Behavior::MissingFileSize).await;
    let ssh = server.connect().await;
    let channel = ssh.open_sftp().await.unwrap();
    let output = tempfile::NamedTempFile::new().unwrap();
    for (name, expected) in [("/empty", &b""[..]), ("/hello.bin", b"hello\0\xff\xfe")] {
        let file = tokio::fs::File::create(output.path()).await.unwrap();
        let mut counts = Vec::new();
        assert_eq!(
            download_to_file_with_progress(&channel, name, file, |count, size| {
                assert_eq!(size, None);
                counts.push(count);
            })
            .await
            .unwrap(),
            expected.len() as u64
        );
        assert_eq!(counts.first(), Some(&0));
        assert_eq!(counts.last(), Some(&(expected.len() as u64)));
        assert_eq!(fs::read(output.path()).unwrap(), expected);
    }
}

#[tokio::test]
async fn complete_partial_is_published_and_missing_partial_cannot_claim_a_final_file() {
    let server = TestServer::start(Behavior::AppendOnlyWrites).await;
    let ssh = server.connect().await;
    let source = tempfile::NamedTempFile::new().unwrap();
    fs::write(source.path(), b"ready").unwrap();
    server
        .files
        .lock()
        .unwrap()
        .insert("/.ready".into(), b"ready".to_vec());
    let mut progress = Vec::new();
    assert_eq!(
        ssh.open_upload()
            .await
            .unwrap()
            .upload_resumable(
                source.path(),
                "/.ready",
                "/final",
                UploadLayout::CURRENT,
                true,
                |n, _| {
                    progress.push(n);
                    Ok(())
                }
            )
            .await
            .unwrap(),
        5
    );
    assert_eq!(progress, [5]);
    assert!(
        ssh.open_upload()
            .await
            .unwrap()
            .upload_resumable(
                source.path(),
                "/.ready",
                "/final",
                UploadLayout::CURRENT,
                true,
                |_, _| panic!("claimed uncertain publication")
            )
            .await
            .is_err()
    );
    assert_eq!(server.files.lock().unwrap()["/final"], b"ready");
    assert!(!server.files.lock().unwrap().contains_key("/.ready"));
}

#[tokio::test]
async fn changed_source_after_last_acknowledgement_is_never_published() {
    let server = TestServer::start(Behavior::Normal).await;
    let ssh = server.connect().await;
    let source = tempfile::NamedTempFile::new().unwrap();
    fs::write(source.path(), b"before").unwrap();
    assert!(
        ssh.open_upload()
            .await
            .unwrap()
            .upload_resumable(
                source.path(),
                "/.partial",
                "/final",
                UploadLayout::CURRENT,
                false,
                |done, _| {
                    if done > 0 {
                        fs::write(source.path(), b"changed length")?;
                    }
                    Ok(())
                }
            )
            .await
            .is_err()
    );
    assert!(!server.files.lock().unwrap().contains_key("/final"));
    assert_eq!(server.files.lock().unwrap()["/.partial"], b"before");
}

#[tokio::test]
async fn explicit_discard_only_removes_a_matching_regular_partial() {
    let root = tempfile::tempdir().unwrap();
    let server = TestServer::start_filesystem(root.path()).await;
    let ssh = server.connect().await;
    let source = tempfile::NamedTempFile::new().unwrap();
    fs::write(source.path(), b"contents").unwrap();
    let staged = root.path().join(".partial");
    fs::write(&staged, b"wrong").unwrap();
    assert!(
        ssh.open_upload()
            .await
            .unwrap()
            .verify_and_remove_partial(source.path(), "/.partial", UploadLayout::CURRENT, 8, None)
            .await
            .is_err()
    );
    assert_eq!(fs::read(&staged).unwrap(), b"wrong");
    fs::write(&staged, b"cont").unwrap();
    ssh.open_upload()
        .await
        .unwrap()
        .verify_and_remove_partial(source.path(), "/.partial", UploadLayout::CURRENT, 8, None)
        .await
        .unwrap();
    assert!(!staged.exists());
}

#[tokio::test]
async fn upload_reports_write_acks_and_syncs_once_before_publication() {
    use std::sync::atomic::Ordering;
    for behavior in [Behavior::TrackFsync, Behavior::RejectFsync] {
        let server = TestServer::start(behavior).await;
        let ssh = server.connect().await;
        let source = tempfile::NamedTempFile::new().unwrap();
        let data = vec![19; 1024 * 1024 + 13];
        fs::write(source.path(), &data).unwrap();
        let mut reports = Vec::new();
        let result = ssh
            .open_upload()
            .await
            .unwrap()
            .upload_resumable(
                source.path(),
                "/.partial",
                "/final",
                UploadLayout::CURRENT,
                false,
                |done, _| {
                    assert_eq!(server.fsyncs.load(Ordering::Relaxed), 0);
                    assert!(server.files.lock().unwrap()["/.partial"].len() >= done as usize);
                    reports.push(done);
                    Ok(())
                },
            )
            .await;
        assert_eq!(reports.first(), Some(&0));
        assert_eq!(reports.last(), Some(&(data.len() as u64)));
        assert!(
            reports
                .windows(2)
                .all(|pair| pair[1] > pair[0] && pair[1] - pair[0] < 256 * 1024)
        );
        assert_eq!(server.fsyncs.load(Ordering::Relaxed), 1);
        let files = server.files.lock().unwrap();
        match behavior {
            Behavior::TrackFsync => {
                assert_eq!(result.unwrap(), data.len() as u64);
                assert_eq!(files["/final"], data);
            }
            _ => {
                assert!(result.is_err());
                assert!(!files.contains_key("/final"));
                assert_eq!(files["/.partial"], data);
            }
        }
    }
}
