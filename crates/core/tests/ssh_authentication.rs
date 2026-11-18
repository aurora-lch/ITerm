#[path = "support/auth_server.rs"]
mod support;

use iterm_core::{
    session::{ConnectOptions, ConnectionReuse, SessionError, SessionManager},
    ssh::{
        Authentication, AuthenticationChallenge, ConnectionHandler, HostKeyDecision, HostKeyPolicy,
        HostKeyPrompt, InteractionFuture, SshConnection, SshError, TerminalOptions,
    },
};
use russh::keys::{HashAlg, ssh_key::LineEnding};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::Duration,
};
use support::{DEADLINE, Mode, TestServer};
use tokio::{sync::Notify, time::timeout};

fn keyboard(identity: &str) -> Authentication {
    Authentication::KeyboardInteractive {
        identity: identity.into(),
    }
}
fn password(value: &str) -> Authentication {
    Authentication::Password(value.into())
}
fn answers() -> Vec<Option<Vec<String>>> {
    vec![
        Some(vec!["123456".into(), "work".into()]),
        Some(vec!["yes".into()]),
    ]
}

struct Handler {
    answers: Mutex<VecDeque<Option<Vec<String>>>>,
    challenges: Mutex<Vec<AuthenticationChallenge>>,
    entered: Notify,
    resume: Option<Notify>,
    dropped: Notify,
}
impl Handler {
    fn new(answers: Vec<Option<Vec<String>>>) -> Arc<Self> {
        Arc::new(Self {
            answers: Mutex::new(answers.into()),
            challenges: Mutex::new(vec![]),
            entered: Notify::new(),
            resume: None,
            dropped: Notify::new(),
        })
    }
    fn blocked() -> Arc<Self> {
        Arc::new(Self {
            answers: Mutex::new(VecDeque::new()),
            challenges: Mutex::new(vec![]),
            entered: Notify::new(),
            resume: Some(Notify::new()),
            dropped: Notify::new(),
        })
    }
}
struct Dropped<'a>(&'a Notify);
impl Drop for Dropped<'_> {
    fn drop(&mut self) {
        self.0.notify_one();
    }
}
impl ConnectionHandler for Handler {
    fn confirm_host_key(&self, _: HostKeyPrompt) -> InteractionFuture<'_, HostKeyDecision> {
        Box::pin(async move {
            let _drop = Dropped(&self.dropped);
            self.entered.notify_one();
            if let Some(resume) = &self.resume {
                resume.notified().await;
            }
            HostKeyDecision::Reject
        })
    }
    fn answer_authentication(
        &self,
        challenge: AuthenticationChallenge,
    ) -> InteractionFuture<'_, Option<Vec<String>>> {
        Box::pin(async move {
            let _drop = Dropped(&self.dropped);
            self.challenges.lock().unwrap().push(challenge);
            self.entered.notify_one();
            if let Some(resume) = &self.resume {
                resume.notified().await;
            }
            self.answers.lock().unwrap().pop_front().flatten()
        })
    }
}

#[tokio::test]
async fn interactive_auth_preserves_prompt_order_echo_flags_and_multiple_rounds() {
    let server = TestServer::start(Mode::Interactive).await;
    let handler = Handler::new(answers());
    let connection = SshConnection::connect_with_handler(
        server.config(),
        keyboard("profile-a"),
        handler.clone(),
    )
    .await
    .unwrap();
    {
        let challenges = handler.challenges.lock().unwrap();
        assert_eq!(challenges.len(), 2);
        assert_eq!(challenges[0].name, "login");
        assert_eq!(challenges[0].instructions, "answer in order");
        assert_eq!(
            challenges[0]
                .prompts
                .iter()
                .map(|p| (p.prompt.as_str(), p.echo))
                .collect::<Vec<_>>(),
            [("Code:", false), ("Label:", true)]
        );
        assert_eq!(challenges[1].prompts[0].prompt, "Confirm:");
    }
    connection
        .open_terminal(TerminalOptions::default())
        .await
        .unwrap()
        .close()
        .await
        .unwrap();
    connection.disconnect().await.unwrap();
}

#[tokio::test]
async fn connected_transport_does_not_retain_completed_interaction_handler() {
    let server = TestServer::start(Mode::Interactive).await;
    let handler = Handler::new(answers());
    let weak = Arc::downgrade(&handler);
    let connection =
        SshConnection::connect_with_handler(server.config(), keyboard("profile"), handler)
            .await
            .unwrap();
    assert!(weak.upgrade().is_none());
    connection.disconnect().await.unwrap();
}

#[tokio::test]
async fn empty_prompts_are_answered_and_unbounded_challenges_are_rejected() {
    let server = TestServer::start(Mode::EmptyPrompts).await;
    let handler = Handler::new(vec![Some(vec![])]);
    SshConnection::connect_with_handler(server.config(), keyboard("empty"), handler.clone())
        .await
        .unwrap()
        .disconnect()
        .await
        .unwrap();
    assert!(handler.challenges.lock().unwrap()[0].prompts.is_empty());
    for mode in [
        Mode::EndlessPrompts,
        Mode::TooManyPrompts,
        Mode::TooMuchText,
    ] {
        let server = TestServer::start(mode).await;
        assert!(matches!(
            SshConnection::connect_with_handler(
                server.config(),
                keyboard("bounded"),
                Handler::new(vec![Some(vec![]); 100])
            )
            .await,
            Err(SshError::AuthenticationLimit)
        ));
        server.wait_disconnected(1).await;
    }
}

#[tokio::test]
async fn interactive_round_budget_is_shared_across_partial_authentication_methods() {
    let server = TestServer::start(Mode::PartialInteractive).await;
    let handler = Handler::new(vec![Some(vec![]); 100]);
    let result = SshConnection::connect_with_handler(
        server.config(),
        Authentication::Methods(vec![keyboard("one"), keyboard("two")]),
        handler.clone(),
    )
    .await;
    assert!(matches!(result, Err(SshError::AuthenticationLimit)));
    assert_eq!(handler.challenges.lock().unwrap().len(), 64);
    server.wait_disconnected(1).await;
}

#[tokio::test]
async fn missing_cancelled_invalid_and_rejected_interactive_answers_close_setup() {
    for case in 0..4 {
        let server = TestServer::start(Mode::Interactive).await;
        let result = if case == 0 {
            SshConnection::connect(server.config(), keyboard("profile")).await
        } else {
            let answer = match case {
                1 => None,
                2 => Some(vec!["one".into()]),
                _ => Some(vec!["wrong".into(), "work".into()]),
            };
            SshConnection::connect_with_handler(
                server.config(),
                keyboard("profile"),
                Handler::new(vec![answer]),
            )
            .await
        };
        match case {
            0 => assert!(matches!(result, Err(SshError::InteractionRequired))),
            1 => assert!(matches!(result, Err(SshError::AuthenticationCancelled))),
            2 => assert!(matches!(
                result,
                Err(SshError::InvalidAuthenticationResponse {
                    expected: 2,
                    received: 1
                })
            )),
            _ => assert!(matches!(result, Err(SshError::AuthenticationRejected))),
        }
        server.wait_disconnected(1).await;
    }
}

#[tokio::test]
async fn password_or_key_then_mfa_completes_on_the_same_transport() {
    for key in [false, true] {
        let server = TestServer::start(if key {
            Mode::KeyAndInteractive
        } else {
            Mode::PasswordAndInteractive
        })
        .await;
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(
            file.path(),
            server
                .user_key
                .to_openssh(LineEnding::LF)
                .unwrap()
                .as_bytes(),
        )
        .unwrap();
        let first = if key {
            Authentication::PrivateKey {
                path: file.path().into(),
                passphrase: None,
            }
        } else {
            password("secret")
        };
        let connection = SshConnection::connect_with_handler(
            server.config(),
            Authentication::Methods(vec![first, keyboard("mfa")]),
            Handler::new(answers()),
        )
        .await
        .unwrap();
        assert_eq!(
            server.connections.load(std::sync::atomic::Ordering::SeqCst),
            1
        );
        connection.disconnect().await.unwrap();
    }
}

#[tokio::test]
async fn explicit_method_fallback_stays_on_one_connection_and_redacts_secrets() {
    let server = TestServer::start(Mode::Password).await;
    let auth = Authentication::Methods(vec![password("wrong-secret"), password("secret")]);
    let debug = format!("{auth:?}");
    assert!(!debug.contains("wrong-secret") && !debug.contains("\"secret\""));
    SshConnection::connect(server.config(), auth)
        .await
        .unwrap()
        .disconnect()
        .await
        .unwrap();
    assert_eq!(
        server.connections.load(std::sync::atomic::Ordering::SeqCst),
        1
    );
    assert_eq!(
        server.credentials.load(std::sync::atomic::Ordering::SeqCst),
        2
    );
}

#[tokio::test]
async fn unavailable_methods_are_skipped_and_method_order_bounds_reuse() {
    let server = TestServer::start(Mode::PasswordAndInteractive).await;
    let auth = Authentication::Methods(vec![password("wrong"), password("secret")]);
    assert!(matches!(
        SshConnection::connect(server.config(), auth).await,
        Err(SshError::AuthenticationRejected)
    ));
    assert_eq!(
        server.credentials.load(std::sync::atomic::Ordering::SeqCst),
        1
    );

    let server = TestServer::start(Mode::Password).await;
    let manager = SessionManager::new();
    let first = manager
        .connect(
            server.config(),
            Authentication::Methods(vec![password("secret"), keyboard("profile")]),
        )
        .await
        .unwrap();
    let second = manager
        .connect_with_options(
            server.config(),
            Authentication::Methods(vec![keyboard("profile"), password("secret")]),
            ConnectOptions {
                handler: Some(Handler::new(vec![])),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_ne!(first.id(), second.id());
    manager.shutdown().await;
}

#[tokio::test]
async fn interactive_setup_cancellation_and_deadline_drop_the_pending_handler() {
    for expires in [false, true] {
        let server = TestServer::start(Mode::Interactive).await;
        let handler = Handler::blocked();
        let mut config = server.config();
        if expires {
            config.connect_timeout = Duration::from_millis(150);
            config.keepalive = Some(iterm_core::ssh::KeepaliveConfig {
                interval: Duration::from_millis(10),
                max_missed: 1,
            });
        }
        let mut connecting = Box::pin(SshConnection::connect_with_handler(
            config,
            keyboard("profile"),
            handler.clone(),
        ));
        tokio::select! { _ = handler.entered.notified() => {}, result = &mut connecting => panic!("setup ended too soon: {result:?}") }
        if expires {
            assert!(matches!(connecting.await, Err(SshError::Timeout)));
        } else {
            drop(connecting);
        }
        timeout(DEADLINE, handler.dropped.notified()).await.unwrap();
        server.wait_disconnected(1).await;
    }
}

#[tokio::test]
async fn manager_reuse_separates_profiles_and_explicit_independence() {
    let server = TestServer::start(Mode::Interactive).await;
    let manager = SessionManager::new();
    let first = manager
        .connect_with_options(
            server.config(),
            keyboard("profile-a"),
            ConnectOptions {
                handler: Some(Handler::new(answers())),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let unused = Handler::blocked();
    let reused = manager
        .connect_with_options(
            server.config(),
            keyboard("profile-a"),
            ConnectOptions {
                handler: Some(unused.clone()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(first.id(), reused.id());
    assert!(unused.challenges.lock().unwrap().is_empty());
    let other = manager
        .connect_with_options(
            server.config(),
            keyboard("profile-b"),
            ConnectOptions {
                handler: Some(Handler::new(answers())),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_ne!(first.id(), other.id());
    let independent = manager
        .connect_with_options(
            server.config(),
            keyboard("profile-a"),
            ConnectOptions {
                reuse: ConnectionReuse::Independent,
                handler: Some(Handler::new(answers())),
            },
        )
        .await
        .unwrap();
    assert_ne!(first.id(), independent.id());
    manager.shutdown().await;
}

#[tokio::test]
async fn manager_shutdown_cancels_parked_host_trust_and_mfa_callbacks() {
    for trust in [false, true] {
        let server = TestServer::start(if trust {
            Mode::Password
        } else {
            Mode::Interactive
        })
        .await;
        let manager = SessionManager::new();
        let handler = Handler::blocked();
        let directory = tempfile::tempdir().unwrap();
        let mut config = server.config();
        if trust {
            config.host_key = HostKeyPolicy::ConfirmUnknown(directory.path().join("known_hosts"));
        }
        let auth = if trust {
            password("secret")
        } else {
            keyboard("profile")
        };
        let mut connecting = Box::pin(manager.connect_with_options(
            config,
            auth,
            ConnectOptions {
                handler: Some(handler.clone()),
                ..Default::default()
            },
        ));
        tokio::select! { _ = handler.entered.notified() => {}, result = &mut connecting => panic!("setup ended too soon: {result:?}") }
        timeout(DEADLINE, manager.shutdown()).await.unwrap();
        timeout(DEADLINE, handler.dropped.notified()).await.unwrap();
        server.wait_disconnected(1).await;
        assert!(matches!(connecting.await, Err(SessionError::ShuttingDown)));
    }
}

#[tokio::test]
async fn invalid_authentication_plans_are_rejected_before_tcp() {
    let server = TestServer::start(Mode::Password).await;
    for auth in [
        Authentication::Methods(vec![]),
        Authentication::Methods(vec![Authentication::Methods(vec![password("secret")])]),
        keyboard(""),
        Authentication::Agent {
            socket: Some("/tmp/unused-agent".into()),
            fingerprint: Some("invalid".into()),
        },
    ] {
        assert!(matches!(
            SshConnection::connect(server.config(), auth).await,
            Err(SshError::InvalidConfig(_))
        ));
    }
    assert_eq!(
        server.connections.load(std::sync::atomic::Ordering::SeqCst),
        0
    );
}

#[cfg(unix)]
struct Agent {
    socket: std::path::PathBuf,
    process: std::process::Child,
    _directory: tempfile::TempDir,
}
#[cfg(unix)]
impl Agent {
    async fn start(keys: &[&russh::keys::PrivateKey]) -> Self {
        let directory = tempfile::Builder::new()
            .prefix("iterm-agent-")
            .tempdir_in("/tmp")
            .unwrap();
        let socket = directory.path().join("socket");
        let process = std::process::Command::new("ssh-agent")
            .args(["-D", "-a"])
            .arg(&socket)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("Unix protocol tests require OpenSSH ssh-agent");
        let agent = Self {
            socket,
            process,
            _directory: directory,
        };
        let mut client = timeout(DEADLINE, async {
            loop {
                if let Ok(client) =
                    russh::keys::agent::client::AgentClient::connect_uds(&agent.socket).await
                {
                    break client;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        for key in keys {
            client.add_identity(key, &[]).await.unwrap();
        }
        agent
    }
    fn auth(&self, fingerprint: Option<String>) -> Authentication {
        Authentication::Agent {
            socket: Some(self.socket.clone()),
            fingerprint,
        }
    }
}
#[cfg(unix)]
impl Drop for Agent {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

#[cfg(unix)]
#[tokio::test]
async fn openssh_agent_signs_selected_key_and_can_complete_mfa() {
    let server = TestServer::start(Mode::KeyAndInteractive).await;
    let other =
        russh::keys::PrivateKey::random(&mut rand::rng(), russh::keys::ssh_key::Algorithm::Ed25519)
            .unwrap();
    let agent = Agent::start(&[&other, &server.user_key]).await;
    let auth = Authentication::Methods(vec![
        agent.auth(Some(
            server
                .user_key
                .public_key()
                .fingerprint(HashAlg::Sha256)
                .to_string(),
        )),
        keyboard("agent-mfa"),
    ]);
    SshConnection::connect_with_handler(server.config(), auth, Handler::new(answers()))
        .await
        .unwrap()
        .disconnect()
        .await
        .unwrap();
    assert_eq!(
        server.connections.load(std::sync::atomic::Ordering::SeqCst),
        1
    );
}

#[cfg(unix)]
#[tokio::test]
async fn agent_empty_selection_and_missing_socket_fail_without_password_fallback() {
    let server = TestServer::start(Mode::Key).await;
    let agent = Agent::start(&[]).await;
    assert!(matches!(
        SshConnection::connect(server.config(), agent.auth(None)).await,
        Err(SshError::AgentIdentityUnavailable)
    ));
    let mut client = russh::keys::agent::client::AgentClient::connect_uds(&agent.socket)
        .await
        .unwrap();
    client.add_identity(&server.user_key, &[]).await.unwrap();
    let other =
        russh::keys::PrivateKey::random(&mut rand::rng(), russh::keys::ssh_key::Algorithm::Ed25519)
            .unwrap();
    assert!(matches!(
        SshConnection::connect(
            server.config(),
            agent.auth(Some(
                other.public_key().fingerprint(HashAlg::Sha256).to_string()
            ))
        )
        .await,
        Err(SshError::AgentIdentityUnavailable)
    ));
    assert!(
        SshConnection::connect(
            server.config(),
            Authentication::Agent {
                socket: Some(agent.socket.with_file_name("missing")),
                fingerprint: None
            }
        )
        .await
        .is_err()
    );
    server.wait_disconnected(3).await;
    assert_eq!(
        server.credentials.load(std::sync::atomic::Ordering::SeqCst),
        0
    );
}

#[cfg(unix)]
#[tokio::test]
async fn manager_reuse_separates_agent_socket_identities() {
    let server = TestServer::start(Mode::Key).await;
    let first_agent = Agent::start(&[&server.user_key]).await;
    let other_agent = Agent::start(&[&server.user_key]).await;
    let manager = SessionManager::new();
    let first = manager
        .connect(server.config(), first_agent.auth(None))
        .await
        .unwrap();
    let reused = manager
        .connect(server.config(), first_agent.auth(None))
        .await
        .unwrap();
    let other = manager
        .connect(server.config(), other_agent.auth(None))
        .await
        .unwrap();
    assert_eq!(first.id(), reused.id());
    assert_ne!(first.id(), other.id());
    let selected = manager
        .connect(
            server.config(),
            first_agent.auth(Some(
                server
                    .user_key
                    .public_key()
                    .fingerprint(HashAlg::Sha256)
                    .to_string(),
            )),
        )
        .await
        .unwrap();
    assert_ne!(first.id(), selected.id());
    manager.shutdown().await;
}
