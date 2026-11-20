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

    pub fn save(&self, profile: &SavedConnection, password: Option<&str>) -> Result<(), String> {
        if profile.remember_password != password.is_some() {
            return Err("Password selection does not match the connection settings.".into());
        }

        // The separate lock survives atomic replacement of connections.json. Reload
        // under the lock so independent app instances retain each other's profiles.
        let _lock = self
            .lock()
            .map_err(|err| format!("Could not lock saved connections: {err}"))?;
        let mut profiles = self.list()?;
        let previous = profiles.iter_mut().find(|p| p.id == profile.id);
        let was_remembered = previous.as_ref().is_some_and(|p| p.remember_password);
        let account = profile.account();
        if let Some(previous) = previous {
            if previous.account() != account {
                return Err("The saved connection changed. Reopen the connection dialog.".into());
            }
            if previous == profile {
                return match password {
                    Some(_) => self.passwords.write(&account, password),
                    None => Ok(()),
                };
            }
            *previous = profile.clone();
        } else {
            profiles.push(profile.clone());
        }

        // Stage a complete private file before making changes to the Keychain.
        let mut temp = NamedTempFile::new_in(&self.directory).map_err(save_error)?;
        serde_json::to_writer_pretty(&mut temp, &profiles).map_err(|err| save_error(err.into()))?;
        temp.write_all(b"\n").map_err(save_error)?;
        temp.as_file().sync_all().map_err(save_error)?;
        if was_remembered || password.is_some() {
            self.passwords.write(&account, password)?;
        }
        if let Err(err) = temp.persist(self.directory.join("connections.json")) {
            // Roll back a newly created secret if its profile couldn't be published.
            if !was_remembered && password.is_some() {
                self.passwords.write(&account, None)?;
            }
            return Err(save_error(err.error));
        }
        Ok(())
    }

    fn lock(&self) -> io::Result<File> {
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
