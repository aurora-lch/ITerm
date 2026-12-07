#[path = "support/sftp_server.rs"]
mod support;

use std::{fs, io, time::Duration};

use iterm_core::sftp::{
    DownloadCheckpoint, DownloadOutcome, DownloadStart, TransferError, download_resumable,
};
use sha2::{Digest, Sha256};
use support::{Behavior, TestServer};
use tokio::{fs::File, sync::watch};

const PREFIX: usize = 512 * 1024;
const SIZE: usize = 2 * PREFIX;

fn content() -> Vec<u8> {
    (0..SIZE).map(|i| ((i ^ (i >> 13)) % 251) as u8).collect()
}

fn partial(output: &tempfile::NamedTempFile) -> File {
    File::from_std(output.reopen().unwrap())
}

fn checkpoint(data: &[u8]) -> DownloadCheckpoint {
    DownloadCheckpoint {
        size: Some(SIZE as u64),
        mtime: Some(1_700_000_000),
        completed: PREFIX as u64,
        sha256: Sha256::digest(&data[..PREFIX]).into(),
    }
}

#[tokio::test]
async fn fresh_ssh_resumes_after_pause_using_bounded_prefix_reads() {
    let server = TestServer::start(Behavior::TraceReads).await;
    let data = content();
    server
        .files
        .lock()
        .unwrap()
        .insert("/archive".into(), data.clone());
    let output = tempfile::NamedTempFile::new().unwrap();
    let mut saved = None;
    {
        let first = server.connect().await;
        let channel = first.open_sftp().await.unwrap();
        let (pause, signal) = watch::channel(false);
        let outcome = download_resumable(
            &channel,
            "/archive",
            &mut partial(&output),
            DownloadStart::Create,
            signal,
            |done, _| {
                if done >= PREFIX as u64 {
                    pause.send_replace(true);
                }
            },
            |record| {
                saved = Some(record);
                Ok(())
            },
        )
        .await
        .unwrap();
        let saved = saved.unwrap();
        assert!(saved.completed >= PREFIX as u64 && saved.completed < SIZE as u64);
        assert_eq!(outcome, DownloadOutcome::Paused(saved.completed));
        assert_eq!(
            saved.sha256,
            <[u8; 32]>::from(Sha256::digest(&data[..saved.completed as usize]))
        );
    }
    let saved = saved.unwrap();
    server.wait_disconnected(1).await;
    server.reads.lock().unwrap().clear();
    let second = server.connect().await;
    let channel = second.open_sftp().await.unwrap();
    let (_pause, signal) = watch::channel(false);
    let mut reports = vec![];
    let mut file = partial(&output);
    // A crash can leave bytes after the last durable record.
    file.set_len(saved.completed + 1234).await.unwrap();
    let outcome = download_resumable(
        &channel,
        "/archive",
        &mut file,
        DownloadStart::Resume {
            checkpoint: saved,
            strict: false,
        },
        signal,
        |done, _| reports.push(done),
        |_| Ok(()),
    )
    .await
    .unwrap();
    assert_eq!(outcome, DownloadOutcome::Complete(SIZE as u64));
    assert_eq!(reports.first(), Some(&saved.completed));
    assert_eq!(fs::read(output.path()).unwrap(), data);
    let reads = server.reads.lock().unwrap();
    // Upstream probes a full DATA packet. Only the two sample offsets may
    // be read before the resume point: no speculative verification window.
    let probes: Vec<_> = reads
        .iter()
        .copied()
        .filter(|(off, _)| *off < saved.completed)
        .collect();
    assert_eq!(
        probes.iter().map(|(off, _)| *off).collect::<Vec<_>>(),
        [0, saved.completed - 64 * 1024]
    );
    assert!(
        probes
            .iter()
            .all(|(_, len)| (64 * 1024..=256 * 1024).contains(len))
    );
    assert!(reads.iter().any(|(off, _)| *off == saved.completed));
}

#[tokio::test]
async fn invalid_source_or_partial_preserves_the_uncommitted_tail() {
    let data = content();
    #[derive(Debug)]
    enum Change {
        Remote(usize),
        Local,
        ShortPartial,
        Size,
        ModificationTime,
    }

    // Changes between samples require strict mode (automatic with missing metadata).
    for (behavior, strict, change) in [
        (Behavior::Normal, false, Change::Remote(0)),
        (Behavior::Normal, false, Change::Remote(PREFIX - 1)),
        (Behavior::Normal, true, Change::Remote(PREFIX / 2)),
        (Behavior::MissingFileSize, false, Change::Remote(PREFIX / 2)),
        (Behavior::Normal, false, Change::Local),
        (Behavior::Normal, false, Change::ShortPartial),
        (Behavior::Normal, false, Change::Size),
        (Behavior::MissingFileSize, false, Change::ModificationTime),
    ] {
        let server = TestServer::start(behavior).await;
        let mut remote = data.clone();
        let mut local = data[..PREFIX + 37].to_vec();
        let mut saved = checkpoint(&data);
        match change {
            Change::Remote(index) => remote[index] ^= 1,
            Change::Local => local[PREFIX / 2] ^= 1,
            Change::ShortPartial => local.truncate(PREFIX - 1),
            Change::Size => {
                saved.mtime = None;
                saved.size = Some(SIZE as u64 + 1);
            }
            Change::ModificationTime => saved.mtime = Some(1_600_000_000),
        }
        server
            .files
            .lock()
            .unwrap()
            .insert("/archive".into(), remote);
        let output = tempfile::NamedTempFile::new().unwrap();
        fs::write(output.path(), &local).unwrap();
        let ssh = server.connect().await;
        let channel = ssh.open_sftp().await.unwrap();
        let (_pause, paused) = watch::channel(false);
        let result = download_resumable(
            &channel,
            "/archive",
            &mut partial(&output),
            DownloadStart::Resume {
                checkpoint: saved,
                strict,
            },
            paused,
            |_, _| {},
            |_| panic!("invalid checkpoint accepted"),
        )
        .await;
        assert!(
            matches!(&result, Err(TransferError::Io(e)) if e.kind() == io::ErrorKind::InvalidData),
            "{change:?}: {result:?}"
        );
        assert_eq!(fs::read(output.path()).unwrap(), local);
    }
}

#[tokio::test]
async fn pause_during_blocked_read_releases_channel_and_keeps_initial_record() {
    let mut server = TestServer::start(Behavior::SilentRead).await;
    let ssh = server.connect().await;
    let channel = ssh.open_sftp().await.unwrap();
    let (pause, signal) = watch::channel(false);
    let output = tempfile::NamedTempFile::new().unwrap();
    let mut file = partial(&output);
    let mut saved = None;
    let outcome = {
        let attempt = download_resumable(
            &channel,
            "/hello.bin",
            &mut file,
            DownloadStart::Create,
            signal,
            |_, _| {},
            |record| {
                saved = Some(record);
                Ok(())
            },
        );
        tokio::pin!(attempt);
        tokio::select! {
            result = &mut attempt => panic!("finished before pause: {result:?}"),
            _ = server.read_started.notified() => {}
        };
        pause.send_replace(true);
        tokio::time::timeout(Duration::from_secs(2), attempt)
            .await
            .unwrap()
            .unwrap()
    };
    assert_eq!(outcome, DownloadOutcome::Paused(0));
    assert_eq!(saved.unwrap().size, Some(8));
    server.channel_closed().await;
}

#[tokio::test]
async fn first_positive_progress_has_a_durable_recovery_point() {
    let server = TestServer::start(Behavior::Normal).await;
    let ssh = server.connect().await;
    let channel = ssh.open_sftp().await.unwrap();
    let output = tempfile::NamedTempFile::new().unwrap();
    let (_control, paused) = watch::channel(false);
    let committed = std::cell::Cell::new(0);
    let result = download_resumable(
        &channel,
        "/hello.bin",
        &mut partial(&output),
        DownloadStart::Create,
        paused,
        |done, _| {
            if done > 0 {
                assert!(
                    committed.get() > 0,
                    "no recoverable bytes at first progress"
                );
            }
        },
        |record| {
            committed.set(record.completed);
            Ok(())
        },
    )
    .await
    .unwrap();
    assert_eq!(result, DownloadOutcome::Complete(8));
}

#[tokio::test]
async fn missing_reopened_size_cannot_hide_a_truncated_suffix() {
    let data = content();
    let server = TestServer::start(Behavior::MissingFileSize).await;
    server
        .files
        .lock()
        .unwrap()
        .insert("/archive".into(), data[..PREFIX + 19].to_vec());
    let ssh = server.connect().await;
    let channel = ssh.open_sftp().await.unwrap();
    let output = tempfile::NamedTempFile::new().unwrap();
    fs::write(output.path(), &data[..PREFIX]).unwrap();
    let (_control, paused) = watch::channel(false);
    let result = download_resumable(
        &channel,
        "/archive",
        &mut partial(&output),
        DownloadStart::Resume {
            checkpoint: checkpoint(&data),
            strict: false,
        },
        paused,
        |_, total| assert_eq!(total, Some(SIZE as u64)),
        |_| Ok(()),
    )
    .await;
    assert!(
        matches!(result, Err(TransferError::Io(e)) if e.kind() == io::ErrorKind::UnexpectedEof)
    );
}

#[tokio::test]
async fn complete_checkpoint_without_close_acknowledgment_is_recoverable() {
    let server = TestServer::start(Behavior::RejectClose).await;
    let ssh = server.connect().await;
    let channel = ssh.open_sftp().await.unwrap();
    let output = tempfile::NamedTempFile::new().unwrap();
    let (_control, paused) = watch::channel(false);
    let mut saved = None;
    let result = download_resumable(
        &channel,
        "/hello.bin",
        &mut partial(&output),
        DownloadStart::Create,
        paused,
        |_, _| {},
        |record| {
            saved = Some(record);
            Ok(())
        },
    )
    .await;
    assert!(result.is_err());
    assert_eq!(saved.unwrap().completed, 8);
    assert_eq!(fs::read(output.path()).unwrap(), b"hello\0\xff\xfe");
}

// This exercises the actual seek and digest at a wire offset beyond u32, while
// creating only sparse files on disk. Reading/hash-checking the 6 GiB prefix
// makes it more expensive than the ordinary recovery suite.
#[tokio::test]
#[ignore = "rehashes a 6 GiB sparse partial"]
async fn resume_at_six_gib_plus_one_appends_the_exact_suffix() {
    use std::io::{Read, Seek, SeekFrom, Write};
    use std::time::UNIX_EPOCH;

    const HOLE: u64 = 6 * 1024 * 1024 * 1024;
    let root = tempfile::tempdir().unwrap();
    let mut remote = fs::File::create(root.path().join("large")).unwrap();
    remote.seek(SeekFrom::Start(HOLE)).unwrap();
    remote.write_all(b"zend").unwrap();
    remote
        .set_modified(UNIX_EPOCH + Duration::from_secs(1_700_000_000))
        .unwrap();
    let mut output = tempfile::NamedTempFile::new().unwrap();
    output.seek(SeekFrom::Start(HOLE)).unwrap();
    output.write_all(b"z").unwrap();
    let server = TestServer::start_filesystem(root.path()).await;
    let ssh = server.connect().await;
    let channel = ssh.open_sftp().await.unwrap();
    let (_control, paused) = watch::channel(false);
    // SHA-256 of 6 GiB of zeroes followed by one ASCII 'z'.
    let checkpoint = DownloadCheckpoint {
        size: Some(HOLE + 4),
        mtime: Some(1_700_000_000),
        completed: HOLE + 1,
        sha256: [
            0x7d, 0x9f, 0x75, 0x07, 0x52, 0x35, 0xf5, 0x8f, 0xdc, 0x6a, 0x43, 0x62, 0x37, 0x54,
            0xf0, 0x79, 0x9c, 0x50, 0xa0, 0xb5, 0xcc, 0x62, 0xe1, 0x1e, 0xf5, 0x1b, 0x8a, 0xa0,
            0x8b, 0xdf, 0x01, 0x3e,
        ],
    };
    let result = download_resumable(
        &channel,
        "/large",
        &mut partial(&output),
        DownloadStart::Resume {
            checkpoint,
            strict: false,
        },
        paused,
        |done, size| {
            assert!(done > HOLE);
            assert_eq!(size, Some(HOLE + 4));
        },
        |_| Ok(()),
    )
    .await
    .unwrap();
    assert_eq!(result, DownloadOutcome::Complete(HOLE + 4));
    assert_eq!(output.as_file().metadata().unwrap().len(), HOLE + 4);
    output.seek(SeekFrom::Start(HOLE)).unwrap();
    let mut end = vec![];
    output.read_to_end(&mut end).unwrap();
    assert_eq!(end, b"zend");
}

#[tokio::test]
async fn overlapping_fast_resume_samples_use_one_prefix_request() {
    let data = content();
    let prefix = 100_000;
    let server = TestServer::start(Behavior::TraceReads).await;
    server
        .files
        .lock()
        .unwrap()
        .insert("/archive".into(), data.clone());
    let ssh = server.connect().await;
    let channel = ssh.open_sftp().await.unwrap();
    let output = tempfile::NamedTempFile::new().unwrap();
    fs::write(output.path(), &data[..prefix]).unwrap();
    let saved = DownloadCheckpoint {
        completed: prefix as u64,
        sha256: Sha256::digest(&data[..prefix]).into(),
        ..checkpoint(&data)
    };
    let (_control, paused) = watch::channel(false);
    let result = download_resumable(
        &channel,
        "/archive",
        &mut partial(&output),
        DownloadStart::Resume {
            checkpoint: saved,
            strict: false,
        },
        paused,
        |_, _| {},
        |_| Ok(()),
    )
    .await
    .unwrap();
    assert_eq!(result, DownloadOutcome::Complete(SIZE as u64));
    let reads = server.reads.lock().unwrap();
    let prefix_reads: Vec<_> = reads
        .iter()
        .copied()
        .filter(|(off, _)| *off < prefix as u64)
        .collect();
    assert!(matches!(prefix_reads.as_slice(), [(0, len)] if (100_000..=256 * 1024).contains(len)));
}

#[tokio::test]
async fn periodic_sync_follows_progress_for_bytes_already_written() {
    let server = TestServer::start(Behavior::Normal).await;
    let data = vec![37; 5 * 1024 * 1024];
    server
        .files
        .lock()
        .unwrap()
        .insert("/archive".into(), data.clone());
    let ssh = server.connect().await;
    let channel = ssh.open_sftp().await.unwrap();
    let output = tempfile::NamedTempFile::new().unwrap();
    let (_sender, control) = watch::channel(false);
    let visible = std::cell::Cell::new(0);
    let mut periodic = false;
    let result = download_resumable(
        &channel,
        "/archive",
        &mut partial(&output),
        DownloadStart::Create,
        control,
        |bytes, _| {
            assert_eq!(output.as_file().metadata().unwrap().len(), bytes);
            visible.set(bytes);
        },
        |record| {
            if record.completed >= 4 * 1024 * 1024 && record.completed < data.len() as u64 {
                assert_eq!(record.completed, visible.get());
                periodic = true;
            }
            Ok(())
        },
    )
    .await
    .unwrap();
    assert_eq!(result, DownloadOutcome::Complete(data.len() as u64));
    assert!(periodic);
    assert_eq!(fs::read(output.path()).unwrap(), data);
}
