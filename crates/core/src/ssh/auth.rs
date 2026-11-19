use super::{
    AuthenticationChallenge, AuthenticationPrompt, ClientHandler, ConnectionHandler, SshError,
};
use russh::{
    MethodKind, MethodSet,
    client::{self, AuthResult, KeyboardInteractiveAuthResponse},
    keys::{self, HashAlg, PrivateKeyWithHashAlg, ssh_key::Fingerprint},
};
use std::{
    fmt,
    path::{Path, PathBuf},
    sync::Arc,
};

/// Explicit authentication methods. Debug redacts passwords and passphrases.
pub enum Authentication {
    Password(String),
    PrivateKey {
        path: PathBuf,
        passphrase: Option<String>,
    },
    /// Unix agent socket (or SSH_AUTH_SOCK), optionally selecting a plain key.
    Agent {
        socket: Option<PathBuf>,
        fingerprint: Option<String>,
    },
    /// A stable nonsecret credential-profile label, used only for connection reuse.
    KeyboardInteractive {
        identity: String,
    },
    /// Ordered fallback/MFA on one transport; nonempty, nonnested, at most 16.
    Methods(Vec<Authentication>),
}

impl fmt::Debug for Authentication {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Password(_) => f.debug_tuple("Password").field(&"[REDACTED]").finish(),
            Self::PrivateKey { path, .. } => f
                .debug_struct("PrivateKey")
                .field("path", path)
                .field("passphrase", &"[REDACTED]")
                .finish(),
            Self::Agent {
                socket,
                fingerprint,
            } => f
                .debug_struct("Agent")
                .field("socket", socket)
                .field("fingerprint", fingerprint)
                .finish(),
            Self::KeyboardInteractive { identity } => f
                .debug_struct("KeyboardInteractive")
                .field("identity", identity)
                .finish(),
            Self::Methods(methods) => f.debug_tuple("Methods").field(methods).finish(),
        }
    }
}

impl Authentication {
    pub(crate) fn normalize(&mut self) -> Result<(), SshError> {
        if let Self::Methods(methods) = self {
            if methods.is_empty()
                || methods.len() > 16
                || methods
                    .iter()
                    .any(|method| matches!(method, Self::Methods(_)))
            {
                return Err(SshError::InvalidConfig(
                    "authentication methods must be nonempty, nonnested and at most 16",
                ));
            }
            for method in methods {
                method.normalize_single()?;
            }
            Ok(())
        } else {
            self.normalize_single()
        }
    }

    fn normalize_single(&mut self) -> Result<(), SshError> {
        match self {
            Self::PrivateKey { path, .. } => *path = std::path::absolute(&*path)?,
            Self::Agent {
                socket,
                fingerprint,
            } => {
                if let Some(value) = fingerprint {
                    let parsed = value.parse::<Fingerprint>().map_err(|_| {
                        SshError::InvalidConfig("invalid agent SHA-256 fingerprint")
                    })?;
                    if parsed.algorithm() != HashAlg::Sha256 {
                        return Err(SshError::InvalidConfig(
                            "agent fingerprint must use SHA-256",
                        ));
                    }
                }
                #[cfg(not(unix))]
                return Err(SshError::UnsupportedPlatform(
                    "SSH agent currently requires a Unix socket",
                ));
                #[cfg(unix)]
                {
                    let path = match socket.take() {
                        Some(path) => path,
                        None => std::env::var_os("SSH_AUTH_SOCK")
                            .map(PathBuf::from)
                            .ok_or(SshError::InvalidConfig("SSH_AUTH_SOCK is not set"))?,
                    };
                    if path.as_os_str().is_empty() {
                        return Err(SshError::InvalidConfig("agent socket must not be empty"));
                    }
                    *socket = Some(std::path::absolute(path)?);
                }
            }
            Self::KeyboardInteractive { identity } if identity.trim().is_empty() => {
                return Err(SshError::InvalidConfig(
                    "keyboard-interactive identity must not be empty",
                ));
            }
            Self::Methods(_) => {
                return Err(SshError::InvalidConfig(
                    "nested authentication methods are not supported",
                ));
            }
            _ => {}
        }
        Ok(())
    }

    fn kind(&self) -> MethodKind {
        match self {
            Self::Password(_) => MethodKind::Password,
            Self::PrivateKey { .. } | Self::Agent { .. } => MethodKind::PublicKey,
            Self::KeyboardInteractive { .. } | Self::Methods(_) => MethodKind::KeyboardInteractive,
        }
    }
}

async fn keyboard(
    connection: &mut client::Handle<ClientHandler>,
    user: &str,
    handler: Option<&Arc<dyn ConnectionHandler>>,
    rounds: &mut usize,
) -> Result<AuthResult, SshError> {
    let handler = handler.ok_or(SshError::InteractionRequired)?;
    let mut response = connection
        .authenticate_keyboard_interactive_start(user, None)
        .await?;
    loop {
        match response {
            KeyboardInteractiveAuthResponse::Success => return Ok(AuthResult::Success),
            KeyboardInteractiveAuthResponse::Failure {
                remaining_methods,
                partial_success,
            } => {
                return Ok(AuthResult::Failure {
                    remaining_methods,
                    partial_success,
                });
            }
            KeyboardInteractiveAuthResponse::InfoRequest {
                name,
                instructions,
                prompts,
            } => {
                let text = name
                    .len()
                    .saturating_add(instructions.len())
                    .saturating_add(
                        prompts
                            .iter()
                            .map(|prompt| prompt.prompt.len())
                            .sum::<usize>(),
                    );
                if *rounds >= 64 || prompts.len() > 64 || text > 64 * 1024 {
                    return Err(SshError::AuthenticationLimit);
                }
                *rounds += 1;
                let expected = prompts.len();
                let challenge = AuthenticationChallenge {
                    name,
                    instructions,
                    prompts: prompts
                        .into_iter()
                        .map(|prompt| AuthenticationPrompt {
                            prompt: prompt.prompt,
                            echo: prompt.echo,
                        })
                        .collect(),
                };
                let answers = handler
                    .answer_authentication(challenge)
                    .await
                    .ok_or(SshError::AuthenticationCancelled)?;
                if answers.len() != expected {
                    return Err(SshError::InvalidAuthenticationResponse {
                        expected,
                        received: answers.len(),
                    });
                }
                response = connection
                    .authenticate_keyboard_interactive_respond(answers)
                    .await?;
            }
        }
    }
}

#[cfg(unix)]
async fn agent(
    connection: &mut client::Handle<ClientHandler>,
    user: &str,
    socket: &Path,
    fingerprint: Option<&str>,
) -> Result<AuthResult, SshError> {
    use russh::keys::agent::{AgentIdentity, client::AgentClient};
    let mut agent = AgentClient::connect_uds(socket).await?;
    if let Some(binding) = connection.agent_session_binding() {
        // Old agents may not implement this extension. Destination-constrained
        // keys remain enforced by agents that do; other I/O errors still fail.
        match agent.bind_session(binding, false).await {
            Ok(()) | Err(keys::Error::AgentFailure) => {}
            Err(error) => return Err(error.into()),
        }
    }
    let identities = agent.request_identities().await?;
    let mut last = None;
    for identity in identities {
        let AgentIdentity::PublicKey { key, .. } = identity else {
            continue;
        };
        if fingerprint
            .is_some_and(|expected| key.fingerprint(HashAlg::Sha256).to_string() != expected)
        {
            continue;
        }
        let hash = connection.best_supported_rsa_hash().await?.flatten();
        let result = connection
            .authenticate_publickey_with(user, key, hash, &mut agent)
            .await?;
        if result.success()
            || matches!(
                &result,
                AuthResult::Failure {
                    partial_success: true,
                    ..
                }
            )
            || matches!(&result, AuthResult::Failure { remaining_methods, .. } if !remaining_methods.contains(&MethodKind::PublicKey))
        {
            return Ok(result);
        }
        last = Some(result);
    }
    last.ok_or(SshError::AgentIdentityUnavailable)
}

pub(super) async fn authenticate(
    connection: &mut client::Handle<ClientHandler>,
    user: &str,
    auth: Authentication,
    handler: Option<&Arc<dyn ConnectionHandler>>,
) -> Result<(), SshError> {
    let methods = match auth {
        Authentication::Methods(methods) => methods,
        single => vec![single],
    };
    let mut remaining: Option<MethodSet> = None;
    let mut interaction_rounds = 0;
    for method in methods {
        if remaining
            .as_ref()
            .is_some_and(|remaining| !remaining.contains(&method.kind()))
        {
            continue;
        }
        let result = match method {
            Authentication::Password(password) => {
                connection.authenticate_password(user, password).await?
            }
            Authentication::PrivateKey { path, passphrase } => {
                let key = tokio::task::spawn_blocking(move || {
                    keys::load_secret_key(path, passphrase.as_deref())
                })
                .await??;
                let hash = connection.best_supported_rsa_hash().await?.flatten();
                connection
                    .authenticate_publickey(user, PrivateKeyWithHashAlg::new(Arc::new(key), hash))
                    .await?
            }
            Authentication::KeyboardInteractive { .. } => {
                keyboard(connection, user, handler, &mut interaction_rounds).await?
            }
            Authentication::Agent {
                socket,
                fingerprint,
            } => {
                #[cfg(unix)]
                {
                    agent(
                        connection,
                        user,
                        socket
                            .as_deref()
                            .ok_or(SshError::InvalidConfig("agent socket was not resolved"))?,
                        fingerprint.as_deref(),
                    )
                    .await?
                }
                #[cfg(not(unix))]
                {
                    let _ = (socket, fingerprint);
                    return Err(SshError::UnsupportedPlatform(
                        "SSH agent currently requires a Unix socket",
                    ));
                }
            }
            Authentication::Methods(_) => {
                return Err(SshError::InvalidConfig(
                    "nested authentication methods are not supported",
                ));
            }
        };
        match result {
            AuthResult::Success => return Ok(()),
            AuthResult::Failure {
                remaining_methods, ..
            } => remaining = Some(remaining_methods),
        }
    }
    Err(SshError::AuthenticationRejected)
}
