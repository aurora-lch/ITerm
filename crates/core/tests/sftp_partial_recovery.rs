#[path = "support/sftp_server.rs"]
mod support;

use iterm_core::sftp::{UploadLayout, UploadStart};
use std::fs;
use support::{Behavior, TestServer};

/// Each layout with the payload of its pipelined WRITE requests.
const LAYOUTS: [(UploadLayout, usize); 2] =
    [(UploadLayout::V1, 8 * 1024), (UploadLayout::V2, 32 * 1024)];

#[tokio::test]
async fn a_rejected_write_followed_by_successful_writes_can_be_retried_or_discarded() {
    for (layout, block) in LAYOUTS {
        let server = TestServer::start(Behavior::RejectOnePipelinedWrite).await;
        let ssh = server.connect().await;
        let source = tempfile::NamedTempFile::new().unwrap();
        let mut payload: Vec<_> = (0..3 * 1024 * 1024).map(|n| (1 + n % 251) as u8).collect();
        // A missing write can include bytes whose expected value was already zero.
        payload[2 * 1024 * 1024..2 * 1024 * 1024 + 17].fill(0);
        fs::write(source.path(), &payload).unwrap();
        let mut acknowledged = 0;
        ssh.open_upload()
            .await
            .unwrap()
            .upload_resumable(
                source.path(),
                "/.partial",
                "/final",
                layout,
                false,
                |done, _| {
                    acknowledged = done;
                    Ok(())
                },
            )
            .await
            .unwrap_err();
        let stored = server.files.lock().unwrap()["/.partial"].clone();
        assert_eq!(acknowledged, 2 * 1024 * 1024);
        let hole = acknowledged as usize;
        assert_eq!(&stored[..hole], &payload[..hole]);
        assert_eq!(stored[hole], 0);
        // The next pipelined WRITE was applied after the rejected one, and so
        // was the rest of the full window sent before its rejection arrived.
        assert_eq!(stored[hole + block], payload[hole + block], "{layout:?}");
        let window = if layout == UploadLayout::V1 { 16 } else { 32 };
        assert_eq!(
            stored.len(),
            (hole + window * block).min(payload.len()),
            "{layout:?}"
        );
        ssh.disconnect().await.unwrap();

        let ssh = server.connect().await;
        let mut resumed_at = None;
        ssh.open_upload()
            .await
            .unwrap()
            .upload_resumable(
                source.path(),
                "/.partial",
                "/final",
                layout,
                UploadStart::FromCheckpoint(256 * 1024),
                |done, _| {
                    resumed_at.get_or_insert(done);
                    Ok(())
                },
            )
            .await
            .unwrap();
        assert_eq!(resumed_at, Some(acknowledged), "{layout:?}");
        assert_eq!(server.files.lock().unwrap()["/final"], payload);

        server
            .files
            .lock()
            .unwrap()
            .insert("/.partial".into(), stored);
        ssh.open_upload()
            .await
            .unwrap()
            .verify_and_remove_partial(
                source.path(),
                "/.partial",
                layout,
                payload.len() as u64,
                Some(acknowledged),
            )
            .await
            .unwrap();
        assert!(!server.files.lock().unwrap().contains_key("/.partial"));
    }
}

#[tokio::test]
async fn a_checkpoint_cannot_authorize_changes_outside_the_interrupted_write_group() {
    const WINDOW: usize = 256 * 1024;
    for (layout, _) in LAYOUTS {
        let server = TestServer::start(Behavior::Normal).await;
        let ssh = server.connect().await;
        let source = tempfile::NamedTempFile::new().unwrap();
        let payload = vec![7; 3 * WINDOW];
        fs::write(source.path(), &payload).unwrap();

        // The record can lag behind several flushes. When a write reached 2W,
        // bytes before 2W had already passed an acknowledgement barrier.
        let mut prior_group_changed = payload[..2 * WINDOW + 2].to_vec();
        prior_group_changed[WINDOW + 128] = 0;
        let mut changed_byte_in_first_packet = payload[..16 * 1024].to_vec();
        changed_byte_in_first_packet[8191] = 0;
        let cases = [
            (0, changed_byte_in_first_packet),
            (WINDOW as u64, prior_group_changed),
            (4, vec![7, 0, 7, 7, 7]),
            (0, vec![7, 0, 7, 7, 7]),
            (0, vec![0, 0, 42, 7]),
            (0, vec![0; 8]),
            (8, vec![7; 4]),
        ];
        for (checkpoint, contents) in cases {
            server
                .files
                .lock()
                .unwrap()
                .insert("/.partial".into(), contents.clone());
            ssh.open_upload()
                .await
                .unwrap()
                .upload_resumable(
                    source.path(),
                    "/.partial",
                    "/final",
                    layout,
                    UploadStart::FromCheckpoint(checkpoint),
                    |_, _| panic!("adopted a different partial"),
                )
                .await
                .unwrap_err();
            ssh.open_upload()
                .await
                .unwrap()
                .verify_and_remove_partial(
                    source.path(),
                    "/.partial",
                    layout,
                    payload.len() as u64,
                    Some(checkpoint),
                )
                .await
                .unwrap_err();
            assert_eq!(&server.files.lock().unwrap()["/.partial"], &contents);
            assert!(!server.files.lock().unwrap().contains_key("/final"));
        }
    }
}

#[tokio::test]
async fn a_small_server_write_limit_leaves_a_contiguous_restartable_prefix() {
    for (layout, _) in LAYOUTS {
        let server = TestServer::start(Behavior::RejectSmallWrite).await;
        let ssh = server.connect().await;
        let source = tempfile::NamedTempFile::new().unwrap();
        let payload = vec![42; 32 * 1024 + 19];
        fs::write(source.path(), &payload).unwrap();

        // The second of the 3000-byte packets fails on the original handle.
        ssh.open_upload()
            .await
            .unwrap()
            .upload_resumable(
                source.path(),
                "/.partial",
                "/final",
                layout,
                false,
                |_, _| Ok(()),
            )
            .await
            .unwrap_err();
        let stored = server.files.lock().unwrap()["/.partial"].clone();
        assert_eq!(stored.len(), 3000);
        assert_eq!(stored, payload[..3000]);

        let mut resumed_at = None;
        ssh.open_upload()
            .await
            .unwrap()
            .upload_resumable(
                source.path(),
                "/.partial",
                "/final",
                layout,
                UploadStart::FromCheckpoint(0),
                |done, _| {
                    resumed_at.get_or_insert(done);
                    Ok(())
                },
            )
            .await
            .unwrap();
        assert_eq!(resumed_at, Some(3000));
        assert_eq!(server.files.lock().unwrap()["/final"], payload);

        // Records do not identify the original negotiated WRITE payload.
        // A gap smaller than an application write must remain untouched.
        let mut ambiguous = payload[..8192].to_vec();
        ambiguous[3000..6000].fill(0);
        server
            .files
            .lock()
            .unwrap()
            .insert("/.old".into(), ambiguous.clone());
        ssh.open_upload()
            .await
            .unwrap()
            .upload_resumable(
                source.path(),
                "/.old",
                "/other",
                layout,
                UploadStart::FromCheckpoint(0),
                |_, _| panic!("adopted an ambiguous sub-block change"),
            )
            .await
            .unwrap_err();
        ssh.open_upload()
            .await
            .unwrap()
            .verify_and_remove_partial(
                source.path(),
                "/.old",
                layout,
                payload.len() as u64,
                Some(0),
            )
            .await
            .unwrap_err();
        assert_eq!(server.files.lock().unwrap()["/.old"], ambiguous);
    }
}

#[tokio::test]
async fn a_second_interruption_during_repair_survives_a_smaller_packet_limit() {
    for (layout, block) in LAYOUTS {
        let server = TestServer::start(Behavior::RejectSmallWrite).await;
        let ssh = server.connect().await;
        let source = tempfile::NamedTempFile::new().unwrap();
        let payload = vec![19; 3 * block];
        fs::write(source.path(), &payload).unwrap();
        let mut sparse = payload[..2 * block].to_vec();
        sparse[..block].fill(0);
        server
            .files
            .lock()
            .unwrap()
            .insert("/.partial".into(), sparse);

        ssh.open_upload()
            .await
            .unwrap()
            .upload_resumable(
                source.path(),
                "/.partial",
                "/final",
                layout,
                UploadStart::FromCheckpoint(0),
                |_, _| Ok(()),
            )
            .await
            .unwrap_err();
        assert_eq!(server.files.lock().unwrap()["/.partial"].len(), 3000);
        ssh.open_upload()
            .await
            .unwrap()
            .upload_resumable(
                source.path(),
                "/.partial",
                "/final",
                layout,
                UploadStart::FromCheckpoint(0),
                |_, _| Ok(()),
            )
            .await
            .unwrap();
        assert_eq!(server.files.lock().unwrap()["/final"], payload);
    }
}

#[tokio::test]
async fn a_rejected_write_across_the_previous_eof_leaves_a_recoverable_whole_block() {
    // The server rejects one write at an offset of the 8 KiB layout.
    let server = TestServer::start(Behavior::RejectUnalignedRepairWrite).await;
    let ssh = server.connect().await;
    let source = tempfile::NamedTempFile::new().unwrap();
    // An earlier resume can start its writes at any verified offset. Here the
    // old EOF is aligned in the file but falls 3000 bytes into a replayed write.
    const START: usize = 5192;
    let payload = vec![31; START + 3 * 8192];
    fs::write(source.path(), &payload).unwrap();
    let mut sparse = payload[..START + 8192 + 3000].to_vec();
    sparse[START..START + 8192].fill(0);
    server
        .files
        .lock()
        .unwrap()
        .insert("/.partial".into(), sparse);

    let mut checkpoint = START as u64;
    ssh.open_upload()
        .await
        .unwrap()
        .upload_resumable(
            source.path(),
            "/.partial",
            "/final",
            UploadLayout::V1,
            UploadStart::FromCheckpoint(checkpoint),
            |done, _| {
                checkpoint = done;
                Ok(())
            },
        )
        .await
        .unwrap_err();
    // The first repaired write was acknowledged before the second failed.
    assert_eq!(checkpoint, (START + 8192) as u64);
    let mut resumed_at = None;
    ssh.open_upload()
        .await
        .unwrap()
        .upload_resumable(
            source.path(),
            "/.partial",
            "/final",
            UploadLayout::V1,
            UploadStart::FromCheckpoint(checkpoint),
            |done, _| {
                resumed_at.get_or_insert(done);
                Ok(())
            },
        )
        .await
        .unwrap();
    assert_eq!(resumed_at, Some((START + 8192) as u64));
    assert_eq!(server.files.lock().unwrap()["/final"], payload);
}

#[tokio::test]
async fn repairing_a_complete_partial_with_a_short_final_block_needs_no_truncate() {
    for (layout, block) in LAYOUTS {
        // This server supports regular writes but rejects FSETSTAT.
        let server = TestServer::start(Behavior::Normal).await;
        let ssh = server.connect().await;
        let source = tempfile::NamedTempFile::new().unwrap();
        let payload = vec![31; block + 3000];
        fs::write(source.path(), &payload).unwrap();
        let mut sparse = payload.clone();
        sparse[..block].fill(0);
        server
            .files
            .lock()
            .unwrap()
            .insert("/.partial".into(), sparse);
        ssh.open_upload()
            .await
            .unwrap()
            .upload_resumable(
                source.path(),
                "/.partial",
                "/final",
                layout,
                UploadStart::FromCheckpoint(0),
                |_, _| Ok(()),
            )
            .await
            .unwrap();
        assert_eq!(server.files.lock().unwrap()["/final"], payload);
    }
}

#[tokio::test]
async fn a_sliding_write_window_can_leave_a_gap_across_an_old_batch_boundary() {
    for (layout, block) in LAYOUTS {
        let server = TestServer::start(Behavior::Normal).await;
        let ssh = server.connect().await;
        let payload = vec![37; 80 * block];
        let source = tempfile::NamedTempFile::new().unwrap();
        fs::write(source.path(), &payload).unwrap();
        let mut stored = payload[..68 * block].to_vec();
        stored[63 * block..64 * block].fill(0);
        server
            .files
            .lock()
            .unwrap()
            .insert("/.partial".into(), stored);
        let mut resumed = None;
        ssh.open_upload()
            .await
            .unwrap()
            .upload_resumable(
                source.path(),
                "/.partial",
                "/final",
                layout,
                UploadStart::FromCheckpoint(block as u64),
                |done, _| {
                    resumed.get_or_insert(done);
                    Ok(())
                },
            )
            .await
            .unwrap();
        assert_eq!(resumed, Some((63 * block) as u64), "{layout:?}");
        assert_eq!(server.files.lock().unwrap()["/final"], payload);
    }
}

#[tokio::test]
async fn a_hole_before_the_final_write_window_is_not_adopted() {
    // 67 blocks follow the checkpoint. Holes may lie only in the final
    // in-flight window: V1 checks from block 52 (128 KiB back, aligned),
    // V2 from block 36 (1 MiB back). A hole two blocks earlier is a change
    // to bytes that had already been acknowledged.
    for (layout, block, hole) in [(UploadLayout::V1, 8192, 50), (UploadLayout::V2, 32768, 34)] {
        let server = TestServer::start(Behavior::Normal).await;
        let ssh = server.connect().await;
        let payload = vec![37; 80 * block];
        let source = tempfile::NamedTempFile::new().unwrap();
        fs::write(source.path(), &payload).unwrap();
        let mut stored = payload[..68 * block].to_vec();
        stored[hole * block..(hole + 1) * block].fill(0);
        server
            .files
            .lock()
            .unwrap()
            .insert("/.partial".into(), stored.clone());
        ssh.open_upload()
            .await
            .unwrap()
            .upload_resumable(
                source.path(),
                "/.partial",
                "/final",
                layout,
                UploadStart::FromCheckpoint(block as u64),
                |_, _| panic!("adopted a change before the final window"),
            )
            .await
            .unwrap_err();
        assert_eq!(server.files.lock().unwrap()["/.partial"], stored);
        assert!(!server.files.lock().unwrap().contains_key("/final"));
    }
}

#[tokio::test]
async fn a_partial_resumed_with_another_layout_fails_closed() {
    // An 8 KiB hole followed by applied data is a whole V1 write but only part
    // of a V2 write. V2 refuses it untouched; the recorded V1 layout repairs it.
    let server = TestServer::start(Behavior::Normal).await;
    let ssh = server.connect().await;
    let payload = vec![7; 64 * 1024];
    let source = tempfile::NamedTempFile::new().unwrap();
    fs::write(source.path(), &payload).unwrap();
    let mut stored = payload[..40 * 1024].to_vec();
    stored[8 * 1024..16 * 1024].fill(0);
    server
        .files
        .lock()
        .unwrap()
        .insert("/.partial".into(), stored.clone());
    ssh.open_upload()
        .await
        .unwrap()
        .upload_resumable(
            source.path(),
            "/.partial",
            "/final",
            UploadLayout::V2,
            UploadStart::FromCheckpoint(0),
            |_, _| panic!("adopted a partial written with another layout"),
        )
        .await
        .unwrap_err();
    assert_eq!(server.files.lock().unwrap()["/.partial"], stored);

    let mut resumed = None;
    ssh.open_upload()
        .await
        .unwrap()
        .upload_resumable(
            source.path(),
            "/.partial",
            "/final",
            UploadLayout::V1,
            UploadStart::FromCheckpoint(0),
            |done, _| {
                resumed.get_or_insert(done);
                Ok(())
            },
        )
        .await
        .unwrap();
    assert_eq!(resumed, Some(8 * 1024));
    assert_eq!(server.files.lock().unwrap()["/final"], payload);
}
