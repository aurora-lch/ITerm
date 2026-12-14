use std::{
    fs::OpenOptions,
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use hmac::{Hmac, KeyInit, Mac};
use russh::keys::ssh_key::known_hosts::HostPatterns;
use russh::keys::{self, HashAlg, PublicKey, PublicKeyOrCertificate};
use sha1::Sha1;

use super::{ConnectionHandler, SshError, locked};

static TRUST_FILES: Mutex<()> = Mutex::new(());

/// Strict policies never accept arbitrary keys. ConfirmUnknown asks only about
/// first-use keys; changed or revoked keys, and entries for this host that cannot
/// be evaluated, always fail closed. Lines for other hosts never affect the result.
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
    /// A matching `@revoked` known_hosts entry names the presented key.
    Revoked,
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
    // Evaluate markers and keys from one snapshot, not two separately opened
    // inodes. Follow OpenSSH: lines for other hosts, `@cert-authority` (host
    // certificates are refused anyway), unknown markers and malformed lines are
    // skipped. A line that matches this host but cannot be evaluated fails closed.
    let host = host.to_ascii_lowercase();
    let endpoint = if port == 22 {
        host
    } else {
        format!("[{host}]:{port}")
    };
    let mut known_host = false;
    let mut known_key = false;
    let mut revoked = false;
    let mut unsupported = false;
    for line in contents.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut fields = line.split_whitespace();
        let Some(mut hosts) = fields.next() else {
            continue;
        };
        let revocation = match hosts {
            "@revoked" => true,
            "@cert-authority" => continue,
            marker if marker.starts_with('@') => continue,
            _ => false,
        };
        if revocation {
            let Some(next) = fields.next() else { continue };
            hosts = next;
        }
        let Ok(patterns) = hosts.parse::<HostPatterns>() else {
            continue;
        };
        let matches = match patterns {
            HostPatterns::Patterns(patterns) => patterns_match(&patterns, &endpoint),
            HostPatterns::HashedName { salt, hash } => {
                let Ok(mac) = Hmac::<Sha1>::new_from_slice(&salt) else {
                    continue;
                };
                mac.chain_update(endpoint.as_bytes())
                    .verify_slice(&hash)
                    .is_ok()
            }
        };
        if !matches {
            continue;
        }
        let recorded = fields
            .next()
            .zip(fields.next())
            .and_then(|(algorithm, encoded)| {
                PublicKey::from_openssh(&format!("{algorithm} {encoded}")).ok()
            });
        let Some(recorded) = recorded else {
            // This host's entry cannot be checked: never treat it as first use.
            unsupported = true;
            continue;
        };
        let same = recorded.key_data() == key.key_data();
        if revocation {
            revoked |= same;
        } else {
            known_host = true;
            known_key |= same;
        }
    }
    Ok(if revoked {
        Trust::Rejected(HostKeyRejection::Revoked)
    } else if known_key {
        Trust::Known
    } else if known_host {
        Trust::Rejected(HostKeyRejection::Changed)
    } else if unsupported {
        Trust::Rejected(HostKeyRejection::UnsupportedKnownHosts)
    } else {
        Trust::Unknown
    })
}

/// OpenSSH host-pattern lists: a matching negated pattern excludes the line,
/// otherwise any matching positive pattern includes it.
fn patterns_match(patterns: &[String], endpoint: &str) -> bool {
    let mut matched = false;
    for pattern in patterns {
        match pattern.strip_prefix('!') {
            Some(negated) if glob(negated.as_bytes(), endpoint.as_bytes()) => return false,
            Some(_) => {}
            None => matched |= glob(pattern.as_bytes(), endpoint.as_bytes()),
        }
    }
    matched
}

/// Case-insensitive `*`/`?` wildcard match over the whole text.
fn glob(pattern: &[u8], text: &[u8]) -> bool {
    let (mut p, mut t) = (0, 0);
    let mut resume = None;
    while t < text.len() {
        match pattern.get(p) {
            Some(b'*') => {
                p += 1;
                resume = Some((p, t));
            }
            Some(&c) if c == b'?' || c.eq_ignore_ascii_case(&text[t]) => {
                p += 1;
                t += 1;
            }
            _ => match resume {
                Some((after_star, start)) => {
                    p = after_star;
                    t = start + 1;
                    resume = Some((after_star, start + 1));
                }
                None => return false,
            },
        }
    }
    pattern[p..].iter().all(|&c| c == b'*')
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

#[cfg(test)]
mod tests {
    use super::{glob, patterns_match};

    #[test]
    fn wildcards_follow_openssh_host_patterns() {
        assert!(glob(b"*.example.com", b"git.example.com"));
        assert!(glob(b"[10.0.0.?]:2222", b"[10.0.0.7]:2222"));
        assert!(glob(b"HOST*", b"host-1"));
        assert!(!glob(b"*.example.com", b"example.com"));
        assert!(!glob(b"10.0.0.?", b"10.0.0.70"));
        assert!(glob(b"*", b""));
        let patterns = |list: &[&str]| list.iter().map(|p| p.to_string()).collect::<Vec<_>>();
        assert!(patterns_match(
            &patterns(&["*.corp", "!db.corp"]),
            "web.corp"
        ));
        assert!(!patterns_match(
            &patterns(&["*.corp", "!db.corp"]),
            "db.corp"
        ));
        assert!(!patterns_match(&patterns(&["!other"]), "host"));
    }
}
