// Integration test targets exercise different subsets of this shared fixture.
#![allow(dead_code)]

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use iterm_core::ssh::{Authentication, HostKeyPolicy, SshConfig, SshSession, TerminalOptions};
use russh::{
    Channel, ChannelId, Pty,
    keys::{HashAlg, PrivateKey, ssh_key::Algorithm},
    server::{self, Auth, ChannelOpenHandle, Msg, Session},
};
use russh_sftp::protocol::{
    Attrs, Data, File, FileAttributes, Handle, Name, OpenFlags, Status, StatusCode,
};
use tokio::{
    net::TcpListener,
    sync::{Notify, mpsc, watch},
    task::JoinHandle,
    time::timeout,
};

pub const DEADLINE: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Default)]
pub enum Behavior {
    #[default]
    Normal,
    Nested,
    Reject,
    Silent,
    NoVersion,
    RejectWrite,
    RejectClose,
    SilentRead,
    DelayedOpen,
    ZeroWindow,
    DelayedFileOpen,
    BurstTerminal,
}

pub struct TestServer {
    pub files: Arc<Mutex<BTreeMap<String, Vec<u8>>>>,
    pub closed: mpsc::UnboundedReceiver<ChannelId>,
    pub open_started: Arc<Notify>,
    pub allow_open: Arc<Notify>,
    pub read_started: Arc<Notify>,
    pub file_open_started: Arc<Notify>,
    pub allow_file_open: Arc<Notify>,
    port: u16,
    key: PrivateKey,
    task: JoinHandle<()>,
    transport: Arc<Mutex<Vec<std::net::TcpStream>>>,
    pub connections: Arc<AtomicUsize>,
    disconnects: watch::Receiver<usize>,
}

impl TestServer {
    pub async fn start(behavior: Behavior) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let key = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap();
        let files = Arc::new(Mutex::new(BTreeMap::from([
            ("/hello.bin".into(), b"hello\0\xff\xfe".to_vec()),
            ("/empty".into(), vec![]),
        ])));
        if matches!(behavior, Behavior::Nested) {
            files
                .lock()
                .unwrap()
                .insert("/nested/inside.bin".into(), b"inside".to_vec());
        }
        let config = Arc::new(server::Config {
            keys: vec![key.clone()],
            auth_rejection_time: Duration::ZERO,
            auth_rejection_time_initial: Some(Duration::ZERO),
            window_size: if matches!(behavior, Behavior::ZeroWindow) {
                0
            } else {
                2_097_152
            },
            ..Default::default()
        });
        let (tx, closed) = mpsc::unbounded_channel();
        let open_started = Arc::new(Notify::new());
        let allow_open = Arc::new(Notify::new());
        let read_started = Arc::new(Notify::new());
        let file_open_started = Arc::new(Notify::new());
        let allow_file_open = Arc::new(Notify::new());
        let handler = SshHandler {
            files: files.clone(),
            behavior,
            channels: BTreeMap::new(),
            terminals: BTreeSet::new(),
            closed: tx,
            ended: BTreeSet::new(),
            tasks: vec![],
            open_started: open_started.clone(),
            allow_open: allow_open.clone(),
            read_started: read_started.clone(),
            file_open_started: file_open_started.clone(),
            allow_file_open: allow_file_open.clone(),
        };
        let transport = Arc::new(Mutex::new(Vec::new()));
        let socket_copy = transport.clone();
        let connections = Arc::new(AtomicUsize::new(0));
        let accepted = connections.clone();
        let (ended, disconnects) = watch::channel(0);
        let task = tokio::spawn(async move {
            let mut tasks = tokio::task::JoinSet::new();
            loop {
                tokio::select! {
                    accepted_stream = listener.accept() => {
                        let (stream, _) = accepted_stream.unwrap();
                        accepted.fetch_add(1, Ordering::SeqCst);
                        let socket = stream.into_std().unwrap();
                        socket_copy.lock().unwrap().push(socket.try_clone().unwrap());
                        let stream = tokio::net::TcpStream::from_std(socket).unwrap();
                        let config = config.clone();
                        let handler = handler.fork();
                        let ended = ended.clone();
                        tasks.spawn(async move {
                            if let Ok(running) = server::run_stream(config, stream, handler).await {
                                let _ = running.await;
                            }
                            ended.send_modify(|count| *count += 1);
                        });
                    },
                    Some(_) = tasks.join_next(), if !tasks.is_empty() => {},
                }
            }
        });
        Self {
            files,
            closed,
            port,
            key,
            task,
            transport,
            connections,
            disconnects,
            open_started,
            allow_open,
            read_started,
            file_open_started,
            allow_file_open,
        }
    }

    pub fn config(&self) -> SshConfig {
        let mut config = SshConfig::new(
            "127.0.0.1",
            "tester",
            HostKeyPolicy::Sha256Fingerprint(
                self.key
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
        let mut receiver = self.disconnects.clone();
        timeout(DEADLINE, receiver.wait_for(|ended| *ended >= count))
            .await
            .unwrap()
            .unwrap();
    }

    pub async fn connect(&self) -> SshSession {
        SshSession::connect(
            self.config(),
            Authentication::Password("secret".into()),
            TerminalOptions::default(),
        )
        .await
        .unwrap()
    }

    pub fn break_transport(&self) {
        for socket in self.transport.lock().unwrap().iter() {
            let _ = socket.shutdown(std::net::Shutdown::Both);
        }
    }

    pub async fn channel_closed(&mut self) {
        timeout(DEADLINE, self.closed.recv())
            .await
            .expect("SFTP channel leaked")
            .unwrap();
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.break_transport();
        self.task.abort();
    }
}

struct SshHandler {
    files: Arc<Mutex<BTreeMap<String, Vec<u8>>>>,
    behavior: Behavior,
    channels: BTreeMap<ChannelId, Channel<Msg>>,
    terminals: BTreeSet<ChannelId>,
    closed: mpsc::UnboundedSender<ChannelId>,
    ended: BTreeSet<ChannelId>,
    tasks: Vec<JoinHandle<()>>,
    open_started: Arc<Notify>,
    allow_open: Arc<Notify>,
    read_started: Arc<Notify>,
    file_open_started: Arc<Notify>,
    allow_file_open: Arc<Notify>,
}

impl SshHandler {
    fn fork(&self) -> Self {
        Self {
            files: self.files.clone(),
            behavior: self.behavior,
            channels: BTreeMap::new(),
            terminals: BTreeSet::new(),
            closed: self.closed.clone(),
            ended: BTreeSet::new(),
            tasks: vec![],
            open_started: self.open_started.clone(),
            allow_open: self.allow_open.clone(),
            read_started: self.read_started.clone(),
            file_open_started: self.file_open_started.clone(),
            allow_file_open: self.allow_file_open.clone(),
        }
    }
}

impl Drop for SshHandler {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

impl server::Handler for SshHandler {
    type Error = russh::Error;

    async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
        Ok(if user == "tester" && password == "secret" {
            Auth::Accept
        } else {
            Auth::reject()
        })
    }

    async fn channel_open_session(
        &mut self,
        channel: Channel<Msg>,
        reply: ChannelOpenHandle,
        _: &mut Session,
    ) -> Result<(), Self::Error> {
        self.channels.insert(channel.id(), channel);
        if matches!(self.behavior, Behavior::DelayedOpen) && !self.terminals.is_empty() {
            self.open_started.notify_one();
            let gate = self.allow_open.clone();
            self.tasks.push(tokio::spawn(async move {
                gate.notified().await;
                reply.accept().await;
            }));
        } else {
            reply.accept().await;
        }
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
        self.terminals.insert(channel);
        session.channel_success(channel)?;
        Ok(())
    }

    async fn shell_request(
        &mut self,
        channel: ChannelId,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        session.channel_success(channel)?;
        Ok(())
    }

    async fn subsystem_request(
        &mut self,
        channel: ChannelId,
        name: &str,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        assert_eq!(name, "sftp");
        match self.behavior {
            Behavior::Reject => session.channel_failure(channel)?,
            Behavior::Silent => {}
            _ => {
                session.channel_success(channel)?;
                if !matches!(self.behavior, Behavior::NoVersion) {
                    let stream = self.channels.remove(&channel).unwrap().into_stream();
                    let handler = Protocol {
                        files: self.files.clone(),
                        behavior: self.behavior,
                        handles: BTreeMap::new(),
                        next: 0,
                        read_started: self.read_started.clone(),
                        file_open_started: self.file_open_started.clone(),
                        allow_file_open: self.allow_file_open.clone(),
                    };
                    self.tasks.push(tokio::spawn(async move {
                        russh_sftp::server::run(stream, handler).await;
                    }));
                }
            }
        }
        Ok(())
    }

    async fn data(
        &mut self,
        channel: ChannelId,
        bytes: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        if self.terminals.contains(&channel) {
            if matches!(self.behavior, Behavior::BurstTerminal) && bytes == b"burst" {
                for _ in 0..200 {
                    session.data(channel, vec![b'x'; 8 * 1024])?;
                }
            } else {
                session.data(channel, bytes.to_vec())?;
            }
        }
        Ok(())
    }

    async fn window_change_request(
        &mut self,
        channel: ChannelId,
        _: u32,
        _: u32,
        _: u32,
        _: u32,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        session.data(channel, b"resized".to_vec())?;
        Ok(())
    }

    async fn channel_eof(
        &mut self,
        channel: ChannelId,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        session.close(channel)?;
        self.channels.remove(&channel);
        if self.ended.insert(channel) {
            let _ = self.closed.send(channel);
        }
        Ok(())
    }

    async fn channel_close(
        &mut self,
        channel: ChannelId,
        _: &mut Session,
    ) -> Result<(), Self::Error> {
        self.channels.remove(&channel);
        if self.ended.insert(channel) {
            let _ = self.closed.send(channel);
        }
        Ok(())
    }
}

struct OpenHandle {
    path: String,
    listed: bool,
}

struct Protocol {
    files: Arc<Mutex<BTreeMap<String, Vec<u8>>>>,
    behavior: Behavior,
    handles: BTreeMap<String, OpenHandle>,
    next: usize,
    read_started: Arc<Notify>,
    file_open_started: Arc<Notify>,
    allow_file_open: Arc<Notify>,
}

fn attrs(size: usize) -> FileAttributes {
    FileAttributes {
        size: Some(size as u64),
        permissions: Some(0o100644),
        atime: Some(1_700_000_000),
        mtime: Some(1_700_000_000),
        ..FileAttributes::empty()
    }
}

fn success(id: u32) -> Status {
    Status {
        id,
        status_code: StatusCode::Ok,
        error_message: String::new(),
        language_tag: "en".into(),
    }
}

impl Protocol {
    fn handle(&mut self, id: u32, path: String) -> Handle {
        self.next += 1;
        let handle = self.next.to_string();
        self.handles.insert(
            handle.clone(),
            OpenHandle {
                path,
                listed: false,
            },
        );
        Handle { id, handle }
    }
}

impl russh_sftp::server::Handler for Protocol {
    type Error = StatusCode;
    fn unimplemented(&self) -> Self::Error {
        StatusCode::OpUnsupported
    }

    async fn realpath(&mut self, id: u32, path: String) -> Result<Name, Self::Error> {
        let directory = if matches!(self.behavior, Behavior::Nested) {
            match path.as_str() {
                "." | "/" | "/nested/.." => "/",
                "/nested" => "/nested",
                _ => return Err(StatusCode::NoSuchFile),
            }
        } else {
            "/"
        };
        Ok(Name {
            id,
            files: vec![File::dummy(directory)],
        })
    }

    async fn opendir(&mut self, id: u32, path: String) -> Result<Handle, Self::Error> {
        if !(path == "/" || (path == "/nested" && matches!(self.behavior, Behavior::Nested))) {
            return Err(StatusCode::NoSuchFile);
        }
        Ok(self.handle(id, path))
    }

    async fn readdir(&mut self, id: u32, handle: String) -> Result<Name, Self::Error> {
        let entry = self.handles.get_mut(&handle).ok_or(StatusCode::Failure)?;
        if entry.listed {
            return Err(StatusCode::Eof);
        }
        entry.listed = true;
        let storage = self.files.lock().unwrap();
        let nested = matches!(self.behavior, Behavior::Nested);
        let prefix = format!("{}/", entry.path.trim_end_matches('/'));
        let mut files: Vec<_> = storage
            .iter()
            .filter_map(|(path, data)| {
                let name = path.strip_prefix(&prefix)?;
                if nested && name.contains('/') {
                    return None;
                }
                Some(File::new(name, attrs(data.len())))
            })
            .collect();
        if nested && entry.path == "/" {
            files.push(File::new(
                "nested",
                FileAttributes {
                    permissions: Some(0o040755),
                    ..FileAttributes::empty()
                },
            ));
        }
        Ok(Name { id, files })
    }

    async fn stat(&mut self, id: u32, path: String) -> Result<Attrs, Self::Error> {
        let files = self.files.lock().unwrap();
        Ok(Attrs {
            id,
            attrs: attrs(files.get(&path).ok_or(StatusCode::NoSuchFile)?.len()),
        })
    }

    async fn open(
        &mut self,
        id: u32,
        path: String,
        flags: OpenFlags,
        _: FileAttributes,
    ) -> Result<Handle, Self::Error> {
        // POSIX servers can accept a directory OPEN and reject its first READ.
        if path == "/directory" {
            return Ok(self.handle(id, path));
        }
        {
            let mut files = self.files.lock().unwrap();
            if flags.contains(OpenFlags::EXCLUDE) && files.contains_key(&path) {
                return Err(StatusCode::Failure);
            }
            if flags.contains(OpenFlags::CREATE) {
                files.entry(path.clone()).or_default();
            }
            let contents = files.get_mut(&path).ok_or(StatusCode::NoSuchFile)?;
            if flags.contains(OpenFlags::TRUNCATE) {
                contents.clear();
            }
        }
        let handle = self.handle(id, path);
        if matches!(self.behavior, Behavior::DelayedFileOpen) {
            self.file_open_started.notify_one();
            self.allow_file_open.notified().await;
        }
        Ok(handle)
    }

    async fn read(
        &mut self,
        id: u32,
        handle: String,
        offset: u64,
        len: u32,
    ) -> Result<Data, Self::Error> {
        if matches!(self.behavior, Behavior::SilentRead) {
            self.read_started.notify_one();
            std::future::pending::<()>().await;
        }
        let handle = self.handles.get(&handle).ok_or(StatusCode::Failure)?;
        let files = self.files.lock().unwrap();
        let data = files.get(&handle.path).ok_or(StatusCode::NoSuchFile)?;
        let offset = usize::try_from(offset).map_err(|_| StatusCode::Failure)?;
        if offset >= data.len() {
            return Err(StatusCode::Eof);
        }
        Ok(Data {
            id,
            data: data[offset..(offset + len as usize).min(data.len())].to_vec(),
        })
    }

    async fn write(
        &mut self,
        id: u32,
        handle: String,
        offset: u64,
        data: Vec<u8>,
    ) -> Result<Status, Self::Error> {
        if matches!(self.behavior, Behavior::RejectWrite) {
            return Err(StatusCode::PermissionDenied);
        }
        let handle = self.handles.get(&handle).ok_or(StatusCode::Failure)?;
        let mut files = self.files.lock().unwrap();
        let contents = files.get_mut(&handle.path).ok_or(StatusCode::NoSuchFile)?;
        let offset = usize::try_from(offset).map_err(|_| StatusCode::Failure)?;
        if contents.len() < offset + data.len() {
            contents.resize(offset + data.len(), 0);
        }
        contents[offset..offset + data.len()].copy_from_slice(&data);
        Ok(success(id))
    }

    async fn close(&mut self, id: u32, handle: String) -> Result<Status, Self::Error> {
        self.handles.remove(&handle).ok_or(StatusCode::Failure)?;
        if matches!(self.behavior, Behavior::RejectClose) {
            return Err(StatusCode::Failure);
        }
        Ok(success(id))
    }
}
