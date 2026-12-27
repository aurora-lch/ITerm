#![allow(dead_code)]

use std::{
    borrow::Cow,
    collections::BTreeMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use iterm_core::ssh::{HostKeyPolicy, SshConfig};
use russh::{
    Channel, ChannelId, MethodKind, MethodSet, Pty,
    keys::{HashAlg, PrivateKey, ssh_key::Algorithm},
    server::{
        self, Auth, ChannelOpenHandle, Msg, PublicKeyOffer, Response, Session, VerifiedPublicKey,
    },
};
use tokio::{net::TcpListener, sync::watch, task::JoinHandle, time::timeout};

pub const DEADLINE: Duration = Duration::from_secs(5);

#[derive(Clone, Copy)]
pub enum Mode {
    Password,
    EchoShell,
    SignaledShell,
    Key,
    Interactive,
    EmptyPrompts,
    KeyAndInteractive,
    PasswordAndInteractive,
    EndlessPrompts,
    TooManyPrompts,
    TooMuchText,
    PartialInteractive,
    /// Accepts the password only as the answer to a question, as many hardened servers do.
    PasswordPrompt,
    /// Lists the password method, but accepts the password only together with a one-time code,
    /// as OpenSSH does with Google Authenticator in PAM. It asks for one after the other.
    PasswordThenCode,
    /// Asks for the password and the code in one round.
    PasswordWithCode,
    /// Asks for nothing, as Tailscale SSH does.
    Open,
}

pub struct TestServer {
    pub host_key: PrivateKey,
    pub user_key: PrivateKey,
    pub credentials: Arc<AtomicUsize>,
    pub connections: Arc<AtomicUsize>,
    port: u16,
    disconnected: watch::Receiver<usize>,
    sockets: Arc<Mutex<Vec<std::net::TcpStream>>>,
    task: JoinHandle<()>,
}

impl TestServer {
    pub async fn start(mode: Mode) -> Self {
        Self::start_with_window(mode, 2_097_152).await
    }

    pub async fn start_with_window(mode: Mode, window_size: u32) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let host_key = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap();
        let user_key = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap();
        let config = Arc::new(server::Config {
            window_size,
            keys: vec![host_key.clone()],
            methods: MethodSet::from(
                &[
                    MethodKind::Password,
                    MethodKind::PublicKey,
                    MethodKind::KeyboardInteractive,
                ][..],
            ),
            auth_rejection_time: Duration::ZERO,
            auth_rejection_time_initial: Some(Duration::ZERO),
            ..Default::default()
        });
        let credentials = Arc::new(AtomicUsize::new(0));
        let connections = Arc::new(AtomicUsize::new(0));
        let sockets = Arc::new(Mutex::new(Vec::new()));
        let (ended, disconnected) = watch::channel(0);
        let task = tokio::spawn({
            let credentials = credentials.clone();
            let connections = connections.clone();
            let sockets = sockets.clone();
            let user_key = user_key.public_key().clone();
            async move {
                let mut tasks = tokio::task::JoinSet::new();
                loop {
                    tokio::select! {
                        accepted = listener.accept() => {
                            let (stream, _) = accepted.unwrap();
                            connections.fetch_add(1, Ordering::SeqCst);
                            let socket = stream.into_std().unwrap();
                            sockets.lock().unwrap().push(socket.try_clone().unwrap());
                            let stream = tokio::net::TcpStream::from_std(socket).unwrap();
                            let handler = Handler { mode, user_key: user_key.clone(), credentials: credentials.clone(), first_factor: false, round: 0, channels: BTreeMap::new() };
                            let config = config.clone();
                            let ended = ended.clone();
                            tasks.spawn(async move {
                                if let Ok(running) = server::run_stream(config, stream, handler).await { let _ = running.await; }
                                ended.send_modify(|count| *count += 1);
                            });
                        },
                        Some(_) = tasks.join_next(), if !tasks.is_empty() => {},
                    }
                }
            }
        });
        Self {
            host_key,
            user_key,
            credentials,
            connections,
            port,
            disconnected,
            sockets,
            task,
        }
    }

    pub fn config(&self) -> SshConfig {
        let mut config = SshConfig::new(
            "127.0.0.1",
            "tester",
            HostKeyPolicy::Sha256Fingerprint(
                self.host_key
                    .public_key()
                    .fingerprint(HashAlg::Sha256)
                    .to_string(),
            ),
        );
        config.port = self.port;
        config.connect_timeout = DEADLINE;
        config
    }

    pub async fn wait_disconnected(&self, count: usize) {
        let mut ended = self.disconnected.clone();
        timeout(DEADLINE, ended.wait_for(|ended| *ended >= count))
            .await
            .unwrap()
            .unwrap();
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        for socket in self.sockets.lock().unwrap().iter() {
            let _ = socket.shutdown(std::net::Shutdown::Both);
        }
        self.task.abort();
    }
}

struct Handler {
    mode: Mode,
    user_key: russh::keys::PublicKey,
    credentials: Arc<AtomicUsize>,
    first_factor: bool,
    round: usize,
    channels: BTreeMap<ChannelId, Channel<Msg>>,
}

/// A rejection that still allows every method, as OpenSSH sends until its attempt limit.
fn all_methods() -> Auth {
    Auth::Reject {
        proceed_with_methods: Some(MethodSet::from(
            &[
                MethodKind::Password,
                MethodKind::PublicKey,
                MethodKind::KeyboardInteractive,
            ][..],
        )),
        partial_success: false,
    }
}

impl Handler {
    fn code_prompts(&mut self, answers: Option<Vec<String>>) -> Auth {
        let together = matches!(self.mode, Mode::PasswordWithCode);
        let answers: Option<Vec<&str>> = answers
            .as_ref()
            .map(|answers| answers.iter().map(String::as_str).collect());
        let prompts: &[&str] = match (answers.as_deref(), together, self.round) {
            (None, true, _) => &["Password: ", "Verification code: "],
            (None, false, _) => &["Password: "],
            (Some(["secret", "123456"]), true, _) | (Some(["123456"]), false, 1) => {
                // OpenSSH reports that PAM succeeded by asking nothing.
                self.round = 2;
                &[]
            }
            (Some([]), _, 2) => return Auth::Accept,
            (Some(["secret"]), false, 0) if matches!(self.mode, Mode::PasswordPrompt) => {
                self.round = 2;
                &[]
            }
            (Some(["secret"]), false, 0) => {
                self.round = 1;
                &["Verification code: "]
            }
            _ => {
                self.round = 0;
                return all_methods();
            }
        };
        Auth::Partial {
            name: "".into(),
            instructions: "".into(),
            prompts: prompts
                .iter()
                .map(|prompt| (Cow::Borrowed(*prompt), false))
                .collect::<Vec<_>>()
                .into(),
        }
    }

    fn factor_result(&mut self, multi: bool) -> Auth {
        if multi {
            self.first_factor = true;
            Auth::Reject {
                proceed_with_methods: Some(MethodSet::from(&[MethodKind::KeyboardInteractive][..])),
                partial_success: true,
            }
        } else {
            Auth::Accept
        }
    }
}

impl server::Handler for Handler {
    type Error = russh::Error;

    async fn auth_none(&mut self, user: &str) -> Result<Auth, Self::Error> {
        Ok(if user == "tester" && matches!(self.mode, Mode::Open) {
            Auth::Accept
        } else {
            all_methods()
        })
    }

    async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
        self.credentials.fetch_add(1, Ordering::SeqCst);
        Ok(
            if user == "tester"
                && password == "secret"
                && matches!(
                    self.mode,
                    Mode::Password
                        | Mode::PasswordAndInteractive
                        | Mode::EchoShell
                        | Mode::SignaledShell
                )
            {
                self.factor_result(matches!(self.mode, Mode::PasswordAndInteractive))
            } else if matches!(self.mode, Mode::Password) {
                // Explicitly allow another password credential on this same
                // connection; russh otherwise removes a rejected method.
                all_methods()
            } else {
                Auth::reject()
            },
        )
    }

    async fn auth_publickey_offered(
        &mut self,
        user: &str,
        offer: PublicKeyOffer<'_>,
    ) -> Result<Auth, Self::Error> {
        Ok(if user == "tester" && offer.public_key == &self.user_key {
            Auth::Accept
        } else {
            Auth::reject()
        })
    }

    async fn auth_publickey(
        &mut self,
        user: &str,
        key: VerifiedPublicKey<'_>,
    ) -> Result<Auth, Self::Error> {
        self.credentials.fetch_add(1, Ordering::SeqCst);
        Ok(
            if user == "tester"
                && key.public_key == &self.user_key
                && matches!(self.mode, Mode::Key | Mode::KeyAndInteractive)
            {
                self.factor_result(matches!(self.mode, Mode::KeyAndInteractive))
            } else {
                Auth::reject()
            },
        )
    }

    async fn auth_keyboard_interactive<'a>(
        &'a mut self,
        user: &str,
        _: &str,
        response: Option<Response<'a>>,
    ) -> Result<Auth, Self::Error> {
        self.credentials.fetch_add(1, Ordering::SeqCst);
        if user == "tester"
            && matches!(
                self.mode,
                Mode::PasswordPrompt | Mode::PasswordThenCode | Mode::PasswordWithCode
            )
        {
            let answers = response.map(|answers| {
                answers
                    .map(|bytes| String::from_utf8(bytes.to_vec()).unwrap())
                    .collect()
            });
            return Ok(self.code_prompts(answers));
        }
        if user != "tester"
            || (!self.first_factor
                && !matches!(
                    self.mode,
                    Mode::Interactive
                        | Mode::EmptyPrompts
                        | Mode::EndlessPrompts
                        | Mode::TooManyPrompts
                        | Mode::TooMuchText
                        | Mode::PartialInteractive
                ))
        {
            return Ok(Auth::reject());
        }
        if matches!(self.mode, Mode::PartialInteractive) {
            if response.is_some() {
                self.round += 1;
                if self.round == 64 {
                    self.round = 0;
                    return Ok(Auth::Reject {
                        proceed_with_methods: Some(MethodSet::from(
                            &[MethodKind::KeyboardInteractive][..],
                        )),
                        partial_success: true,
                    });
                }
            }
            return Ok(Auth::Partial {
                name: "partial".into(),
                instructions: "continue".into(),
                prompts: vec![].into(),
            });
        }
        if matches!(
            self.mode,
            Mode::EndlessPrompts | Mode::TooManyPrompts | Mode::TooMuchText
        ) {
            let prompts = if matches!(self.mode, Mode::TooManyPrompts) {
                vec![(Cow::Borrowed("question"), false); 65]
            } else {
                vec![]
            };
            return Ok(Auth::Partial {
                name: "bounded".into(),
                instructions: if matches!(self.mode, Mode::TooMuchText) {
                    "x".repeat(65 * 1024).into()
                } else {
                    "again".into()
                },
                prompts: prompts.into(),
            });
        }
        if matches!(self.mode, Mode::EmptyPrompts) {
            return Ok(if response.is_none() {
                Auth::Partial {
                    name: "empty".into(),
                    instructions: "continue".into(),
                    prompts: vec![].into(),
                }
            } else {
                Auth::Accept
            });
        }
        if let Some(response) = response {
            let answers: Vec<_> = response
                .map(|bytes| String::from_utf8(bytes.to_vec()).unwrap())
                .collect();
            if self.round == 0 && answers == ["123456", "work"] {
                self.round = 1;
            } else if self.round == 1 && answers == ["yes"] {
                return Ok(Auth::Accept);
            } else {
                return Ok(Auth::reject());
            }
        }
        let prompts = if self.round == 0 {
            vec![
                (Cow::Borrowed("Code:"), false),
                (Cow::Borrowed("Label:"), true),
            ]
        } else {
            vec![(Cow::Borrowed("Confirm:"), true)]
        };
        Ok(Auth::Partial {
            name: "login".into(),
            instructions: "answer in order".into(),
            prompts: prompts.into(),
        })
    }

    async fn channel_open_session(
        &mut self,
        channel: Channel<Msg>,
        reply: ChannelOpenHandle,
        _: &mut Session,
    ) -> Result<(), Self::Error> {
        if matches!(self.mode, Mode::EchoShell) {
            // The server calls data() and also sends every packet to this bounded receiver.
            // Consume it like an interactive shell so a large echo can continue.
            tokio::spawn(async move {
                let mut channel = channel;
                while channel.wait().await.is_some() {}
            });
        } else {
            self.channels.insert(channel.id(), channel);
        }
        reply.accept().await;
        Ok(())
    }

    async fn pty_request(
        &mut self,
        channel: ChannelId,
        _: &str,
        _: u32,
        _: u32,
        _: u32,
        _: u32,
        _: &[(Pty, u32)],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        session.channel_success(channel)
    }
    async fn shell_request(
        &mut self,
        channel: ChannelId,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        session.channel_success(channel)
    }
    async fn data(
        &mut self,
        channel: ChannelId,
        bytes: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        if matches!(self.mode, Mode::SignaledShell) {
            session.exit_signal_request(channel, russh::Sig::TERM, false, "", "")?;
            session.data(channel, bytes.to_vec())?;
            return session.close(channel);
        }
        session.data(channel, bytes.to_vec())
    }
    async fn channel_close(
        &mut self,
        channel: ChannelId,
        _: &mut Session,
    ) -> Result<(), Self::Error> {
        self.channels.remove(&channel);
        Ok(())
    }
}
