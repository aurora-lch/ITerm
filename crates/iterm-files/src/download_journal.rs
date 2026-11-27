//! Durable local download checkpoints. The catalog lock coordinates creating/removing
//! job locks. Each worker retains its own lock and verified file handles through publication.
mod local;
#[cfg(test)]
mod tests;

use std::{
    ffi::OsString,
    fs::{self, File},
    io::{self, BufReader, Write},
    path::{Path, PathBuf},
    sync::LazyLock,
};

use iterm_core::sftp::DownloadCheckpoint;
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
use uuid::Uuid;

use super::{
    download::{numbered_filename, portable_filename},
    operation_error,
    upload_journal::{Endpoint, key, lock_options},
    valid_directory,
};
use crate::i18n::tr;
use local::{Directory, Entry, Identity, create_directories, sync_path};

#[derive(Clone)]
pub(super) struct DownloadJournal {
    pub(super) directory: Option<PathBuf>,
    endpoint: Endpoint,
}

#[derive(Clone, Debug)]
pub struct PendingDownload {
    pub id: Uuid,
    pub remote: String,
    pub name: String,
    pub directory: PathBuf,
    pub completed: u64,
    pub total: Option<u64>,
    pub active: bool,
}

#[derive(Serialize, Deserialize)]
struct Record {
    version: u32,
    id: Uuid,
    endpoint: Endpoint,
    remote: String,
    name: String,
    // OsString preserves platform-native paths, including non-UTF-8 names on Unix.
    directory: OsString,
    directory_identity: Identity,
    partial: Uuid,
    partial_identity: Option<Identity>,
    checkpoint: Option<DownloadCheckpoint>,
    // ConnectionId is process-local. Its counter can repeat after restarting the app.
    connection: Option<(Uuid, u64)>,
    // A number, never an arbitrary journal-supplied cleanup or publication path.
    candidate: Option<u64>,
}

impl Record {
    fn partial_name(&self) -> String {
        partial_name(self.partial)
    }

    fn candidate_name(&self, copy: u64) -> String {
        if copy == 0 {
            self.name.clone()
        } else {
            numbered_filename(&self.name, copy)
        }
    }

    fn pending(&self, active: bool) -> PendingDownload {
        PendingDownload {
            id: self.id,
            remote: self.remote.clone(),
            name: self.name.clone(),
            directory: PathBuf::from(&self.directory),
            completed: self.checkpoint.map_or(0, |c| c.completed),
            total: self.checkpoint.and_then(|c| c.size),
            active,
        }
    }
}

fn partial_name(id: Uuid) -> String {
    format!(".iterm-{id}.part")
}

fn state_error(error: impl std::fmt::Display) -> String {
    operation_error("files-download-journal-failed", error)
}

fn invalid() -> String {
    tr("files-download-invalid-record")
}

fn live_connection(id: u64) -> (Uuid, u64) {
    static PROCESS: LazyLock<Uuid> = LazyLock::new(Uuid::new_v4);
    (*PROCESS, id)
}

impl DownloadJournal {
    pub fn new(endpoint: Endpoint) -> Self {
        #[cfg(not(test))]
        let directory = dirs::home_dir().map(|home| home.join(".ITerm/downloads"));
        #[cfg(test)]
        let directory = {
            static TEMP: LazyLock<tempfile::TempDir> =
                LazyLock::new(|| tempfile::tempdir().unwrap());
            Some(TEMP.path().join("downloads"))
        };
        Self {
            directory,
            endpoint,
        }
    }

    fn root(&self) -> Result<PathBuf, String> {
        Ok(self
            .directory
            .as_ref()
            .ok_or_else(|| tr("settings-no-home"))?
            .join(key(&self.endpoint)))
    }

    fn catalog(&self) -> Result<(PathBuf, File), String> {
        let root = self.root()?;
        create_directories(&root, true).map_err(state_error)?;
        let file = lock_options()
            .create(true)
            .open(root.join("catalog.lock"))
            .map_err(state_error)?;
        file.lock().map_err(state_error)?;
        Ok((root, file))
    }

    fn read(&self, root: &Path, id: Uuid) -> Result<Record, String> {
        let file = File::open(root.join(format!("{id}.json"))).map_err(|e| {
            if e.kind() == io::ErrorKind::NotFound {
                tr("files-download-job-missing")
            } else {
                state_error(e)
            }
        })?;
        let record: Record = serde_json::from_reader(BufReader::new(file)).map_err(state_error)?;
        if record.id != id
            || record.version != 1
            || record.endpoint != self.endpoint
            || !valid_directory(&record.remote)
            || !Path::new(&record.directory).is_absolute()
            || portable_filename(&record.name) != record.name
            || (record.partial_identity.is_none()
                && (record.checkpoint.is_some() || record.candidate.is_some()))
            || record
                .candidate
                .is_some_and(|copy| record.candidate_name(copy) == record.partial_name())
        {
            return Err(invalid());
        }
        Ok(record)
    }

    // Caller holds the catalog while opening this path. An old lock cannot be unlinked
    // and replaced by a new lock between opening it and obtaining exclusive ownership.
    fn try_lock(&self, root: &Path, id: Uuid) -> Result<Option<File>, String> {
        let lock = lock_options()
            .create(true)
            .open(root.join(format!("{id}.lock")))
            .map_err(state_error)?;
        match lock.try_lock() {
            Ok(()) => Ok(Some(lock)),
            Err(fs::TryLockError::WouldBlock) => Ok(None),
            Err(fs::TryLockError::Error(e)) => Err(state_error(e)),
        }
    }

    fn lock(&self, root: &Path, id: Uuid) -> Result<File, String> {
        self.try_lock(root, id)?
            .ok_or_else(|| tr("files-download-already-active"))
    }

    pub fn create(
        &self,
        id: Uuid,
        remote: String,
        name: String,
        directory: PathBuf,
    ) -> Result<DownloadLease, String> {
        if !valid_directory(&remote) {
            return Err(invalid());
        }
        let directory = std::path::absolute(directory).map_err(state_error)?;
        create_directories(&directory, false).map_err(state_error)?;
        let dir = Directory::open(&directory).map_err(state_error)?;
        let (root, _catalog) = self.catalog()?;
        let lock = self.lock(&root, id)?;
        if root
            .join(format!("{id}.json"))
            .try_exists()
            .map_err(state_error)?
        {
            return Err(invalid());
        }
        let partial = Uuid::new_v4();
        let directory_identity = dir.identity().map_err(state_error)?;
        let record = Record {
            version: 1,
            id,
            endpoint: self.endpoint.clone(),
            remote,
            name: portable_filename(&name).into(),
            partial,
            partial_identity: None,
            directory: directory.into_os_string(),
            directory_identity,
            checkpoint: None,
            connection: None,
            candidate: None,
        };
        let mut lease = DownloadLease {
            record,
            journal: self.clone(),
            _lock: lock,
            directory: dir,
            partial: Entry::Missing,
            cleanup_empty: false,
        };
        // Persist the intended random basename first. A crash during exclusive creation
        // leaves a discoverable zero-byte job, even before we can identify its file.
        drop(_catalog);
        lease.persist()?;
        lease.create_partial()?;
        lease.cleanup_empty = true;
        Ok(lease)
    }

    pub fn claim(&self, id: Uuid) -> Result<DownloadLease, String> {
        let mut lease = self.lock_existing(id)?;
        if lease.record.partial_identity.is_none() {
            lease.create_partial()?;
        }
        Ok(lease)
    }

    fn lock_existing(&self, id: Uuid) -> Result<DownloadLease, String> {
        let (root, _catalog) = self.catalog()?;
        // Discovery can race a checkpoint replacement. Only the reread under the job
        // lock describes what this worker owns.
        self.read(&root, id)?;
        let lock = self.lock(&root, id)?;
        let record = self.read(&root, id)?;
        drop(_catalog);
        self.lease(record, lock)
    }

    fn lease(&self, record: Record, lock: File) -> Result<DownloadLease, String> {
        let directory = Directory::open(Path::new(&record.directory)).map_err(state_error)?;
        if directory.identity().map_err(state_error)? != record.directory_identity {
            return Err(tr("files-download-directory-changed"));
        }
        let partial = match &record.partial_identity {
            Some(identity) => directory
                .entry(&record.partial_name(), identity, true)
                .map_err(state_error)?,
            None => Entry::Missing,
        };
        Ok(DownloadLease {
            record,
            journal: self.clone(),
            _lock: lock,
            directory,
            partial,
            cleanup_empty: false,
        })
    }

    pub fn pending(&self) -> Result<Vec<PendingDownload>, String> {
        let root = self.root()?;
        let entries = match fs::read_dir(&root) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(state_error(e)),
        };
        let mut jobs = Vec::new();
        for entry in entries {
            let path = entry.map_err(state_error)?.path();
            if path.extension().is_none_or(|ext| ext != "json") {
                continue;
            }
            let Some(id) = path
                .file_stem()
                .and_then(|s| s.to_str())
                .and_then(|s| s.parse().ok())
            else {
                continue;
            };
            match self.inspect(&path, id) {
                Ok(Some(job)) => jobs.push(job),
                Ok(None) => (),
                Err(error) => eprintln!("{}: {error}", path.display()),
            }
        }
        Ok(jobs)
    }

    fn inspect(&self, path: &Path, id: Uuid) -> Result<Option<PendingDownload>, String> {
        let (root, catalog) = self.catalog()?;
        if !path.try_exists().map_err(state_error)? {
            return Ok(None);
        }
        let lock = self.try_lock(&root, id)?;
        let record = self.read(&root, id)?;
        let pending = record.pending(lock.is_none());
        drop(catalog);
        // A crash can leave a completed rename or two hard links. Inspect destinations
        // only for idle publication attempts, never while holding the catalog lock.
        // Keep the job visible if a removable disk is missing or access is denied.
        if let Some(lock) = lock
            && record.candidate.is_some()
            && matches!(
                self.lease(record, lock)
                    .and_then(|mut lease| lease.published()),
                Ok(Some(_))
            )
        {
            return Ok(None);
        }
        Ok(Some(pending))
    }

    pub fn discard(&self, id: Uuid) -> Result<Option<PathBuf>, String> {
        let mut lease = self.lock_existing(id)?;
        if let Some(saved) = lease.published()? {
            return Ok(Some(saved));
        }
        lease.unlink_owned()?;
        lease.remove_record()?;
        Ok(None)
    }
}

pub(super) struct DownloadLease {
    journal: DownloadJournal,
    record: Record,
    _lock: File,
    directory: Directory,
    partial: Entry,
    cleanup_empty: bool,
}

impl DownloadLease {
    pub fn checkpoint(&self) -> Option<DownloadCheckpoint> {
        self.record.checkpoint
    }

    pub fn remote(&self) -> &str {
        &self.record.remote
    }

    pub fn same_connection(&self, id: u64) -> bool {
        self.record.connection == Some(live_connection(id))
    }

    pub fn keep(&mut self) {
        self.cleanup_empty = false;
    }

    fn check_directory(&self) -> Result<(), String> {
        let current = Directory::open(Path::new(&self.record.directory))
            .and_then(|d| d.identity())
            .map_err(state_error)?;
        if current != self.record.directory_identity {
            return Err(tr("files-download-directory-changed"));
        }
        Ok(())
    }

    fn create_partial(&mut self) -> Result<(), String> {
        self.check_directory()?;
        // An interrupted creation with no committed identity can only be retried
        // at an unused name. Never adopt, truncate or unlink an ambiguous occupant.
        let partial = self
            .directory
            .create(&self.record.partial_name())
            .map_err(|e| {
                if e.kind() == io::ErrorKind::AlreadyExists {
                    tr("files-download-partial-changed")
                } else {
                    state_error(e)
                }
            })?;
        self.record.partial_identity = Some(Identity::of(&partial).map_err(state_error)?);
        self.partial = Entry::Owned(partial);
        self.directory.sync().map_err(state_error)?;
        self.persist()
    }

    fn entry(&self, name: &str) -> Result<Entry, String> {
        let Some(expected) = &self.record.partial_identity else {
            return Ok(Entry::Changed);
        };
        self.directory
            .entry(name, expected, false)
            .map_err(state_error)
    }

    fn owned(&self) -> Result<&File, String> {
        self.check_directory()?;
        match (&self.partial, self.entry(&self.record.partial_name())?) {
            (Entry::Owned(open), Entry::Owned(_)) => Ok(open),
            (_, Entry::Missing) => Err(tr("files-download-partial-missing")),
            _ => Err(tr("files-download-partial-changed")),
        }
    }

    pub fn file(&self) -> Result<File, String> {
        self.owned()?.try_clone().map_err(state_error)
    }

    fn persist(&self) -> Result<(), String> {
        let root = self.journal.root()?;
        let mut file = NamedTempFile::new_in(&root).map_err(state_error)?;
        file.write_all(&serde_json::to_vec(&self.record).map_err(state_error)?)
            .map_err(state_error)?;
        file.as_file().sync_all().map_err(state_error)?;
        // Keep readers out of the short replacement interval, including on
        // Windows filesystems with restrictions on replacing an open file.
        let (_, catalog) = self.journal.catalog()?;
        file.persist(root.join(format!("{}.json", self.record.id)))
            .map_err(state_error)?;
        drop(catalog);
        sync_path(&root).map_err(state_error)
    }

    pub fn save(&mut self, checkpoint: DownloadCheckpoint, connection: u64) -> Result<(), String> {
        let file = self.owned()?;
        if file.metadata().map_err(state_error)?.len() < checkpoint.completed {
            return Err(tr("files-download-partial-changed"));
        }
        // Core flushes and syncs the contiguous bytes before calling this checkpoint sink.
        self.record.checkpoint = Some(checkpoint);
        self.record.connection = Some(live_connection(connection));
        self.record.candidate = None;
        self.persist()
    }

    fn unlink_owned(&self) -> Result<(), String> {
        self.check_directory()?;
        let name = self.record.partial_name();
        if let Entry::Owned(_handle) = self.entry(&name)? {
            self.directory.unlink(&name).map_err(state_error)?;
        }
        self.directory.sync().map_err(state_error)
    }

    fn remove_record(&mut self) -> Result<(), String> {
        self.keep();
        let (root, _catalog) = self.journal.catalog()?;
        let id = self.record.id;
        fs::remove_file(root.join(format!("{id}.json"))).map_err(state_error)?;
        fs::remove_file(root.join(format!("{id}.lock"))).map_err(state_error)?;
        sync_path(&root).map_err(state_error)
    }

    // Handle both an exclusive rename and a no-clobber hard link whose old name
    // survived. An unrelated file at an attempted candidate never counts as success.
    pub fn published(&mut self) -> Result<Option<PathBuf>, String> {
        let Some(copy) = self.record.candidate else {
            return Ok(None);
        };
        self.check_directory()?;
        let name = self.record.candidate_name(copy);
        if let Entry::Owned(_final_file) = self.entry(&name)? {
            // Make the final link durable before removing either the partial or record.
            self.directory.sync().map_err(state_error)?;
            self.unlink_owned()?;
            self.remove_record()?;
            Ok(Some(Path::new(&self.record.directory).join(name)))
        } else {
            Ok(None)
        }
    }

    pub fn publish(&mut self) -> Result<PathBuf, String> {
        self.keep();
        if let Some(path) = self.published()? {
            return Ok(path);
        }
        let mut copy = self.record.candidate.unwrap_or(0);
        let partial = self.record.partial_name();
        let completed = self.record.checkpoint.ok_or_else(invalid)?.completed;
        self.owned()?.sync_all().map_err(state_error)?;
        loop {
            let name = self.record.candidate_name(copy);
            if name != partial {
                self.record.candidate = Some(copy);
                self.persist()?;
                // Re-check after syncing the intent, immediately before exposing a final name.
                if self.owned()?.metadata().map_err(state_error)?.len() != completed {
                    return Err(tr("files-download-partial-changed"));
                }
                match self.directory.publish(&partial, &name) {
                    Ok(()) => {
                        return self
                            .published()?
                            .ok_or_else(|| tr("files-download-partial-changed"));
                    }
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
                    Err(e) => return Err(state_error(e)),
                }
            }
            copy = copy.checked_add(1).ok_or_else(invalid)?;
        }
    }
}

impl Drop for DownloadLease {
    fn drop(&mut self) {
        if self.cleanup_empty
            && self.record.checkpoint.is_none_or(|c| c.completed == 0)
            && self.unlink_owned().is_ok()
        {
            let _ = self.remove_record();
        }
    }
}
