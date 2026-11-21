//! Local checkpoints for uploads. The catalog lock serializes short record discovery and
//! removal operations. A separate OS file lock lives for the duration of each upload, and
//! is released automatically when the process exits or its transfer future is dropped.

use std::{
    ffi::OsString,
    fmt::Write,
    fs::{self, File, OpenOptions},
    io::{self, BufReader},
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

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
pub(crate) struct PendingUpload {
    pub id: Uuid,
    pub local: PathBuf,
    pub directory: String,
    pub completed: u64,
    pub total: u64,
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
    pub partial: Uuid,
    pub owned: bool,
    pub completed: u64,
}

impl Record {
    pub fn pending(&self) -> PendingUpload {
        PendingUpload {
            id: self.id,
            local: PathBuf::from(&self.local),
            directory: self.directory.clone(),
            total: self.source.length,
            completed: self.completed,
        }
    }
}

// JSON encodes field boundaries unambiguously. Both keys contain only strings
// and scalar values with infallible JSON representations.
fn key(value: &impl Serialize) -> String {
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

fn lock_file(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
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
        let catalog = lock_file(&root.join("catalog.lock")).map_err(state_error)?;
        catalog.lock().map_err(state_error)?;
        Ok(catalog)
    }

    fn records(&self) -> Result<Vec<Record>, String> {
        let mut records = Vec::new();
        for entry in fs::read_dir(self.root()?).map_err(state_error)? {
            let path = entry.map_err(state_error)?.path();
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

    fn job_lock(&self, id: Uuid) -> Result<File, String> {
        let lock = lock_file(&self.root()?.join(format!("{id}.lock"))).map_err(state_error)?;
        match lock.try_lock() {
            Ok(()) => Ok(lock),
            Err(fs::TryLockError::WouldBlock) => Err(tr("files-upload-already-active")),
            Err(fs::TryLockError::Error(error)) => Err(state_error(error)),
        }
    }

    pub fn prepare(
        &self,
        local: PathBuf,
        directory: String,
        name: String,
    ) -> Result<UploadLease, String> {
        let source =
            SourceVersion::read(&local).map_err(|e| operation_error("files-upload-failed", e))?;
        let _catalog = self.catalog()?;
        let existing = self.read(&self.path(&directory, &name)?)?;
        if existing
            .as_ref()
            .is_some_and(|record| record.source != source)
        {
            return Err(tr("files-upload-source-changed"));
        }
        let fresh = existing.is_none();
        let record = existing.unwrap_or_else(|| Record {
            id: Uuid::new_v4(),
            endpoint: self.endpoint.clone(),
            directory,
            name,
            local: local.into_os_string(),
            source,
            partial: Uuid::new_v4(),
            owned: false,
            completed: 0,
        });
        let lock = self.job_lock(record.id)?;
        let lease = UploadLease {
            record,
            journal: self.clone(),
            _job: lock,
            fresh,
        };
        if fresh {
            lease.save().map_err(state_error)?;
        }
        Ok(lease)
    }

    pub fn find(&self, id: Uuid) -> Result<Option<UploadLease>, String> {
        let _catalog = self.catalog()?;
        let Some(record) = self.records()?.into_iter().find(|r| r.id == id) else {
            return Ok(None);
        };
        Ok(Some(UploadLease {
            _job: self.job_lock(id)?,
            record,
            journal: self.clone(),
            fresh: false,
        }))
    }

    fn remove(&self, record: &Record) -> Result<(), String> {
        let id = record.id;
        let root = self.root()?;
        fs::remove_file(self.path(&record.directory, &record.name)?).map_err(state_error)?;
        fs::remove_file(root.join(format!("{id}.lock"))).map_err(state_error)
    }
}

pub(super) struct UploadLease {
    pub record: Record,
    journal: UploadJournal,
    _job: File,
    pub fresh: bool,
}

impl UploadLease {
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
    pub(crate) async fn pending_uploads(&self) -> Result<Vec<PendingUpload>, String> {
        let journal = self.uploads.clone();
        tokio::task::spawn_blocking(move || {
            let _catalog = journal.catalog()?;
            let mut records: Vec<_> = journal
                .records()?
                .into_iter()
                .map(|r| r.pending())
                .collect();
            records.sort_by(|a, b| (&a.directory, &a.local).cmp(&(&b.directory, &b.local)));
            Ok(records)
        })
        .await
        .map_err(state_error)?
    }

    pub(crate) async fn forget_upload(&self, id: Uuid) -> Result<(), String> {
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
