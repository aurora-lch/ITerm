use std::{
    fs::OpenOptions,
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use russh::keys::{self, HashAlg, PublicKey, PublicKeyOrCertificate};

use super::{ConnectionHandler, SshError, locked};

static TRUST_FILES: Mutex<()> = Mutex::new(());

/// Strict policies never accept arbitrary keys. ConfirmUnknown asks only about
/// first-use keys; changed keys and unsupported trust rules always fail closed.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum HostKeyPolicy {
    /// Require an existing matching entry; unsupported marker rules fail closed.
    KnownHosts(PathBuf),
    /// Require the exact canonical OpenSSH SHA-256 server fingerprint.
    Sha256Fingerprint(String),
    /// Ask the handler only about an unknown key; optionally persist its decision.
    ConfirmUnknown(PathBuf),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostKeyRejection {
    Unknown,
    Changed,
    FingerprintMismatch,
    UnsupportedKnownHosts,
    UnsupportedCertificate,
    RejectedByUser,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostKeyPrompt {
    pub host: String,
    pub port: u16,
    pub algorithm: String,
    pub fingerprint: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostKeyDecision {
    Reject,
    AcceptOnce,
    AcceptAndStore,
}

enum Trust {
    Known,
    Unknown,
    Rejected(HostKeyRejection),
}

fn check_file(
    host: &str,
    port: u16,
    key: &PublicKey,
    path: &Path,
    allow_missing: bool,
) -> Result<Trust, SshError> {
    let contents = match std::fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(error) if allow_missing && error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Trust::Unknown);
        }
        Err(error) => return Err(error.into()),
    };
    // russh's matcher does not implement revoked/CA marker semantics.
    if contents
        .lines()
        .any(|line| line.trim_start().starts_with('@'))
    {
        return Ok(Trust::Rejected(HostKeyRejection::UnsupportedKnownHosts));
    }
    match keys::check_known_hosts_path(host, port, key, path) {
        Ok(true) => Ok(Trust::Known),
        Ok(false) => Ok(Trust::Unknown),
        Err(keys::Error::KeyChanged { .. }) => Ok(Trust::Rejected(HostKeyRejection::Changed)),
        Err(error) => Err(error.into()),
    }
}

fn append_key(host: &str, port: u16, key: &PublicKey, path: &Path) -> Result<(), SshError> {
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent)?;
    }
    let mut file = OpenOptions::new()
        .read(true)
        .append(true)
        .create(true)
        .open(path)?;
    let mut line = String::new();
    if file.metadata()?.len() != 0 {
        file.seek(SeekFrom::End(-1))?;
        let mut last = [0];
        file.read_exact(&mut last)?;
        if last[0] != b'\n' {
            line.push('\n');
        }
    }
    let host = if port == 22 {
        host.to_owned()
    } else {
        format!("[{host}]:{port}")
    };
    line.push_str(&format!(
        "{host} {}\n",
        key.to_openssh().map_err(keys::Error::from)?
    ));
    // Explicit flush reports errors; the SDK helper relies on BufWriter::drop,
    // which cannot report a failed final flush. This is not an fsync guarantee.
    file.write_all(line.as_bytes())?;
    file.flush()?;
    Ok(())
}

async fn inspect(
    host: String,
    port: u16,
    key: PublicKey,
    path: PathBuf,
    allow_missing: bool,
    store: bool,
) -> Result<Trust, SshError> {
    tokio::task::spawn_blocking(move || {
        let _guard = locked(&TRUST_FILES);
        let trust = check_file(&host, port, &key, &path, allow_missing)?;
        if matches!(trust, Trust::Unknown) && store {
            append_key(&host, port, &key, &path)?;
            Ok(Trust::Known)
        } else {
            Ok(trust)
        }
    })
    .await?
}

pub(super) async fn verify(
    host: &str,
    port: u16,
    policy: &HostKeyPolicy,
    server_key: &PublicKeyOrCertificate,
    handler: Option<&Arc<dyn ConnectionHandler>>,
) -> Result<bool, SshError> {
    let key = server_key.public_key();
    let fingerprint = key.fingerprint(HashAlg::Sha256).to_string();
    let rejected = |reason| SshError::HostKeyRejected {
        host: host.to_owned(),
        port,
        fingerprint: fingerprint.clone(),
        reason,
    };
    if server_key.certificate().is_some() {
        return Err(rejected(HostKeyRejection::UnsupportedCertificate));
    }
    let (path, confirm) = match policy {
        HostKeyPolicy::Sha256Fingerprint(expected) => {
            return if *expected == fingerprint {
                Ok(true)
            } else {
                Err(rejected(HostKeyRejection::FingerprintMismatch))
            };
        }
        HostKeyPolicy::KnownHosts(path) => (path, false),
        HostKeyPolicy::ConfirmUnknown(path) => (path, true),
    };
    match inspect(
        host.to_owned(),
        port,
        key.clone(),
        path.clone(),
        confirm,
        false,
    )
    .await?
    {
        Trust::Known => return Ok(true),
        Trust::Rejected(reason) => return Err(rejected(reason)),
        Trust::Unknown if !confirm => return Err(rejected(HostKeyRejection::Unknown)),
        Trust::Unknown => {}
    }
    let handler = handler.ok_or(SshError::InteractionRequired)?;
    let decision = handler
        .confirm_host_key(HostKeyPrompt {
            host: host.to_owned(),
            port,
            algorithm: key.algorithm().to_string(),
            fingerprint: fingerprint.clone(),
        })
        .await;
    if decision == HostKeyDecision::Reject {
        return Err(rejected(HostKeyRejection::RejectedByUser));
    }
    match inspect(
        host.to_owned(),
        port,
        key,
        path.clone(),
        true,
        decision == HostKeyDecision::AcceptAndStore,
    )
    .await?
    {
        Trust::Known | Trust::Unknown => Ok(true),
        Trust::Rejected(reason) => Err(rejected(reason)),
    }
}
