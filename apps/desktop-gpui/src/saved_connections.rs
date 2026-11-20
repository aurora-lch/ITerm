mod keychain;
#[cfg(test)]
mod tests;

use std::{
    env, fs,
    fs::{File, OpenOptions},
    io::{self, ErrorKind, Write},
    path::PathBuf,
    sync::Arc,
};

use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
use uuid::Uuid;

use keychain::{Passwords, SystemKeychain};

/// The on-disk schema is intentionally separate from the form and its password.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedConnection {
    pub id: Uuid,
    pub name: String,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub fingerprint: String,
    pub remember_password: bool,
}

impl SavedConnection {
    fn account(&self) -> String {
        // An edited or copied JSON entry must not redirect another login's password.
        serde_json::to_string(&(
            self.id,
            &self.host,
            self.port,
            &self.username,
            &self.fingerprint,
        ))
        .expect("strings, UUID and port serialize to JSON")
    }
}

#[derive(Clone)]
pub struct ConnectionStore {
    directory: PathBuf,
    passwords: Arc<dyn Passwords>,
}

impl ConnectionStore {
    pub fn from_home() -> Result<Self, String> {
        let home = env::home_dir().ok_or("Cannot locate your home directory.")?;
        Ok(Self::new(home.join(".ITerm")))
    }

    pub fn new(directory: PathBuf) -> Self {
        Self {
            directory,
            passwords: Arc::new(SystemKeychain),
        }
    }

    pub fn list(&self) -> Result<Vec<SavedConnection>, String> {
        let bytes = match fs::read(self.directory.join("connections.json")) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => return Err(format!("Could not read saved connections: {err}")),
        };
        serde_json::from_slice(&bytes).map_err(|err| {
            format!(
                "Invalid connections.json at line {}, column {}.",
                err.line(),
                err.column()
            )
        })
    }

    pub fn password(&self, profile: &SavedConnection) -> Result<Option<String>, String> {
        if !profile.remember_password {
            return Ok(None);
        }
        let _lock = self.lock()?;
        let account = profile.account();
        if self
            .list()?
            .iter()
            .any(|p| p.remember_password && p.account() == account)
        {
            self.passwords.read(&account)
        } else {
            Ok(None)
        }
    }

    /// `typed_password` replaces a remembered credential. A metadata-only edit
    /// keeps the existing Keychain entry, even if another instance just rotated it.
    pub fn save_edit(
        &self,
        profile: &SavedConnection,
        expected: Option<&SavedConnection>,
        typed_password: Option<&str>,
    ) -> Result<(), String> {
        let _lock = self.lock()?;
        let mut profiles = self.list()?;
        let index = profiles.iter().position(|p| p.id == profile.id);
        let current = index.map(|i| &profiles[i]);
        let account = profile.account();
        if current != expected || current.is_some_and(|p| p.account() != account) {
            return Err("The saved connection changed. Reopen the connection dialog.".into());
        }
        let was_remembered = current.is_some_and(|p| p.remember_password);
        if typed_password.is_some() && !profile.remember_password
            || profile.remember_password && !was_remembered && typed_password.is_none()
        {
            return Err("Enter a password to remember for this connection.".into());
        }
        let change_secret =
            typed_password.is_some() || (was_remembered && !profile.remember_password);
        if current == Some(profile) {
            if change_secret {
                self.passwords.write(&account, typed_password)?;
            }
            return Ok(());
        }
        match index {
            Some(i) => profiles[i] = profile.clone(),
            None => profiles.push(profile.clone()),
        }

        // Stage a complete private file before making changes to the Keychain.
        let mut temp = NamedTempFile::new_in(&self.directory).map_err(save_error)?;
        serde_json::to_writer_pretty(&mut temp, &profiles).map_err(|err| save_error(err.into()))?;
        temp.write_all(b"\n").map_err(save_error)?;
        temp.as_file().sync_all().map_err(save_error)?;
        let original_password = if change_secret && was_remembered {
            self.passwords.read(&account)?
        } else {
            None
        };
        if change_secret {
            self.passwords.write(&account, typed_password)?;
        }
        if let Err(err) = temp.persist(self.directory.join("connections.json")) {
            let message = save_error(err.error);
            if change_secret {
                self.passwords
                    .write(&account, original_password.as_deref())
                    .map_err(|rollback| {
                        format!("{message}. Also failed to restore the Keychain entry: {rollback}")
                    })?;
            }
            return Err(message);
        }
        Ok(())
    }

    #[cfg(test)]
    pub fn save(&self, profile: &SavedConnection, password: Option<&str>) -> Result<(), String> {
        let profiles = self.list()?;
        let previous = profiles.iter().find(|p| p.id == profile.id);
        self.save_edit(profile, previous, password)
    }

    // The lock survives atomic replacement of connections.json and covers the
    // complete read/modify/write transaction, including paired Keychain changes.
    fn lock(&self) -> Result<File, String> {
        self.lock_file()
            .map_err(|err| format!("Could not lock saved connections: {err}"))
    }

    fn lock_file(&self) -> io::Result<File> {
        let mut directory = fs::DirBuilder::new();
        let mut options = OpenOptions::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
            directory.mode(0o700);
            options.mode(0o600);
        }
        match directory.create(&self.directory) {
            Ok(()) => {}
            Err(err) if err.kind() == ErrorKind::AlreadyExists => {
                if !fs::symlink_metadata(&self.directory)?.is_dir() {
                    return Err(io::Error::other("expected a directory at ~/.ITerm"));
                }
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    fs::set_permissions(&self.directory, fs::Permissions::from_mode(0o700))?;
                }
            }
            Err(err) => return Err(err),
        }
        let file = options
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(self.directory.join("connections.lock"))?;
        file.lock()?;
        Ok(file)
    }

    #[cfg(test)]
    pub fn for_test(directory: PathBuf) -> Self {
        Self {
            directory,
            passwords: Arc::new(keychain::TestKeychain::default()),
        }
    }
}

fn save_error(err: io::Error) -> String {
    format!("Could not save connections.json: {err}")
}
