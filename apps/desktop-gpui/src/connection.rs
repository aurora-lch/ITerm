use std::path::{Path, PathBuf};

use iterm_core::ssh::{Authentication, HostKeyPolicy, SshConfig};

use crate::i18n::tr;

pub struct ConnectionForm {
    pub host: String,
    pub port: String,
    pub username: String,
    pub private_key: Option<String>,
    pub secret: String,
    pub fingerprint: String,
}

// Intentionally no Debug/Clone implementation: requests own temporary credentials.
pub struct ConnectRequest {
    pub config: SshConfig,
    pub auth: Authentication,
}

pub(crate) fn known_hosts() -> Option<PathBuf> {
    std::env::home_dir().map(|home| home.join(".ssh").join("known_hosts"))
}

pub(crate) fn connection_address(username: &str, host: &str, port: u16) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("{username}@[{host}]:{port}")
    } else {
        format!("{username}@{host}:{port}")
    }
}

impl ConnectionForm {
    pub fn connect_request(self, known_hosts: Option<PathBuf>) -> Result<ConnectRequest, String> {
        let config = self.ssh_config(known_hosts)?;
        ConnectRequest::new(config, self.private_key.as_deref(), self.secret)
    }

    pub fn ssh_config(&self, known_hosts: Option<PathBuf>) -> Result<SshConfig, String> {
        let host = self.host.trim();
        let username = self.username.trim();
        if host.is_empty() || host.contains('\0') {
            return Err(tr("connection-invalid-host"));
        }
        if username.is_empty() || username.contains('\0') {
            return Err(tr("connection-enter-username"));
        }
        let port = self
            .port
            .trim()
            .parse::<u16>()
            .ok()
            .filter(|port| *port > 0)
            .ok_or_else(|| tr("connection-invalid-port"))?;
        let fingerprint = self.fingerprint.trim();
        let host_key = if fingerprint.is_empty() {
            HostKeyPolicy::ConfirmUnknown(
                known_hosts.ok_or_else(|| tr("connection-no-trust-store"))?,
            )
        } else {
            HostKeyPolicy::Sha256Fingerprint(fingerprint.into())
        };
        let mut config = SshConfig::new(host, username, host_key);
        config.port = port;
        Ok(config)
    }
}

impl ConnectRequest {
    pub fn new(
        config: SshConfig,
        private_key: Option<&str>,
        secret: String,
    ) -> Result<Self, String> {
        let auth = match private_key {
            Some(value) => {
                if value.trim().is_empty() || value.contains('\0') {
                    return Err(tr("connection-enter-private-key"));
                }
                let path = Path::new(value);
                let path = if path.is_relative() {
                    std::env::home_dir()
                        .ok_or_else(|| tr("connection-no-home"))?
                        .join(path.strip_prefix("~").unwrap_or(path))
                } else {
                    path.to_owned()
                };
                Authentication::PrivateKey {
                    path,
                    passphrase: (!secret.is_empty()).then_some(secret),
                }
            }
            None if secret.is_empty() => return Err(tr("connection-enter-password")),
            None => Authentication::Password(secret),
        };
        Ok(Self { config, auth })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iterm_core::ssh::{Authentication, HostKeyPolicy};
    use std::path::PathBuf;

    fn form() -> ConnectionForm {
        ConnectionForm {
            host: " example.com ".into(),
            port: "22".into(),
            username: " alice ".into(),
            private_key: None,
            secret: " secret ".into(),
            fingerprint: String::new(),
        }
    }

    #[test]
    fn normalizes_addresses_but_preserves_password_and_uses_known_hosts() {
        let request = form()
            .connect_request(Some(PathBuf::from("/trust/known_hosts")))
            .unwrap();
        assert_eq!(request.config.host, "example.com");
        assert_eq!(request.config.username, "alice");
        assert_eq!(request.config.port, 22);
        assert_eq!(
            request.config.host_key,
            HostKeyPolicy::ConfirmUnknown("/trust/known_hosts".into())
        );
        assert!(matches!(request.auth, Authentication::Password(value) if value == " secret "));
    }

    #[test]
    fn rejects_empty_password_without_trimming_password_whitespace() {
        for (secret, expected) in [("", false), (" ", true)] {
            let mut form = form();
            form.secret = secret.into();
            assert_eq!(
                form.connect_request(Some("/trust".into())).is_ok(),
                expected
            );
        }
    }

    #[test]
    fn key_login_expands_home_and_accepts_an_empty_passphrase() {
        for (entry, secret, expected) in [
            ("~/.ssh/build key", "", None),
            (".ssh/build key", " pass phrase ", Some(" pass phrase ")),
        ] {
            let mut form = form();
            form.private_key = Some(entry.into());
            form.secret = secret.into();
            let request = form.connect_request(Some("/trust".into())).unwrap();
            let Authentication::PrivateKey { path, passphrase } = request.auth else {
                panic!("expected private key authentication");
            };
            assert_eq!(path, std::env::home_dir().unwrap().join(".ssh/build key"));
            assert_eq!(passphrase.as_deref(), expected);
        }
    }

    #[test]
    fn key_login_requires_a_path_even_when_a_secret_is_present() {
        for path in ["", "  ", "a\0b"] {
            let mut form = form();
            form.private_key = Some(path.into());
            assert_eq!(
                form.connect_request(Some("/trust".into())).err(),
                Some(tr("connection-enter-private-key"))
            );
        }
    }

    #[test]
    fn rejects_blank_address_user_and_invalid_ports() {
        for port in ["", "0", "65536", "22x", "-1"] {
            let mut form = form();
            form.port = port.into();
            assert!(
                form.connect_request(Some("/trust".into())).is_err(),
                "{port}"
            );
        }
        for (host, user) in [(" ", "alice"), ("host", " "), ("a\0b", "alice")] {
            let mut form = form();
            form.host = host.into();
            form.username = user.into();
            assert!(form.connect_request(Some("/trust".into())).is_err());
        }
    }

    #[test]
    fn explicit_fingerprint_overrides_known_hosts_and_absent_trust_is_an_error() {
        assert!(form().connect_request(None).is_err());
        let mut form = form();
        form.fingerprint = " SHA256:abcdefghijklmnopqrstuvwxyz0123456789ABCDEFG ".into();
        let request = form.connect_request(None).unwrap();
        assert_eq!(
            request.config.host_key,
            HostKeyPolicy::Sha256Fingerprint(
                "SHA256:abcdefghijklmnopqrstuvwxyz0123456789ABCDEFG".into()
            )
        );
    }
}
