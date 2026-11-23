//! Files in a retained destination directory. Never follow a partial or candidate symlink.
use std::{
    fs::{self, File},
    io,
    path::Path,
    time::SystemTime,
};

#[cfg(unix)]
use rustix::fs::{self as at, AtFlags, Mode, OFlags};
use serde::{Deserialize, Serialize};
#[cfg(windows)]
use std::path::PathBuf;

#[derive(PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Identity {
    volume: u64,
    index: u64,
    born: Option<SystemTime>,
}

impl Identity {
    pub(super) fn of(file: &File) -> io::Result<Self> {
        let metadata = file.metadata()?;
        #[cfg(unix)]
        let (volume, index) = {
            use std::os::unix::fs::MetadataExt;
            (metadata.dev(), metadata.ino())
        };
        #[cfg(windows)]
        let (volume, index) = {
            let info = winapi_util::file::information(file)?;
            (info.volume_serial_number(), info.file_index())
        };
        Ok(Self {
            volume,
            index,
            born: metadata.created().ok(),
        })
    }
}

pub(super) struct Directory {
    #[cfg(windows)]
    path: PathBuf,
    handle: File,
}

pub(super) enum Entry {
    Missing,
    Changed,
    Owned(File),
}

impl Directory {
    pub fn open(path: &Path) -> io::Result<Self> {
        let resolved = path.canonicalize()?;
        let path = resolved.as_path();
        #[cfg(unix)]
        let handle = at::open(
            path,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )?
        .into();
        #[cfg(windows)]
        let handle = {
            use std::os::windows::fs::OpenOptionsExt;
            // BACKUP_SEMANTICS opens directories; OPEN_REPARSE_POINT rejects redirected directories.
            // Deny delete-sharing to keep the directory at this path throughout the lease.
            let handle = File::options()
                .read(true)
                .share_mode(3)
                .custom_flags(0x02000000 | 0x00200000)
                .open(path)?;
            if !handle.metadata()?.is_dir() || path.symlink_metadata()?.file_type().is_symlink() {
                return Err(io::Error::from(io::ErrorKind::NotADirectory));
            }
            handle
        };
        Ok(Self {
            #[cfg(windows)]
            path: path.into(),
            handle,
        })
    }

    pub fn identity(&self) -> io::Result<Identity> {
        Identity::of(&self.handle)
    }

    pub fn sync(&self) -> io::Result<()> {
        #[cfg(unix)]
        sync_directory(&self.handle)?;
        Ok(())
    }

    pub fn create(&self, name: &str) -> io::Result<File> {
        #[cfg(unix)]
        return Ok(at::openat(
            &self.handle,
            name,
            OFlags::RDWR | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        )?
        .into());
        #[cfg(windows)]
        return File::options()
            .create_new(true)
            .read(true)
            .write(true)
            .open(self.path.join(name));
    }

    // First inspect the directory entry without following it. Only open a regular file
    // whose identity can match, then compare the handle (also opened without following links).
    pub fn entry(&self, name: &str, expected: &Identity, writable: bool) -> io::Result<Entry> {
        let result = self.open_entry(name, expected, writable);
        match result {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Entry::Missing),
            other => other,
        }
    }

    fn open_entry(&self, name: &str, expected: &Identity, writable: bool) -> io::Result<Entry> {
        #[cfg(unix)]
        let file: File = {
            let stat = at::statat(&self.handle, name, AtFlags::SYMLINK_NOFOLLOW)?;
            if at::FileType::from_raw_mode(stat.st_mode) != at::FileType::RegularFile
                || (stat.st_dev as u64, stat.st_ino as u64) != (expected.volume, expected.index)
            {
                return Ok(Entry::Changed);
            }
            let access = if writable {
                OFlags::RDWR
            } else {
                OFlags::RDONLY
            };
            at::openat(
                &self.handle,
                name,
                access | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
                Mode::empty(),
            )?
            .into()
        };
        #[cfg(windows)]
        let file = {
            use std::os::windows::fs::OpenOptionsExt;
            let path = self.path.join(name);
            if !path.symlink_metadata()?.is_file() {
                return Ok(Entry::Changed);
            }
            File::options()
                .read(true)
                .write(writable)
                .custom_flags(0x00200000)
                .open(path)?
        };
        if file.metadata()?.is_file() && Identity::of(&file)? == *expected {
            Ok(Entry::Owned(file))
        } else {
            Ok(Entry::Changed)
        }
    }

    pub fn unlink(&self, name: &str) -> io::Result<()> {
        #[cfg(unix)]
        return Ok(at::unlinkat(&self.handle, name, AtFlags::empty())?);
        #[cfg(windows)]
        return fs::remove_file(self.path.join(name));
    }

    pub fn publish(&self, from: &str, to: &str) -> io::Result<()> {
        #[cfg(unix)]
        {
            #[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
            match at::renameat_with(
                &self.handle,
                from,
                &self.handle,
                to,
                at::RenameFlags::NOREPLACE,
            ) {
                Ok(()) => return Ok(()),
                Err(
                    rustix::io::Errno::NOSYS
                    | rustix::io::Errno::INVAL
                    | rustix::io::Errno::OPNOTSUPP,
                ) => (),
                Err(error) => return Err(error.into()),
            }
            // The caller reconciles the second link and syncs the directory before
            // dropping the record. Both names can survive a crash at this boundary.
            Ok(at::linkat(
                &self.handle,
                from,
                &self.handle,
                to,
                AtFlags::empty(),
            )?)
        }
        #[cfg(windows)]
        {
            let mut partial = tempfile::TempPath::try_from_path(self.path.join(from))?;
            partial.disable_cleanup(true);
            partial
                .persist_noclobber(self.path.join(to))
                .map_err(|e| e.error)
        }
    }
}

// Sync directory creation from the first existing ancestor to the new leaf. A durable
// record in a directory whose own parent was never synced could disappear on power loss.
pub(super) fn create_directories(path: &Path, _private: bool) -> io::Result<()> {
    if path.is_dir() {
        return Ok(());
    }
    let parent = path.parent().ok_or(io::ErrorKind::NotFound)?;
    create_directories(parent, _private)?;
    #[cfg(unix)]
    let created = {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new()
            .mode(if _private { 0o700 } else { 0o777 })
            .create(path)
    };
    #[cfg(windows)]
    let created = fs::create_dir(path);
    match created {
        Ok(()) => (),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists && path.is_dir() => (),
        Err(e) => return Err(e),
    }
    sync_path(parent)
}

#[cfg(unix)]
fn sync_directory(file: &File) -> io::Result<()> {
    match at::fsync(file).map_err(io::Error::from) {
        // Some destination filesystems do not implement fsync on directories.
        Err(e)
            if e.kind() == io::ErrorKind::Unsupported
                || e.raw_os_error() == Some(rustix::io::Errno::INVAL.raw_os_error()) =>
        {
            Ok(())
        }
        result => result,
    }
}

pub(super) fn sync_path(_path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    sync_directory(&File::open(_path)?)?;
    Ok(())
}
