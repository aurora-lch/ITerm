use std::fs;

use super::{
    server::{DEADLINE, TestServer},
    transfer_tests::start,
};
use tokio::time::timeout;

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
