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
    /// A password, key or agent, then whatever else the server asks for, such as a one-time
    /// code. The handler answers those prompts. A password also answers the server's own
    /// password prompt, so nobody has to type it twice.
    Interactive(Box<Authentication>),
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
            Self::Interactive(first) => f.debug_tuple("Interactive").field(first).finish(),
        }
    }
}

impl Authentication {
    pub(crate) fn normalize(&mut self) -> Result<(), SshError> {
        if let Self::Interactive(first) = self {
            if matches!(**first, Self::KeyboardInteractive { .. }) {
                return Err(SshError::InvalidConfig(
                    "interactive authentication must start with a password, key or agent",
                ));
            }
            first.normalize_single()
        } else if let Self::Methods(methods) = self {
            if methods.is_empty()
                || methods.len() > 16
                || methods
                    .iter()
                    .any(|method| matches!(method, Self::Methods(_) | Self::Interactive(_)))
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
            Self::Methods(_) | Self::Interactive(_) => return Err(nested()),
            _ => {}
        }
        Ok(())
    }

    fn kind(&self) -> MethodKind {
        match self {
            Self::Password(_) => MethodKind::Password,
            Self::PrivateKey { .. } | Self::Agent { .. } => MethodKind::PublicKey,
            Self::KeyboardInteractive { .. } | Self::Methods(_) | Self::Interactive(_) => {
                MethodKind::KeyboardInteractive
            }
        }
    }
}

fn nested() -> SshError {
    SshError::InvalidConfig("nested authentication methods are not supported")
}

/// Answers one keyboard-interactive exchange and reports whether the server asked anything.
/// `password` answers the first prompt that asks for it. The handler gets the other prompts.
async fn keyboard(
    connection: &mut client::Handle<ClientHandler>,
    user: &str,
    handler: Option<&Arc<dyn ConnectionHandler>>,
    rounds: &mut usize,
    mut password: Option<&str>,
) -> Result<(AuthResult, bool), SshError> {
    if password.is_none() && handler.is_none() {
        return Err(SshError::InteractionRequired);
    }
    let mut asked = false;
    let mut response = connection
        .authenticate_keyboard_interactive_start(user, None)
        .await?;
    loop {
        match response {
            KeyboardInteractiveAuthResponse::Success => return Ok((AuthResult::Success, asked)),
            KeyboardInteractiveAuthResponse::Failure {
                remaining_methods,
                partial_success,
            } => {
                let failure = AuthResult::Failure {
                    remaining_methods,
                    partial_success,
                };
                return Ok((failure, asked));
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
                asked |= !prompts.is_empty();
                let mut prompts: Vec<_> = prompts
                    .into_iter()
                    .map(|prompt| AuthenticationPrompt {
                        prompt: prompt.prompt,
                        echo: prompt.echo,
                    })
                    .collect();
                let known = match prompts.iter().position(|p| p.asks_for_password()) {
                    Some(index) => password.take().map(|password| (index, password)),
                    None => None,
                };
                if let Some((index, _)) = known {
                    prompts.remove(index);
                }
                // OpenSSH ends every PAM exchange with a round that asks nothing.
                let mut answers = if prompts.is_empty() && (known.is_some() || handler.is_none()) {
                    vec![]
                } else {
                    let expected = prompts.len();
                    let answers = handler
                        .ok_or(SshError::InteractionRequired)?
                        .answer_authentication(AuthenticationChallenge {
                            name,
                            instructions,
                            prompts,
                        })
                        .await
                        .ok_or(SshError::AuthenticationCancelled)?;
                    if answers.len() != expected {
                        return Err(SshError::InvalidAuthenticationResponse {
                            expected,
                            received: answers.len(),
                        });
                    }
                    answers
                };
                if let Some((index, password)) = known {
                    answers.insert(index, password.to_owned());
                }
                if let Some(handler) = handler {
                    handler.authentication_answered();
                }
                response = connection
                    .authenticate_keyboard_interactive_respond(answers)
                    .await?;
            }
        }
    }
}

/// Signs in with `first`, then with whatever the server still asks for.
///
/// Like OpenSSH, prefers keyboard-interactive to the password method. A server that needs a
/// one-time code often lists both, and rejects even the right password when it is sent alone.
async fn interactive(
    connection: &mut client::Handle<ClientHandler>,
    user: &str,
    first: Authentication,
    handler: Option<&Arc<dyn ConnectionHandler>>,
) -> Result<(), SshError> {
    let mut rounds = 0;
    let (password, mut result) = match first {
        // Asks which methods the server accepts. Servers do not count this as an attempt.
        Authentication::Password(password) => {
            (Some(password), connection.authenticate_none(user).await?)
        }
        first => match attempt(connection, user, first, handler, &mut rounds).await? {
            AuthResult::Failure {
                partial_success: false,
                ..
            } => return Err(SshError::AuthenticationRejected),
            result => (None, result),
        },
    };
    // A server cannot require more factors than this.
    for _ in 0..16 {
        let AuthResult::Failure {
            mut remaining_methods,
            ..
        } = result
        else {
            return Ok(());
        };
        if remaining_methods.contains(&MethodKind::KeyboardInteractive) {
            let (answered, asked) =
                keyboard(connection, user, handler, &mut rounds, password.as_deref()).await?;
            match answered {
                AuthResult::Failure {
                    remaining_methods: remaining,
                    partial_success: false,
                } => {
                    // The server judged the answers. Sending the password again would only
                    // count as another failed attempt.
                    if asked {
                        return Err(SshError::AuthenticationRejected);
                    }
                    remaining_methods = remaining;
                }
                accepted => {
                    result = accepted;
                    continue;
                }
            }
        }
        let Some(password) = &password else {
            return Err(SshError::AuthenticationRejected);
        };
        if !remaining_methods.contains(&MethodKind::Password) {
            return Err(SshError::AuthenticationRejected);
        }
        result = connection.authenticate_password(user, password).await?;
        if let AuthResult::Failure {
            partial_success: false,
            ..
        } = result
        {
            return Err(SshError::AuthenticationRejected);
        }
    }
    Err(SshError::AuthenticationLimit)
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

async fn attempt(
    connection: &mut client::Handle<ClientHandler>,
    user: &str,
    method: Authentication,
    handler: Option<&Arc<dyn ConnectionHandler>>,
    rounds: &mut usize,
) -> Result<AuthResult, SshError> {
    Ok(match method {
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
            keyboard(connection, user, handler, rounds, None).await?.0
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
        Authentication::Methods(_) | Authentication::Interactive(_) => return Err(nested()),
    })
}

pub(super) async fn authenticate(
    connection: &mut client::Handle<ClientHandler>,
    user: &str,
    auth: Authentication,
    handler: Option<&Arc<dyn ConnectionHandler>>,
) -> Result<(), SshError> {
    let methods = match auth {
        Authentication::Interactive(first) => {
            return interactive(connection, user, *first, handler).await;
        }
        Authentication::Methods(methods) => methods,
        single => vec![single],
    };
    let mut remaining: Option<MethodSet> = None;
    let mut rounds = 0;
    for method in methods {
        if remaining
            .as_ref()
            .is_some_and(|remaining| !remaining.contains(&method.kind()))
        {
            continue;
        }
        match attempt(connection, user, method, handler, &mut rounds).await? {
            AuthResult::Success => return Ok(()),
            AuthResult::Failure {
                remaining_methods, ..
            } => remaining = Some(remaining_methods),
        }
    }
    Err(SshError::AuthenticationRejected)
}
