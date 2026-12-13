use std::fs;

use super::{
    server::{DEADLINE, TestServer},
    transfer_tests::start,
};
use tokio::time::timeout;

#[tokio::test]
async fn prepared_uploads_cannot_be_claimed_by_another_server() {
    let local = tempfile::tempdir().unwrap();
    let a = TestServer::start(super::server::Behavior::Normal).await;
    let b = TestServer::start(super::server::Behavior::Normal).await;
    let (_session_a, origin) = start(&a).await;
    let (_session_b, other) = start(&b).await;
    let (_second_session, same_account) = start(&a).await;

    for (name, queued) in [("single", false), ("queued", true)] {
        let source = local.path().join(name);
        fs::write(&source, b"original").unwrap();
        let lease = if queued {
            origin
                .reserve_batch(vec![source.clone()], "/")
                .pop()
                .unwrap()
                .unwrap()
        } else {
            origin.reserve_upload(source.clone(), "/", None).unwrap()
        };
        let id = lease.pending().id;
        let (_tx, command) = tokio::sync::oneshot::channel();
        let result = other
            .upload_task(
                source.clone(),
                "/".into(),
                None,
                |_, _| {},
                command,
                Some(lease),
            )
            .await;
        assert!(result.is_err(), "wrong server accepted upload: {result:?}");
        let path = format!("/{name}");
        assert!(!b.files.lock().unwrap().contains_key(&path));
        assert!(other.pending_uploads().await.unwrap().is_empty());
        let saved = origin.claim_upload(id).unwrap();
        assert_eq!(saved.pending().completed, 0);
        let (_tx, command) = tokio::sync::oneshot::channel();
        same_account
            .upload_task(source, "/".into(), None, |_, _| {}, command, Some(saved))
            .await
            .unwrap();
        assert_eq!(a.files.lock().unwrap()[&path], b"original");
        assert!(origin.pending_uploads().await.unwrap().is_empty());
    }
}

#[tokio::test]
async fn files_reject_an_endpoint_that_does_not_match_the_authenticated_connection() {
    let server = TestServer::start(super::server::Behavior::Normal).await;
    let (manager, files) = start(&server).await;
    let config = server.config();
    for (host, port, username) in [
        ("other", config.port, "tester"),
        ("127.0.0.1", config.port - 1, "tester"),
        ("127.0.0.1", config.port, "other"),
    ] {
        assert!(
            super::FilesBackend::open(
                host.into(),
                port,
                username.into(),
                files.connection.clone(),
                &manager
            )
            .await
            .is_err()
        );
    }
}

#[tokio::test]
async fn stopping_an_upload_during_publication_reports_its_final_outcome() {
    for command in [super::UploadCommand::Remove, super::UploadCommand::Pause] {
        timeout(DEADLINE, async {
            let server = TestServer::start(super::server::Behavior::Normal).await;
            let (_session, mut files) = start(&server).await;
            let local = tempfile::tempdir().unwrap();
            files.uploads.directory = Some(local.path().join("journal"));
            let source = local.path().join("published.bin");
            fs::write(&source, b"finished").unwrap();
            let (remove, removed) = tokio::sync::oneshot::channel();
            let mut remove = Some(remove);
            let result = files
                .upload_task(
                    source,
                    "/".into(),
                    None,
                    |done, total| {
                        if Some(done) == total {
                            remove.take().unwrap().send(command).unwrap();
                        }
                    },
                    removed,
                    None,
                )
                .await
                .unwrap();
            assert_eq!(result, Some(8));
            assert_eq!(server.files.lock().unwrap()["/published.bin"], b"finished");
            assert!(files.pending_uploads().await.unwrap().is_empty());
        })
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn pausing_saves_the_latest_acknowledged_offset() {
    timeout(DEADLINE, async {
        let remote = tempfile::tempdir().unwrap();
        let local = tempfile::tempdir().unwrap();
        let server = TestServer::start_filesystem(remote.path()).await;
        let (_session, mut files) = start(&server).await;
        files.uploads.directory = Some(local.path().join("journal"));
        let source = local.path().join("paused.bin");
        let contents: Vec<u8> = (0..1024 * 1024).map(|i| (i % 251) as u8).collect();
        fs::write(&source, &contents).unwrap();
        let (pause, command) = tokio::sync::oneshot::channel();
        let mut pause = Some(pause);
        let mut acknowledged = 0;
        let result = files
            .upload_task(
                source.clone(),
                "/".into(),
                None,
                |bytes, _| {
                    acknowledged = bytes;
                    if bytes >= 32 * 1024
                        && let Some(pause) = pause.take()
                    {
                        pause.send(super::UploadCommand::Pause).unwrap();
                    }
                },
                command,
                None,
            )
            .await
            .unwrap();
        assert_eq!(result, None);
        assert!((32 * 1024..contents.len() as u64).contains(&acknowledged));
        assert_eq!(
            files.pending_uploads().await.unwrap()[0].completed,
            acknowledged
        );
        assert!(!remote.path().join("paused.bin").exists());
        files.upload(source, "/".into()).await.unwrap();
        assert_eq!(
            fs::read(remote.path().join("paused.bin")).unwrap(),
            contents
        );
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn reconnect_lists_and_resumes_an_interrupted_upload() {
    timeout(DEADLINE, async {
        let remote = tempfile::tempdir().unwrap();
        let local = tempfile::tempdir().unwrap();
        let store = local.path().join("journal");
        let server = TestServer::start_filesystem(remote.path()).await;
        let source = local.path().join("archive.bin");
        let content: Vec<u8> = (0..300_000).map(|i| (i % 251) as u8).collect();
        fs::write(&source, &content).unwrap();
        let (session, mut files) = start(&server).await;
        files.uploads.directory = Some(store.clone());
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let mut stop = Some(stop);
        let mut upload =
            Box::pin(
                files.upload_with_progress(source.clone(), "/".into(), |done, _| {
                    if done > 0
                        && done < content.len() as u64
                        && let Some(stop) = stop.take()
                    {
                        let _ = stop.send(());
                    }
                }),
            );
        tokio::select! {
            biased;
            _ = stopped => {}
            result = &mut upload => panic!("expected interruption: {result:?}")
        }
        assert!(!remote.path().join("archive.bin").exists());
        let checkpoint = files.pending_uploads().await.unwrap().pop().unwrap();
        assert!(files.forget_upload(checkpoint.id).await.is_err());
        assert!(files.upload(source.clone(), "/".into()).await.is_err());
        drop(upload);
        drop(files);
        drop(session);
        let (_session, mut files) = start(&server).await;
        files.uploads.directory = Some(store);
        let pending = files.pending_uploads().await.unwrap().pop().unwrap();
        assert_eq!(pending.local, source);
        assert_eq!(pending.directory, "/");
        assert_eq!(pending.total, content.len() as u64);
        assert!(pending.completed > 0);
        let mut reports = Vec::new();
        let count = files
            .upload_with_progress(source, pending.directory, |done, total| {
                reports.push((done, total))
            })
            .await
            .unwrap();
        assert!(reports[0].0 > 0);
        assert_eq!(reports.last(), Some(&(count, Some(count))));
        assert_eq!(
            fs::read(remote.path().join("archive.bin")).unwrap(),
            content
        );
        assert!(files.pending_uploads().await.unwrap().is_empty());
        assert_eq!(fs::read_dir(remote.path()).unwrap().count(), 1);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn a_lost_publish_reply_preserves_the_destination_and_checkpoint() {
    timeout(DEADLINE, async {
        let remote = tempfile::tempdir().unwrap();
        let local = tempfile::tempdir().unwrap();
        let server = TestServer::start_filesystem(remote.path()).await;
        let (_session, mut files) = start(&server).await;
        files.uploads.directory = Some(local.path().join("journal"));
        let source = local.path().join("archive.bin");
        fs::write(&source, b"data").unwrap();
        let mut job = files
            .uploads
            .prepare(source.clone(), "/".into(), "archive.bin".into())
            .unwrap();
        job.record.owned = true;
        job.record.completed = 4;
        job.save().unwrap();
        drop(job);
        // The record could survive a crash just after RENAME. A same-size final
        // file alone cannot distinguish publication from an unrelated upload.
        fs::write(remote.path().join("archive.bin"), b"keep").unwrap();
        let error = files.upload(source.clone(), "/".into()).await.unwrap_err();
        assert!(error.contains("Check the remote file"), "{error}");
        assert_eq!(
            fs::read(remote.path().join("archive.bin")).unwrap(),
            b"keep"
        );
        let record = files.pending_uploads().await.unwrap().pop().unwrap();
        let mut other_key = files.clone();
        other_key.uploads.endpoint.host_key = "different key".into();
        assert!(other_key.pending_uploads().await.unwrap().is_empty());
        other_key.forget_upload(record.id).await.unwrap();
        assert_eq!(files.pending_uploads().await.unwrap().len(), 1);
        files.discard_upload(record.id).await.unwrap();
        assert!(files.pending_uploads().await.unwrap().is_empty());
        assert_eq!(
            fs::read(remote.path().join("archive.bin")).unwrap(),
            b"keep"
        );
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn changed_source_and_unacknowledged_partial_are_never_adopted() {
    timeout(DEADLINE, async {
        let remote = tempfile::tempdir().unwrap();
        let local = tempfile::tempdir().unwrap();
        let server = TestServer::start_filesystem(remote.path()).await;
        let (_session, mut files) = start(&server).await;
        files.uploads.directory = Some(local.path().join("journal"));
        let source = local.path().join("archive.bin");
        fs::write(&source, b"data").unwrap();
        let job = files
            .uploads
            .prepare(source.clone(), "/".into(), "archive.bin".into())
            .unwrap();
        let orphan = remote
            .path()
            .join(format!(".iterm-upload-{}.part", job.record.partial));
        drop(job);
        fs::write(&orphan, b"unacknowledged").unwrap();
        let different_source = local.path().join("other").join("archive.bin");
        fs::create_dir(different_source.parent().unwrap()).unwrap();
        fs::write(&different_source, b"data").unwrap();
        let error = files
            .upload(different_source, "/".into())
            .await
            .unwrap_err();
        assert!(error.contains("differs"), "{error}");
        assert!(!remote.path().join("archive.bin").exists());
        assert_eq!(files.upload(source, "/".into()).await.unwrap(), 4);
        assert_eq!(fs::read(&orphan).unwrap(), b"unacknowledged");
        assert_eq!(
            fs::read(remote.path().join("archive.bin")).unwrap(),
            b"data"
        );
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn discard_validates_partial_and_preserves_unrelated_files() {
    timeout(DEADLINE, async {
        let remote = tempfile::tempdir().unwrap();
        let local = tempfile::tempdir().unwrap();
        let server = TestServer::start_filesystem(remote.path()).await;
        let (_session, mut files) = start(&server).await;
        files.uploads.directory = Some(local.path().join("journal"));
        let source = local.path().join("archive.bin");
        fs::write(&source, b"data").unwrap();
        let mut job = files
            .uploads
            .prepare(source.clone(), "/".into(), "archive.bin".into())
            .unwrap();
        let id = job.record.pending().id;
        let partial = remote
            .path()
            .join(format!(".iterm-upload-{}.part", job.record.partial));
        fs::write(&partial, b"da").unwrap();
        job.record.owned = true;
        job.record.completed = 2;
        job.save().unwrap();
        drop(job);
        let final_path = remote.path().join("archive.bin");
        fs::write(&final_path, b"keep").unwrap();
        fs::write(&partial, b"zz").unwrap();
        assert!(files.discard_upload(id).await.is_err());
        assert_eq!(fs::read(&partial).unwrap(), b"zz");
        assert_eq!(files.pending_uploads().await.unwrap().len(), 1);
        fs::write(&partial, b"da").unwrap();
        files.discard_upload(id).await.unwrap();
        assert!(!partial.exists());
        assert_eq!(fs::read(&final_path).unwrap(), b"keep");
        assert!(files.pending_uploads().await.unwrap().is_empty());
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn pause_during_channel_open_keeps_the_upload_available() {
    timeout(DEADLINE, async {
        let server = TestServer::start(super::server::Behavior::DelayedOpen).await;
        let (manager, mut files) = start(&server).await;
        // The fixture parks channel opens after the shell has started. Open
        // the independent file tab first so its negotiation completes.
        let _terminal = manager
            .open_terminal(files.connection.id(), Default::default())
            .await
            .unwrap();
        let local = tempfile::tempdir().unwrap();
        files.uploads.directory = Some(local.path().join("journal"));
        let source = local.path().join("before-open.bin");
        fs::write(&source, b"data").unwrap();
        let mut upload = Box::pin(files.upload(source, "/".into()));
        tokio::select! {
            _ = server.open_started.notified() => (),
            result = &mut upload => panic!("expected an unacknowledged channel open: {result:?}"),
        }
        drop(upload);
        let pending = files.pending_uploads().await.unwrap().pop().unwrap();
        assert_eq!(pending.completed, 0);
        assert_eq!(pending.total, 4);
        assert!(
            server
                .files
                .lock()
                .unwrap()
                .keys()
                .all(|path| !path.contains(".iterm-upload-"))
        );
        files.forget_upload(pending.id).await.unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn relay_keeps_the_complete_download_across_a_failed_upload_and_reconnect() {
    timeout(DEADLINE, async {
        let source_server = TestServer::start(super::server::Behavior::Normal).await;
        let destination_server = TestServer::start(super::server::Behavior::Normal).await;
        // This is a valid remote name that cannot be used for a Windows temp file.
        let name = "CON.txt";
        let path = format!("/{name}");
        let data: Vec<u8> = (0..100_000).map(|i| (i % 251) as u8).collect();
        source_server
            .files
            .lock()
            .unwrap()
            .insert(path.clone(), data.clone());
        let (source_session, source) = start(&source_server).await;
        let (dest_session, target) = start(&destination_server).await;
        let entry = source
            .list("/".into())
            .await
            .unwrap()
            .1
            .into_iter()
            .find(|e| e.path == path)
            .unwrap();
        let staged = target
            .stage_remote_file(&source, entry, "/".into())
            .await
            .unwrap();
        assert_eq!(fs::read(&staged.local).unwrap(), data);
        assert!(!destination_server.files.lock().unwrap().contains_key(&path));
        drop(source_session);

        destination_server
            .files
            .lock()
            .unwrap()
            .insert(path.clone(), b"existing".to_vec());
        let (_sender, removed) = tokio::sync::oneshot::channel();
        assert!(
            target
                .upload_task(
                    staged.local.clone(),
                    staged.directory,
                    staged.relay_name,
                    |_, _| {},
                    removed,
                    None
                )
                .await
                .is_err()
        );
        assert_eq!(destination_server.files.lock().unwrap()[&path], b"existing");
        assert_eq!(fs::read(&staged.local).unwrap(), data);
        drop(dest_session);

        destination_server.files.lock().unwrap().remove(&path);
        let (_session, target) = start(&destination_server).await;
        let pending = target.pending_uploads().await.unwrap().pop().unwrap();
        assert_eq!(pending.relay_name.as_deref(), Some(name));
        let (_sender, removed) = tokio::sync::oneshot::channel();
        assert_eq!(
            target
                .upload_task(
                    pending.local,
                    pending.directory,
                    pending.relay_name,
                    |_, _| {},
                    removed,
                    None
                )
                .await
                .unwrap(),
            Some(data.len() as u64)
        );
        assert_eq!(destination_server.files.lock().unwrap()[&path], data);
        assert_eq!(source_server.files.lock().unwrap()[&path], data);
        assert!(!staged.local.exists());
        assert!(target.pending_uploads().await.unwrap().is_empty());
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn relay_download_failure_leaves_no_payload_or_upload() {
    timeout(DEADLINE, async {
        let dest = tempfile::tempdir().unwrap();
        let source_server = TestServer::start(super::server::Behavior::RejectClose).await;
        let dest_server = TestServer::start_filesystem(dest.path()).await;
        let (_source_session, source) = start(&source_server).await;
        let (_target_session, target) = start(&dest_server).await;
        // This peer rejects CLOSE on directory handles too, so use the selection
        // made before the failure rather than asking it for a fresh listing.
        let entry = super::RemoteEntry {
            path: "/hello.bin".into(),
            name: "hello.bin".into(),
            kind: iterm_core::sftp::protocol::FileType::File,
            size: None,
            modified: None,
            permissions: None,
        };
        assert!(
            target
                .stage_remote_file(&source, entry, "/".into())
                .await
                .is_err()
        );
        assert_eq!(fs::read_dir(dest.path()).unwrap().count(), 0);
        assert!(target.pending_uploads().await.unwrap().is_empty());
        let probe = target.uploads.relay_file().unwrap();
        let root = probe.path().parent().unwrap().to_owned();
        drop(probe);
        assert!(fs::read_dir(root).unwrap().all(|f| {
            !f.unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".relay-")
        }));
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn relay_keeps_local_file_when_destination_rejects_close_after_all_bytes() {
    timeout(DEADLINE, async {
        let source_server = TestServer::start(super::server::Behavior::Normal).await;
        let destination_server = TestServer::start(super::server::Behavior::RejectClose).await;
        let (_source_session, source) = start(&source_server).await;
        let (_target_session, target) = start(&destination_server).await;
        let path = "/report.bin";
        source_server
            .files
            .lock()
            .unwrap()
            .insert(path.into(), b"report".to_vec());
        let entry = source
            .list("/".into())
            .await
            .unwrap()
            .1
            .into_iter()
            .find(|e| e.path == path)
            .unwrap();
        let staged = target
            .stage_remote_file(&source, entry, "/".into())
            .await
            .unwrap();
        let (_sender, removed) = tokio::sync::oneshot::channel();
        let mut sent = 0;
        assert!(
            target
                .upload_task(
                    staged.local.clone(),
                    staged.directory,
                    staged.relay_name,
                    |done, _| sent = done,
                    removed,
                    None
                )
                .await
                .is_err()
        );
        assert_eq!(sent, 6);
        assert!(!destination_server.files.lock().unwrap().contains_key(path));
        assert_eq!(fs::read(&staged.local).unwrap(), b"report");
        assert_eq!(
            target.pending_uploads().await.unwrap()[0].local,
            staged.local
        );
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn a_new_upload_to_an_existing_name_leaves_no_job_or_partial() {
    timeout(DEADLINE, async {
        let server = TestServer::start(super::server::Behavior::Normal).await;
        let (_session, mut files) = start(&server).await;
        let local = tempfile::tempdir().unwrap();
        files.uploads.directory = Some(local.path().join("journal"));
        let source = local.path().join("taken.bin");
        fs::write(&source, b"new").unwrap();
        server
            .files
            .lock()
            .unwrap()
            .insert("/taken.bin".into(), b"existing".to_vec());
        let (_tx, command) = tokio::sync::oneshot::channel();
        let error = files
            .upload_task(source, "/".into(), None, |_, _| {}, command, None)
            .await
            .unwrap_err();
        assert_eq!(
            error,
            crate::i18n::tr_args("files-already-exists", &[("name", "taken.bin")])
        );
        assert!(files.pending_uploads().await.unwrap().is_empty());
        let stored = server.files.lock().unwrap();
        // The fixture starts with its own files; none of them is a partial.
        assert!(
            stored.keys().all(|path| !path.starts_with("/.")),
            "{stored:?}"
        );
        assert_eq!(stored["/taken.bin"], b"existing");
    })
    .await
    .unwrap();
}
