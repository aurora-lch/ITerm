use super::*;
use std::io::Write;

fn journal() -> (tempfile::TempDir, DownloadJournal, PathBuf) {
    let temp = tempfile::tempdir().unwrap();
    let downloads = temp.path().join("downloads");
    let mut journal = DownloadJournal::new(Endpoint {
        host: "example".into(),
        port: 22,
        username: "alice".into(),
        host_key: "key".into(),
    });
    journal.directory = Some(temp.path().join("state"));
    (temp, journal, downloads)
}

fn create(journal: &DownloadJournal, id: Uuid, destination: &Path) -> DownloadLease {
    journal
        .create(
            id,
            "/file.bin".into(),
            "file.bin".into(),
            destination.into(),
        )
        .unwrap()
}

fn write_checkpoint(lease: &mut DownloadLease) {
    lease.file().unwrap().write_all(b"test").unwrap();
    lease
        .save(
            DownloadCheckpoint {
                size: Some(4),
                mtime: Some(7),
                completed: 4,
                sha256: sha2::Sha256::digest(b"test").into(),
            },
            2,
        )
        .unwrap();
}

use sha2::Digest;

#[test]
fn concurrent_claims_and_foreign_endpoints_cannot_modify_a_job() {
    let (_temp, journal, dir) = journal();
    let id = Uuid::new_v4();
    let mut lease = create(&journal, id, &dir);
    write_checkpoint(&mut lease);
    assert!(journal.pending().unwrap()[0].active);
    assert!(journal.claim(id).is_err());
    assert!(journal.discard(id).is_err());
    drop(lease);
    let mut foreign = journal.clone();
    foreign.endpoint.host_key = "different".into();
    assert!(foreign.pending().unwrap().is_empty());
    assert!(foreign.claim(id).is_err());
    assert!(foreign.discard(id).is_err());
    let saved = journal.pending().unwrap().pop().unwrap();
    assert_eq!(
        (saved.id, saved.completed, saved.total, saved.active),
        (id, 4, Some(4), false)
    );
    assert_eq!(saved.directory, dir);
    let lease = journal.claim(id).unwrap();
    assert!(lease.same_connection(2));
    assert!(!lease.same_connection(1));
    assert_eq!(lease.checkpoint().unwrap().completed, 4);
}

#[test]
fn durable_publication_uses_a_fresh_name_on_collision() {
    let (_temp, journal, dir) = journal();
    let mut a = create(&journal, Uuid::new_v4(), &dir);
    let mut b = create(&journal, Uuid::new_v4(), &dir);
    write_checkpoint(&mut a);
    write_checkpoint(&mut b);
    fs::write(dir.join("file.bin"), b"mine").unwrap();
    assert_eq!(a.publish().unwrap(), dir.join("file (1).bin"));
    assert_eq!(b.publish().unwrap(), dir.join("file (2).bin"));
    assert_eq!(fs::read(dir.join("file.bin")).unwrap(), b"mine");
    assert_eq!(fs::read(dir.join("file (2).bin")).unwrap(), b"test");
    assert!(journal.pending().unwrap().is_empty());
    assert_eq!(fs::read_dir(dir).unwrap().count(), 3);
}

#[test]
fn discard_after_crash_at_either_publication_boundary_preserves_final_file() {
    for fallback in [false, true] {
        let (_temp, journal, dir) = journal();
        let id = Uuid::new_v4();
        let mut lease = create(&journal, id, &dir);
        write_checkpoint(&mut lease);
        let part = dir.join(lease.record.partial_name());
        let final_path = dir.join("file (1).bin");
        // Persist the attempted name, then stop where the OS has made the final name visible.
        lease.record.candidate = Some(1);
        lease.persist().unwrap();
        if fallback {
            fs::hard_link(&part, &final_path).unwrap();
        } else {
            fs::rename(&part, &final_path).unwrap();
        }
        drop(lease);
        assert_eq!(journal.discard(id).unwrap(), Some(final_path.clone()));
        assert_eq!(fs::read(final_path).unwrap(), b"test");
        assert!(!part.exists());
        assert!(journal.pending().unwrap().is_empty());
    }
}

#[test]
fn replaced_partial_is_never_reopened_or_deleted() {
    let (_temp, journal, dir) = journal();
    let id = Uuid::new_v4();
    let mut lease = create(&journal, id, &dir);
    write_checkpoint(&mut lease);
    let part = dir.join(lease.record.partial_name());
    drop(lease);
    fs::rename(&part, dir.join("moved")).unwrap();
    fs::write(&part, b"foreign").unwrap();
    assert!(journal.claim(id).unwrap().file().is_err());
    assert_eq!(journal.discard(id).unwrap(), None);
    assert_eq!(fs::read(part).unwrap(), b"foreign");
}

#[test]
fn unavailable_or_replaced_directory_leaves_the_job_recoverable() {
    let (temp, journal, dir) = journal();
    let id = Uuid::new_v4();
    let mut lease = create(&journal, id, &dir);
    write_checkpoint(&mut lease);
    drop(lease);
    let original = temp.path().join("detached");
    fs::rename(&dir, &original).unwrap();
    assert!(journal.discard(id).is_err());
    fs::create_dir(&dir).unwrap();
    assert!(journal.discard(id).is_err());
    assert_eq!(journal.pending().unwrap().len(), 1);
    fs::remove_dir(&dir).unwrap();
    fs::rename(original, &dir).unwrap();
    journal.discard(id).unwrap();
    assert!(journal.pending().unwrap().is_empty());
}

#[test]
fn intentional_zero_byte_pause_survives_drop_but_failed_fresh_attempt_is_cleaned_up() {
    let (_temp, journal, dir) = journal();
    drop(create(&journal, Uuid::new_v4(), &dir));
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
    let id = Uuid::new_v4();
    let mut lease = create(&journal, id, &dir);
    lease.keep();
    drop(lease);
    assert!(journal.claim(id).unwrap().file().is_ok());
}

#[cfg(unix)]
#[test]
fn preserves_the_selected_directory_and_refuses_a_retargeted_alias() {
    use std::os::unix::fs::symlink;
    let (temp, journal, dir) = journal();
    let alias = temp.path().join("selected");
    let other = temp.path().join("other");
    fs::create_dir(&dir).unwrap();
    fs::create_dir(&other).unwrap();
    symlink(&dir, &alias).unwrap();
    let id = Uuid::new_v4();
    let mut lease = create(&journal, id, &alias);
    write_checkpoint(&mut lease);
    assert_eq!(journal.pending().unwrap()[0].directory, alias);
    fs::remove_file(&alias).unwrap();
    symlink(&other, &alias).unwrap();
    assert!(lease.publish().is_err());
    drop(lease);
    assert!(journal.discard(id).is_err());
    assert_eq!(fs::read_dir(other).unwrap().count(), 0);
    fs::remove_file(&alias).unwrap();
    symlink(&dir, &alias).unwrap();
    assert_eq!(
        journal.claim(id).unwrap().publish().unwrap(),
        alias.join("file.bin")
    );
}

#[cfg(unix)]
#[test]
fn symlink_to_the_owned_partial_does_not_count_as_publication() {
    let (_temp, journal, dir) = journal();
    let id = Uuid::new_v4();
    let mut lease = create(&journal, id, &dir);
    write_checkpoint(&mut lease);
    std::os::unix::fs::symlink(dir.join(lease.record.partial_name()), dir.join("file.bin"))
        .unwrap();
    lease.record.candidate = Some(0);
    lease.persist().unwrap();
    drop(lease);
    let mut resumed = journal.claim(id).unwrap();
    assert!(resumed.published().unwrap().is_none());
    assert_eq!(resumed.publish().unwrap(), dir.join("file (1).bin"));
    assert!(dir.join("file.bin").is_symlink());
}

#[test]
fn failed_checkpoint_leaves_the_last_atomically_published_offset() {
    let (_temp, journal, dir) = journal();
    let id = Uuid::new_v4();
    let mut lease = create(&journal, id, &dir);
    write_checkpoint(&mut lease);
    lease.file().unwrap().write_all(b"tail").unwrap();
    let mut cp = lease.checkpoint().unwrap();
    cp.completed = 9;
    assert!(lease.save(cp, 3).is_err());
    drop(lease);
    let recovered = journal.claim(id).unwrap();
    assert_eq!(recovered.checkpoint().unwrap().completed, 4);
    assert!(recovered.same_connection(2));
    assert_eq!(recovered.file().unwrap().metadata().unwrap().len(), 8);
}

#[test]
fn interrupted_initial_reservation_never_adopts_an_unidentified_file() {
    for occupied in [false, true] {
        let (_temp, journal, dir) = journal();
        let id = Uuid::new_v4();
        let mut lease = create(&journal, id, &dir);
        lease.keep();
        let path = dir.join(lease.record.partial_name());
        // Durable creation intent, prior to recording the identity of an exclusive create.
        lease.record.partial_identity = None;
        lease.persist().unwrap();
        drop(lease);
        fs::remove_file(&path).unwrap();
        if occupied {
            fs::write(&path, b"unknown owner").unwrap();
        }
        if occupied {
            assert!(journal.claim(id).is_err());
            journal.discard(id).unwrap();
            assert_eq!(fs::read(path).unwrap(), b"unknown owner");
        } else {
            let recovered = journal.claim(id).unwrap();
            assert_eq!(recovered.file().unwrap().metadata().unwrap().len(), 0);
            drop(recovered);
            journal.discard(id).unwrap();
            assert!(!path.exists());
        }
    }
}

#[test]
fn discovery_reconciles_saved_files_and_keeps_unfinished_candidates_available() {
    for (published, fallback) in [(true, false), (true, true), (false, false)] {
        let (_temp, journal, dir) = journal();
        let id = Uuid::new_v4();
        let mut lease = create(&journal, id, &dir);
        write_checkpoint(&mut lease);
        let part = dir.join(lease.record.partial_name());
        let final_path = dir.join("file.bin");
        lease.record.candidate = Some(0);
        lease.persist().unwrap();
        if published {
            if fallback {
                fs::hard_link(&part, &final_path).unwrap();
            } else {
                fs::rename(&part, &final_path).unwrap();
            }
        } else {
            fs::write(&final_path, b"collision").unwrap();
        }
        assert!(journal.pending().unwrap()[0].active);
        drop(lease);
        let pending = journal.pending().unwrap();
        if published {
            assert!(pending.is_empty());
            assert!(!part.exists());
            assert_eq!(fs::read(final_path).unwrap(), b"test");
        } else {
            assert_eq!(pending[0].id, id);
            assert!(!pending[0].active);
            assert_eq!(fs::read(part).unwrap(), b"test");
            assert_eq!(fs::read(final_path).unwrap(), b"collision");
        }
    }
}

#[test]
fn never_publishes_a_partial_resized_after_the_final_checkpoint() {
    let (_temp, journal, dir) = journal();
    let mut lease = create(&journal, Uuid::new_v4(), &dir);
    write_checkpoint(&mut lease);
    lease.file().unwrap().set_len(2).unwrap();
    assert!(lease.publish().is_err());
    assert!(!dir.join("file.bin").exists());
    assert_eq!(journal.pending().unwrap().len(), 1);
}
