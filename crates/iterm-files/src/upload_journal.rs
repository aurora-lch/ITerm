//! Local checkpoints for uploads. The catalog lock serializes short record discovery and
//! removal operations. Queued files share a batch lock until dispatch takes an individual
//! job lock. The OS releases both kinds of locks if the process exits.

use std::{
    collections::HashMap,
    ffi::OsString,
    fmt::Write,
    fs::{self, File, OpenOptions},
    io::{self, BufReader},
    path::{Path, PathBuf},
    sync::Arc,
    time::UNIX_EPOCH,
};

use iterm_core::sftp::UploadLayout;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;
use uuid::Uuid;

use super::{FilesBackend, operation_error};
use crate::i18n::tr;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Endpoint {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub host_key: String,
}

#[derive(Clone)]
pub(super) struct UploadJournal {
    pub directory: Option<PathBuf>,
    pub endpoint: Endpoint,
}

#[derive(Clone, Debug)]
pub struct PendingUpload {
    pub id: Uuid,
    pub local: PathBuf,
    pub directory: String,
    pub relay_name: Option<String>,
    pub completed: u64,
    pub total: u64,
    pub active: bool,
}

#[derive(PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct SourceVersion {
    canonical: OsString,
    pub length: u64,
    modified_ns: i128,
    #[cfg(windows)]
    created: u64,
    #[cfg(unix)]
    device: u64,
    #[cfg(unix)]
    inode: u64,
    #[cfg(unix)]
    changed: (i64, i64),
}

impl SourceVersion {
    pub fn read(path: &Path) -> io::Result<Self> {
        let canonical = path.canonicalize()?;
        let metadata = canonical.metadata()?;
        if !metadata.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                tr("files-upload-regular"),
            ));
        }
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Ok(Self {
            canonical: canonical.into_os_string(),
            length: metadata.len(),
            modified_ns: match metadata.modified()?.duration_since(UNIX_EPOCH) {
                Ok(elapsed) => elapsed.as_nanos() as i128,
                Err(before) => -(before.duration().as_nanos() as i128),
            },
            #[cfg(windows)]
            created: std::os::windows::fs::MetadataExt::creation_time(&metadata),
            #[cfg(unix)]
            device: metadata.dev(),
            #[cfg(unix)]
            inode: metadata.ino(),
            #[cfg(unix)]
            changed: (metadata.ctime(), metadata.ctime_nsec()),
        })
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct Record {
    id: Uuid,
    endpoint: Endpoint,
    directory: String,
    pub name: String,
    // OsString retains non-UTF-8 parent directories through JSON serialization.
    local: OsString,
    pub source: SourceVersion,
    #[serde(default)]
    relay: bool,
    pub partial: Uuid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    queue_owner: Option<Uuid>,
    pub owned: bool,
    pub completed: u64,
    /// WRITE layout of the owned partial. Records from earlier versions have
    /// none: their partials were written with [`UploadLayout::V1`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    layout: Option<UploadLayout>,
}

impl Record {
    /// The layout for the next attempt. An owned partial keeps the layout it was
    /// written with; a partial about to be created records the current one,
    /// which the first checkpoint persists together with ownership.
    pub fn attempt_layout(&mut self) -> UploadLayout {
        if self.owned {
            self.partial_layout()
        } else {
            *self.layout.insert(UploadLayout::CURRENT)
        }
    }

    /// The layout an owned partial was written with.
    pub fn partial_layout(&self) -> UploadLayout {
        self.layout.unwrap_or(UploadLayout::V1)
    }

    pub fn pending(&self) -> PendingUpload {
        PendingUpload {
            id: self.id,
            local: PathBuf::from(&self.local),
            directory: self.directory.clone(),
            relay_name: self.relay.then(|| self.name.clone()),
            total: self.source.length,
            completed: self.completed,
            active: false,
        }
    }
}

// JSON encodes field boundaries unambiguously. Both keys contain only strings
// and scalar values with infallible JSON representations.
pub(super) fn key(value: &impl Serialize) -> String {
    let input = serde_json::to_vec(value).expect("serializable upload identity");
    let mut hex = String::with_capacity(64);
    for byte in Sha256::digest(input) {
        write!(&mut hex, "{byte:02x}").expect("writing to a String");
    }
    hex
}

fn state_error(error: impl std::fmt::Display) -> String {
    operation_error("files-upload-journal-failed", error)
}

pub(super) fn lock_options() -> OpenOptions {
    let mut options = OpenOptions::new();
    options.read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
}

fn try_lock(lock: File) -> Result<Option<File>, String> {
    match lock.try_lock() {
        Ok(()) => Ok(Some(lock)),
        Err(fs::TryLockError::WouldBlock) => Ok(None),
        Err(fs::TryLockError::Error(error)) => Err(state_error(error)),
    }
}

impl UploadJournal {
    pub fn new(endpoint: Endpoint) -> Self {
        #[cfg(not(test))]
        let directory = dirs::home_dir().map(|home| home.join(".ITerm").join("uploads"));
        #[cfg(test)]
        let directory = {
            static TEMP: std::sync::LazyLock<tempfile::TempDir> =
                std::sync::LazyLock::new(|| tempfile::tempdir().unwrap());
            Some(TEMP.path().join("uploads"))
        };
        Self {
            directory,
            endpoint,
        }
    }

    fn root(&self) -> Result<PathBuf, String> {
        let directory = self
            .directory
            .as_ref()
            .ok_or_else(|| tr("settings-no-home"))?;
        Ok(directory.join(key(&self.endpoint)))
    }

    fn path(&self, directory: &str, name: &str) -> Result<PathBuf, String> {
        Ok(self
            .root()?
            .join(format!("{}.json", key(&(directory, name)))))
    }

    fn read(&self, path: &Path) -> Result<Option<Record>, String> {
        let file = match File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(state_error(error)),
        };
        let record: Record = serde_json::from_reader(BufReader::new(file)).map_err(state_error)?;
        if record.endpoint != self.endpoint || self.path(&record.directory, &record.name)? != path {
            return Err(tr("files-upload-invalid-record"));
        }
        Ok(Some(record))
    }

    fn catalog(&self) -> Result<File, String> {
        let root = self.root()?;
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.recursive(true).create(&root).map_err(state_error)?;
        let catalog = lock_options()
            .create(true)
            .open(root.join("catalog.lock"))
            .map_err(state_error)?;
        catalog.lock().map_err(state_error)?;
        Ok(catalog)
    }

    fn records(&self) -> Result<Vec<Record>, String> {
        let mut records = Vec::new();
        for entry in fs::read_dir(self.root()?).map_err(state_error)? {
            let path = entry.map_err(state_error)?.path();
            if path.extension().is_some_and(|ext| ext == "batch")
                && let Some(id) = path
                    .file_stem()
                    .and_then(|name| name.to_str())
                    .and_then(|name| name.parse().ok())
            {
                self.batch_active(id)?;
                continue;
            }
            if path.extension().is_none_or(|ext| ext != "json") {
                continue;
            }
            match self.read(&path) {
                Ok(Some(record)) => records.push(record),
                Ok(None) => (),
                // Leave an unreadable record in place. Preparing its destination still
                // reports the error, while other valid transfers remain recoverable.
                Err(error) => eprintln!("{}: {error}", path.display()),
            }
        }
        Ok(records)
    }

    fn try_job_lock(&self, id: Uuid) -> Result<Option<File>, String> {
        let lock = lock_options()
            .create(true)
            .open(self.root()?.join(format!("{id}.lock")))
            .map_err(state_error)?;
        try_lock(lock)
    }

    // Files in this private directory belong to this destination account. Keep the
    // remote name in the journal so local filesystem naming rules do not alter it.
    pub(super) fn relay_file(&self) -> Result<NamedTempFile, String> {
        let _catalog = self.catalog()?;
        tempfile::Builder::new()
            .prefix(".relay-")
            .tempfile_in(self.root()?)
            .map_err(state_error)
    }

    fn start_batch(&self, runtime: tokio::runtime::Handle) -> Result<Arc<BatchOwner>, String> {
        let _catalog = self.catalog()?;
        let id = Uuid::new_v4();
        let lock = lock_options()
            .create_new(true)
            .open(self.root()?.join(format!("{id}.batch")))
            .map_err(state_error)?;
        lock.lock().map_err(state_error)?;
        Ok(Arc::new(BatchOwner {
            id,
            lock: Some(lock),
            journal: self.clone(),
            runtime,
        }))
    }

    // Called under the catalog lock. A UUID belongs to exactly one batch and is never reused.
    // An unlocked marker can survive a process crash. Owning its lock makes removal safe.
    fn batch_active(&self, id: Uuid) -> Result<bool, String> {
        let path = self.root()?.join(format!("{id}.batch"));
        let file = match lock_options().open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(state_error(error)),
        };
        let Some(_lock) = try_lock(file)? else {
            return Ok(true);
        };
        fs::remove_file(path).map_err(state_error)?;
        Ok(false)
    }

    fn require_available(&self, record: &Record) -> Result<(), String> {
        if let Some(owner) = record.queue_owner
            && self.batch_active(owner)?
        {
            return Err(tr("files-upload-already-active"));
        }
        Ok(())
    }

    fn job_lock(&self, id: Uuid) -> Result<File, String> {
        self.try_job_lock(id)?
            .ok_or_else(|| tr("files-upload-already-active"))
    }

    #[cfg(test)]
    pub fn prepare(
        &self,
        local: PathBuf,
        directory: String,
        name: String,
    ) -> Result<UploadLease, String> {
        self.reserve(local, directory, name, false, None)
    }

    fn reserve(
        &self,
        local: PathBuf,
        directory: String,
        name: String,
        relay: bool,
        owner: Option<&Arc<BatchOwner>>,
    ) -> Result<UploadLease, String> {
        let source =
            SourceVersion::read(&local).map_err(|e| operation_error("files-upload-failed", e))?;
        let _catalog = self.catalog()?;
        let path = self.path(&directory, &name)?;
        let existing = self.read(&path)?;
        let fresh = existing.is_none();
        let (mut record, lock) = if let Some(discovered) = existing {
            let (record, lock) = self.lock_existing(discovered)?;
            if record.source != source || record.relay != relay {
                return Err(tr("files-upload-source-changed"));
            }
            (record, lock)
        } else {
            // Creation and removal require the catalog lock, so this destination
            // remains vacant until the first checkpoint has been persisted.
            let record = Record {
                id: Uuid::new_v4(),
                endpoint: self.endpoint.clone(),
                directory,
                name,
                local: local.into_os_string(),
                source,
                relay,
                partial: Uuid::new_v4(),
                queue_owner: None,
                owned: false,
                completed: 0,
                layout: None,
            };
            let lock = self.job_lock(record.id)?;
            (record, lock)
        };
        let next_owner = owner.map(|batch| batch.id);
        let changed = fresh || record.queue_owner != next_owner;
        record.queue_owner = next_owner;
        let lease = UploadLease {
            record,
            journal: self.clone(),
            lock: match owner {
                Some(owner) => LeaseLock::Queued(owner.clone()),
                None => LeaseLock::Running { _lock: lock },
            },
            fresh,
        };
        if changed {
            lease.save().map_err(state_error)?;
        }
        Ok(lease)
    }

    fn lock_existing(&self, discovered: Record) -> Result<(Record, File), String> {
        // Progress saves hold the job lock independently of the catalog. The
        // discovery snapshot may predate the prior owner's last acknowledged write.
        let lock = self.job_lock(discovered.id)?;
        let path = self.path(&discovered.directory, &discovered.name)?;
        let record = self
            .read(&path)?
            .filter(|record| record.id == discovered.id)
            .ok_or_else(|| tr("files-upload-invalid-record"))?;
        self.require_available(&record)?;
        Ok((record, lock))
    }

    pub fn find(&self, id: Uuid) -> Result<Option<UploadLease>, String> {
        let _catalog = self.catalog()?;
        let Some(record) = self.records()?.into_iter().find(|r| r.id == id) else {
            return Ok(None);
        };
        let (record, lock) = self.lock_existing(record)?;
        Ok(Some(UploadLease {
            lock: LeaseLock::Running { _lock: lock },
            record,
            journal: self.clone(),
            fresh: false,
        }))
    }

    fn remove(&self, record: &Record) -> Result<(), String> {
        let id = record.id;
        let root = self.root()?;
        if record.relay {
            let local = Path::new(&record.local);
            if local.parent() != Some(root.as_path())
                || !local
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with(".relay-"))
            {
                return Err(tr("files-upload-invalid-record"));
            }
            match SourceVersion::read(local) {
                Ok(version) if version == record.source => {
                    fs::remove_file(local).map_err(state_error)?
                }
                // Forgetting a task must not delete a file that replaced its saved copy.
                Ok(_) => (),
                Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                Err(error) => return Err(state_error(error)),
            }
        }
        fs::remove_file(self.path(&record.directory, &record.name)?).map_err(state_error)?;
        fs::remove_file(root.join(format!("{id}.lock"))).map_err(state_error)
    }
}

struct BatchOwner {
    id: Uuid,
    lock: Option<File>,
    journal: UploadJournal,
    runtime: tokio::runtime::Handle,
}

impl Drop for BatchOwner {
    fn drop(&mut self) {
        // Release ownership immediately even if the UI thread is closing a tab. Reap the
        // marker on the blocking pool. Journal discovery also reaps markers left by a crash.
        drop(self.lock.take());
        let journal = self.journal.clone();
        let id = self.id;
        self.runtime.spawn_blocking(move || {
            let Ok(_catalog) = journal.catalog() else {
                return;
            };
            let _ = journal.batch_active(id);
        });
    }
}

enum LeaseLock {
    Queued(Arc<BatchOwner>),
    Running { _lock: File },
}

pub struct UploadLease {
    pub(super) record: Record,
    journal: UploadJournal,
    lock: LeaseLock,
    pub fresh: bool,
}

impl UploadLease {
    pub(super) fn claim(mut self, endpoint: &Endpoint) -> Result<Self, String> {
        // Check both queued and already locked jobs before changing queue ownership.
        // Reconnecting to the same account and host key is allowed.
        if self.record.endpoint != *endpoint {
            return Err(tr("files-endpoint-mismatch"));
        }
        if let LeaseLock::Queued(owner) = &self.lock {
            let _catalog = self.journal.catalog()?;
            let job = self.journal.job_lock(self.record.id)?;
            let path = self
                .journal
                .path(&self.record.directory, &self.record.name)?;
            let mut record = self
                .journal
                .read(&path)?
                .filter(|record| {
                    record.id == self.record.id && record.queue_owner == Some(owner.id)
                })
                .ok_or_else(|| tr("files-upload-invalid-record"))?;
            record.queue_owner = None;
            self.record = record;
            self.save().map_err(state_error)?;
            self.lock = LeaseLock::Running { _lock: job };
        }
        Ok(self)
    }

    pub fn pending(&self) -> PendingUpload {
        self.record.pending()
    }

    pub fn save(&self) -> io::Result<()> {
        let root = self.journal.root().map_err(io::Error::other)?;
        let file = NamedTempFile::new_in(&root)?;
        serde_json::to_writer(file.as_file(), &self.record)?;
        file.as_file().sync_all()?;
        let path = self
            .journal
            .path(&self.record.directory, &self.record.name)
            .map_err(io::Error::other)?;
        file.persist(path)?;
        Ok(())
    }

    pub fn remove(&self) -> Result<(), String> {
        let _catalog = self.journal.catalog()?;
        self.journal.remove(&self.record)
    }
}

impl FilesBackend {
    // Both paths run on the blocking pool. A batch holds a single descriptor while its
    // records are queued, then dispatch promotes only the active job to its own lock.
    pub fn reserve_batch(
        &self,
        paths: Vec<PathBuf>,
        directory: &str,
    ) -> Vec<Result<UploadLease, String>> {
        let owner = self.uploads.start_batch(self.runtime.clone());
        paths
            .into_iter()
            .map(|local| match &owner {
                Ok(owner) => self.reserve_source(local, directory, None, Some(owner)),
                Err(error) => Err(error.clone()),
            })
            .collect()
    }

    pub fn reserve_upload(
        &self,
        local: PathBuf,
        directory: &str,
        relay_name: Option<&str>,
    ) -> Result<UploadLease, String> {
        self.reserve_source(local, directory, relay_name, None)
    }

    fn reserve_source(
        &self,
        local: PathBuf,
        directory: &str,
        relay_name: Option<&str>,
        owner: Option<&Arc<BatchOwner>>,
    ) -> Result<UploadLease, String> {
        let name = relay_name
            .or_else(|| local.file_name().and_then(|name| name.to_str()))
            .ok_or_else(|| tr("files-utf8-name-required"))?
            .to_owned();
        if name.contains('\\') {
            return Err(tr("files-backslash-in-name"));
        }
        let path = super::operations::mutation_path(directory, &name)?;
        let (parent, _) = path.rsplit_once('/').expect("absolute remote path");
        let parent = if parent.is_empty() { "/" } else { parent };
        let local =
            std::path::absolute(local).map_err(|e| operation_error("files-upload-failed", e))?;
        self.uploads
            .reserve(local, parent.to_owned(), name, relay_name.is_some(), owner)
    }

    /// Claim only the selected saved job, even when another client has since
    /// started a new upload with the same destination name.
    pub fn claim_upload(&self, id: Uuid) -> Result<UploadLease, String> {
        self.uploads
            .find(id)?
            .ok_or_else(|| tr("files-upload-invalid-record"))
    }

    pub async fn pending_uploads(&self) -> Result<Vec<PendingUpload>, String> {
        let journal = self.uploads.clone();
        tokio::task::spawn_blocking(move || {
            let _catalog = journal.catalog()?;
            let mut batch_activity = HashMap::new();
            let mut records: Vec<_> = journal
                .records()?
                .into_iter()
                .map(|record| {
                    let mut pending = record.pending();
                    let queued = if let Some(owner) = record.queue_owner {
                        match batch_activity.entry(owner) {
                            std::collections::hash_map::Entry::Occupied(entry) => *entry.get(),
                            std::collections::hash_map::Entry::Vacant(entry) => {
                                *entry.insert(journal.batch_active(owner)?)
                            }
                        }
                    } else {
                        false
                    };
                    pending.active = queued || journal.try_job_lock(record.id)?.is_none();
                    Ok::<_, String>(pending)
                })
                .collect::<Result<_, _>>()?;
            records.sort_by(|a, b| (&a.directory, &a.local).cmp(&(&b.directory, &b.local)));
            Ok(records)
        })
        .await
        .map_err(state_error)?
    }

    pub async fn forget_upload(&self, id: Uuid) -> Result<(), String> {
        let journal = self.uploads.clone();
        tokio::task::spawn_blocking(move || {
            if let Some(lease) = journal.find(id)? {
                lease.remove()?;
            }
            Ok(())
        })
        .await
        .map_err(state_error)?
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locking_a_discovered_record_reads_the_last_owners_final_checkpoint() {
        let temp = tempfile::tempdir().unwrap();
        let journal = UploadJournal {
            directory: Some(temp.path().join("uploads")),
            endpoint: Endpoint {
                host: "example".into(),
                port: 22,
                username: "user".into(),
                host_key: "key".into(),
            },
        };
        let local = temp.path().join("a");
        fs::write(&local, b"contents").unwrap();
        let mut writer = journal.prepare(local, "/".into(), "a".into()).unwrap();
        let _catalog = journal.catalog().unwrap();
        let path = journal.path("/", "a").unwrap();
        let discovered = journal.read(&path).unwrap().unwrap();

        writer.record.owned = true;
        writer.record.completed = 6;
        writer.save().unwrap();
        drop(writer);

        let (locked, _job) = journal.lock_existing(discovered).unwrap();
        assert!(locked.owned);
        assert_eq!(locked.completed, 6);
    }

    #[test]
    fn records_keep_the_layout_their_partial_was_written_with() {
        let temp = tempfile::tempdir().unwrap();
        let journal = UploadJournal {
            directory: Some(temp.path().join("uploads")),
            endpoint: Endpoint {
                host: "example".into(),
                port: 22,
                username: "user".into(),
                host_key: "key".into(),
            },
        };
        let local = temp.path().join("a");
        fs::write(&local, b"contents").unwrap();
        let mut writer = journal.prepare(local, "/".into(), "a".into()).unwrap();

        // Earlier versions saved owned records without a layout field.
        writer.record.owned = true;
        let legacy = serde_json::to_value(&writer.record).unwrap();
        assert!(legacy.get("layout").is_none());
        let mut record: Record = serde_json::from_value(legacy).unwrap();
        assert_eq!(record.attempt_layout(), UploadLayout::V1);
        assert_eq!(record.partial_layout(), UploadLayout::V1);

        // A partial about to be created takes the current layout, which
        // persists with ownership and outlives later attempts.
        record.owned = false;
        assert_eq!(record.attempt_layout(), UploadLayout::CURRENT);
        record.owned = true;
        let mut saved: Record =
            serde_json::from_value(serde_json::to_value(&record).unwrap()).unwrap();
        assert_eq!(saved.partial_layout(), UploadLayout::CURRENT);
        assert_eq!(saved.attempt_layout(), UploadLayout::CURRENT);
    }

    #[tokio::test]
    async fn queued_jobs_are_exclusive_and_recover_independently_after_owner_loss() {
        let temp = tempfile::tempdir().unwrap();
        let journal = UploadJournal {
            directory: Some(temp.path().join("uploads")),
            endpoint: Endpoint {
                host: "example".into(),
                port: 22,
                username: "user".into(),
                host_key: "key".into(),
            },
        };
        let other = journal.clone();
        let owner = journal
            .start_batch(tokio::runtime::Handle::current())
            .unwrap();
        let owner_id = owner.id;
        let marker = journal.root().unwrap().join(format!("{owner_id}.batch"));
        let jobs = ["a", "b", "c", "d"].map(|name| {
            let local = temp.path().join(name);
            fs::write(&local, b"contents").unwrap();
            journal
                .reserve(local, "/".into(), name.into(), false, Some(&owner))
                .unwrap()
        });
        let [a, b, c, d] = jobs;
        // A rejected claim must not release one job from a still-active batch.
        let changed_key = Endpoint {
            host_key: "replacement".into(),
            ..journal.endpoint.clone()
        };
        let d_id = d.record.id;
        assert!(d.claim(&changed_key).is_err());
        assert!(other.find(d_id).is_err());
        assert!(other.find(b.record.id).is_err());
        assert!(
            other
                .prepare(temp.path().join("b"), "/".into(), "b".into())
                .is_err()
        );
        assert!(marker.exists());

        let active = a.claim(&journal.endpoint).unwrap();
        let a_id = active.record.id;
        assert!(other.find(a_id).is_err());
        drop(active);
        assert!(other.find(a_id).unwrap().is_some());
        assert!(other.find(c.record.id).is_err());

        // Hold the catalog to postpone normal cleanup, exposing the same unlocked
        // marker and persisted owner IDs that remain when a process exits abruptly.
        let catalog = journal.catalog().unwrap();
        drop((owner, b, c));
        assert!(marker.exists());
        assert!(!other.batch_active(owner_id).unwrap());
        assert!(!marker.exists());
        drop(catalog);
        assert!(other.find(d_id).unwrap().is_some());

        let b = other
            .prepare(temp.path().join("b"), "/".into(), "b".into())
            .unwrap();
        let c = other
            .prepare(temp.path().join("c"), "/".into(), "c".into())
            .unwrap();
        assert!(other.find(b.record.id).is_err());
        assert!(other.find(c.record.id).is_err());
    }
}
