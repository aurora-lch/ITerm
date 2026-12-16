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

use crate::{
    connection::{ConnectionForm, connection_address},
    i18n::{tr, tr_args},
};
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub private_key: Option<String>,
    pub remember_password: bool,
}

impl SavedConnection {
    pub fn address(&self) -> String {
        connection_address(&self.username, &self.host, self.port)
    }

    pub fn list_title(&self) -> String {
        let address = self.address();
        let name = self.name.trim();
        if name.is_empty() || name == address {
            address
        } else {
            tr_args(
                "connection-profile-title",
                &[("name", name), ("address", &address)],
            )
        }
    }

    pub fn remembers_password(&self) -> bool {
        self.private_key.is_none() && self.remember_password
    }

    pub fn form(&self, secret: String) -> ConnectionForm {
        ConnectionForm {
            host: self.host.clone(),
            port: self.port.to_string(),
            username: self.username.clone(),
            fingerprint: self.fingerprint.clone(),
            private_key: self.private_key.clone(),
            secret,
        }
    }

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
        let home = env::home_dir().ok_or_else(|| tr("connection-no-home"))?;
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
            Err(err) => {
                return Err(tr_args(
                    "connection-read-error",
                    &[("error", &err.to_string())],
                ));
            }
        };
        serde_json::from_slice(&bytes).map_err(|err| {
            tr_args(
                "connection-invalid-json",
                &[
                    ("line", &err.line().to_string()),
                    ("column", &err.column().to_string()),
                ],
            )
        })
    }

    pub fn password(&self, profile: &SavedConnection) -> Result<Option<String>, String> {
        if !profile.remembers_password() {
            return Ok(None);
        }
        let _lock = self.lock()?;
        let account = profile.account();
        if self
            .list()?
            .iter()
            .any(|p| p.remembers_password() && p.account() == account)
        {
            self.passwords.read(&account)
        } else {
            Ok(None)
        }
    }

    pub fn connection_password(&self, profile: &SavedConnection) -> Result<String, String> {
        self.password(profile)
            .map_err(|error| tr_args("connection-password-retry", &[("error", &error)]))?
            .filter(|secret| !secret.is_empty())
            .ok_or_else(|| tr("connection-password-missing"))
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
            return Err(tr("connection-profile-changed"));
        }
        let was_remembered = current.is_some_and(|p| p.remembers_password());
        if profile.private_key.is_some() && profile.remember_password
            || typed_password.is_some() && !profile.remembers_password()
            || profile.remember_password && !was_remembered && typed_password.is_none()
        {
            return Err(tr("connection-enter-saved-password"));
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

        self.persist(
            &profiles,
            &account,
            change_secret,
            was_remembered,
            typed_password,
        )
    }

    pub fn delete(&self, expected: &SavedConnection) -> Result<(), String> {
        let _lock = self.lock()?;
        let mut profiles = self.list()?;
        let ix = profiles
            .iter()
            .position(|p| p == expected)
            .ok_or_else(|| tr("connection-profile-changed"))?;
        profiles.remove(ix);
        let remembered = expected.remembers_password();
        self.persist(&profiles, &expected.account(), remembered, remembered, None)
    }

    fn persist(
        &self,
        profiles: &[SavedConnection],
        account: &str,
        change_secret: bool,
        was_remembered: bool,
        typed_password: Option<&str>,
    ) -> Result<(), String> {
        // Stage a complete private file before making changes to the Keychain.
        let mut temp = NamedTempFile::new_in(&self.directory).map_err(save_error)?;
        serde_json::to_writer_pretty(&mut temp, profiles).map_err(|err| save_error(err.into()))?;
        temp.write_all(b"\n").map_err(save_error)?;
        temp.as_file().sync_all().map_err(save_error)?;
        let original_password = if change_secret && was_remembered {
            self.passwords.read(account)?
        } else {
            None
        };
        if change_secret {
            self.passwords.write(account, typed_password)?;
        }
        if let Err(err) = temp.persist(self.directory.join("connections.json")) {
            let message = save_error(err.error);
            if change_secret {
                self.passwords
                    .write(account, original_password.as_deref())
                    .map_err(|rollback| {
                        tr_args(
                            "connection-keychain-rollback",
                            &[("error", &message), ("rollback", &rollback)],
                        )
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
            .map_err(|err| tr_args("connection-lock-error", &[("error", &err.to_string())]))
    }

    fn lock_file(&self) -> io::Result<File> {
        let mut options = OpenOptions::new();
        #[cfg(unix)]
        let created = {
            use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
            options.mode(0o600);
            fs::DirBuilder::new().mode(0o700).create(&self.directory)
        };
        #[cfg(not(unix))]
        let created = fs::create_dir(&self.directory);
        match created {
            Ok(()) => {}
            Err(err) if err.kind() == ErrorKind::AlreadyExists => {
                if !fs::symlink_metadata(&self.directory)?.is_dir() {
                    return Err(io::Error::other(tr("connection-expected-directory")));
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
    tr_args("connection-save-error", &[("error", &err.to_string())])
}
