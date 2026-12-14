// Integration test targets exercise different subsets of this shared fixture.
#![allow(dead_code)]

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs,
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

use iterm_core::ssh::{Authentication, HostKeyPolicy, SshConfig, SshSession, TerminalOptions};
use russh::{
    Channel, ChannelId, Pty,
    keys::{HashAlg, PrivateKey, PublicKey, ssh_key::Algorithm},
    server::{self, Auth, ChannelOpenHandle, Msg, Session},
};
use russh_sftp::protocol::{
    Attrs, Data, ExtendedReply, File, FileAttributes, Handle, Name, OpenFlags, Packet, SftpHandle,
    SftpString, Status, StatusCode, Version,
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
    OpenSshSymlinkOrder,
    Reject,
    Silent,
    NoVersion,
    RejectWrite,
    TrackFsync,
    RejectFsync,
    RejectOnePipelinedWrite,
    RejectSmallWrite,
    RejectUnalignedRepairWrite,
    RejectClose,
    MissingFileSize,
    EarlyReadEof,
    AppendOnlyWrites,
    SilentRead,
    SlowRead,
    SlowWrite,
    LostFirstWriteReply,
    LostWindowWriteReply,
    StallLastPrefetchedRead,
    DelayedOpen,
    ZeroWindow,
    DelayedFileOpen,
    BurstTerminal,
    UnsupportedFstat,
    MissingFstatReply,
    OverstatedFileSize,
    TraceReads,
}

type ReadTrace = Arc<Mutex<Vec<(u64, u32)>>>;

type PtySizes = Arc<Mutex<BTreeMap<ChannelId, (u32, u32)>>>;

pub struct TestServer {
    pub resizes: PtySizes,
    pub reads: ReadTrace,
    pub fsyncs: Arc<AtomicUsize>,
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
    pub password_attempts: Arc<AtomicUsize>,
    disconnects: watch::Receiver<usize>,
}

impl TestServer {
    pub async fn start(behavior: Behavior) -> Self {
        Self::start_configured(behavior, None, None).await
    }

    pub async fn start_with_user_key(key: PublicKey) -> Self {
        Self::start_configured(Behavior::Normal, None, Some(key)).await
    }

    pub async fn start_filesystem(root: &Path) -> Self {
        Self::start_filesystem_with_behavior(root, Behavior::Normal).await
    }

    pub async fn start_filesystem_with_behavior(root: &Path, behavior: Behavior) -> Self {
        Self::start_configured(behavior, Some(root.canonicalize().unwrap()), None).await
    }

    async fn start_configured(
        behavior: Behavior,
        root: Option<PathBuf>,
        user_key: Option<PublicKey>,
    ) -> Self {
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
        let password_attempts = Arc::new(AtomicUsize::new(0));
        let resizes = PtySizes::default();
        let reads = ReadTrace::default();
        let fsyncs = Arc::<AtomicUsize>::default();
        let handler = SshHandler {
            user_key,
            reads: reads.clone(),
            fsyncs: fsyncs.clone(),
            rejected_write: Default::default(),
            resizes: resizes.clone(),
            password_attempts: password_attempts.clone(),
            root,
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
                        // As in the client: without this, Nagle's algorithm and delayed
                        // ACKs add a fixed ~40 ms to request/reply exchanges on Linux.
                        stream.set_nodelay(true).unwrap();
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
            reads,
            fsyncs,
            resizes,
            files,
            closed,
            port,
            key,
            task,
            transport,
            connections,
            password_attempts,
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
    user_key: Option<PublicKey>,
    reads: ReadTrace,
    fsyncs: Arc<AtomicUsize>,
    rejected_write: Arc<AtomicBool>,
    resizes: PtySizes,
    password_attempts: Arc<AtomicUsize>,
    root: Option<PathBuf>,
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
            user_key: self.user_key.clone(),
            reads: self.reads.clone(),
            fsyncs: self.fsyncs.clone(),
            rejected_write: self.rejected_write.clone(),
            resizes: self.resizes.clone(),
            password_attempts: self.password_attempts.clone(),
            root: self.root.clone(),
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
        self.password_attempts.fetch_add(1, Ordering::SeqCst);
        Ok(
            if self.user_key.is_none() && user == "tester" && password == "secret" {
                Auth::Accept
            } else {
                Auth::reject()
            },
        )
    }

    async fn auth_publickey(
        &mut self,
        user: &str,
        key: server::VerifiedPublicKey<'_>,
    ) -> Result<Auth, Self::Error> {
        Ok(
            if user == "tester" && self.user_key.as_ref() == Some(key.public_key) {
                Auth::Accept
            } else {
                Auth::reject()
            },
        )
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
                    if let Some(root) = self.root.clone() {
                        let handler = Filesystem {
                            root,
                            behavior: self.behavior,
                            handles: BTreeMap::new(),
                        };
                        self.tasks
                            .push(tokio::spawn(russh_sftp::server::run(stream, handler)));
                        return Ok(());
                    }
                    let handler = Protocol {
                        reads: self.reads.clone(),
                        fsyncs: self.fsyncs.clone(),
                        rejected_write: self.rejected_write.clone(),
                        files: self.files.clone(),
                        behavior: self.behavior,
                        handles: BTreeMap::new(),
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
            if bytes == b"exit\r" {
                session.exit_status_request(channel, 0)?;
                session.eof(channel)?;
                session.close(channel)?;
            } else if matches!(self.behavior, Behavior::BurstTerminal) && bytes == b"burst" {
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
        columns: u32,
        rows: u32,
        _: u32,
        _: u32,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.resizes
            .lock()
            .unwrap()
            .insert(channel, (columns, rows));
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
    reads: ReadTrace,
    fsyncs: Arc<AtomicUsize>,
    rejected_write: Arc<AtomicBool>,
    files: Arc<Mutex<BTreeMap<String, Vec<u8>>>>,
    behavior: Behavior,
    handles: BTreeMap<SftpHandle, OpenHandle>,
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

// Include non-UTF-8 bytes so every transfer exercises opaque SFTP handles.
fn binary_handle(id: u32) -> SftpHandle {
    let mut bytes = vec![0xff];
    bytes.extend(id.to_be_bytes());
    bytes.into()
}

impl Protocol {
    fn handle(&mut self, id: u32, path: String) -> Handle {
        let handle = binary_handle(id);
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

    async fn init(&mut self, _: u32, _: HashMap<String, String>) -> Result<Version, StatusCode> {
        let mut version = Version::new();
        if matches!(self.behavior, Behavior::RejectSmallWrite) {
            version
                .extensions
                .insert(russh_sftp::extensions::LIMITS.into(), "1".into());
        }
        if matches!(self.behavior, Behavior::TrackFsync | Behavior::RejectFsync) {
            version
                .extensions
                .insert(russh_sftp::extensions::FSYNC.into(), "1".into());
        }
        Ok(version)
    }

    async fn extended(
        &mut self,
        id: u32,
        request: String,
        _: Vec<u8>,
    ) -> Result<Packet, StatusCode> {
        if request == russh_sftp::extensions::FSYNC {
            self.fsyncs.fetch_add(1, Ordering::Relaxed);
            return match self.behavior {
                Behavior::TrackFsync => Ok(Packet::Status(success(id))),
                Behavior::RejectFsync => Err(StatusCode::Failure),
                _ => Err(StatusCode::OpUnsupported),
            };
        }
        if matches!(self.behavior, Behavior::RejectSmallWrite)
            && request == russh_sftp::extensions::LIMITS
        {
            // OpenSSH limits, in order: packet size, read size, write size, handles.
            let data = [0u64, 0, 3000, 0]
                .into_iter()
                .flat_map(u64::to_be_bytes)
                .collect();
            return Ok(Packet::ExtendedReply(ExtendedReply { id, data }));
        }
        Err(StatusCode::OpUnsupported)
    }

    async fn fsetstat(
        &mut self,
        id: u32,
        handle: SftpHandle,
        attrs: FileAttributes,
    ) -> Result<Status, StatusCode> {
        if !matches!(
            self.behavior,
            Behavior::RejectSmallWrite | Behavior::RejectUnalignedRepairWrite
        ) {
            return Err(StatusCode::OpUnsupported);
        }
        let handle = self.handles.get(&handle).ok_or(StatusCode::Failure)?;
        let size = attrs.size.ok_or(StatusCode::OpUnsupported)?;
        let mut files = self.files.lock().unwrap();
        let bytes = files.get_mut(&handle.path).ok_or(StatusCode::NoSuchFile)?;
        bytes.truncate(usize::try_from(size).map_err(|_| StatusCode::Failure)?);
        Ok(success(id))
    }

    async fn realpath(&mut self, id: u32, path: SftpString) -> Result<Name, Self::Error> {
        let directory = if matches!(self.behavior, Behavior::Nested) {
            match path.as_bytes() {
                b"." | b"/" | b"/nested/.." => "/",
                b"/nested" | b"nested" | b"./nested" => "/nested",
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

    async fn opendir(&mut self, id: u32, path: SftpString) -> Result<Handle, Self::Error> {
        if !(path == "/" || (path == "/nested" && matches!(self.behavior, Behavior::Nested))) {
            return Err(StatusCode::NoSuchFile);
        }
        Ok(self.handle(id, path.into_string().map_err(|_| StatusCode::NoSuchFile)?))
    }

    async fn readdir(&mut self, id: u32, handle: SftpHandle) -> Result<Name, Self::Error> {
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

    async fn stat(&mut self, id: u32, path: SftpString) -> Result<Attrs, Self::Error> {
        let path = path.to_str().map_err(|_| StatusCode::NoSuchFile)?;
        let files = self.files.lock().unwrap();
        Ok(Attrs {
            id,
            attrs: attrs(files.get(path).ok_or(StatusCode::NoSuchFile)?.len()),
        })
    }

    async fn lstat(&mut self, id: u32, path: SftpString) -> Result<Attrs, Self::Error> {
        self.stat(id, path).await
    }

    async fn fstat(&mut self, id: u32, handle: SftpHandle) -> Result<Attrs, Self::Error> {
        let path = self
            .handles
            .get(&handle)
            .ok_or(StatusCode::Failure)?
            .path
            .clone();
        if matches!(self.behavior, Behavior::UnsupportedFstat) {
            return Err(StatusCode::OpUnsupported);
        }
        let mut response = self.stat(id, path.into()).await?;
        if matches!(self.behavior, Behavior::MissingFstatReply) {
            response.id = 0;
        }
        if matches!(self.behavior, Behavior::MissingFileSize) {
            response.attrs.size = None;
        }
        if matches!(self.behavior, Behavior::OverstatedFileSize) {
            response.attrs.size = response.attrs.size.map(|size| size + 1);
        }
        Ok(response)
    }

    async fn rename(
        &mut self,
        id: u32,
        old: SftpString,
        new: SftpString,
    ) -> Result<Status, Self::Error> {
        let old = old.to_str().map_err(|_| StatusCode::NoSuchFile)?;
        let new = new.into_string().map_err(|_| StatusCode::Failure)?;
        let mut files = self.files.lock().unwrap();
        if files.contains_key(&new) {
            return Err(StatusCode::Failure);
        }
        let contents = files.remove(old).ok_or(StatusCode::NoSuchFile)?;
        files.insert(new, contents);
        Ok(success(id))
    }

    async fn remove(&mut self, id: u32, path: SftpString) -> Result<Status, Self::Error> {
        self.files
            .lock()
            .unwrap()
            .remove(path.to_str().map_err(|_| StatusCode::NoSuchFile)?)
            .ok_or(StatusCode::NoSuchFile)?;
        Ok(success(id))
    }

    async fn open(
        &mut self,
        id: u32,
        path: SftpString,
        flags: OpenFlags,
        _: FileAttributes,
    ) -> Result<Handle, Self::Error> {
        let path = path.into_string().map_err(|_| StatusCode::Failure)?;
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
        handle: SftpHandle,
        offset: u64,
        len: u32,
    ) -> Result<Data, Self::Error> {
        if matches!(self.behavior, Behavior::TraceReads) {
            self.reads.lock().unwrap().push((offset, len));
        }
        if matches!(self.behavior, Behavior::SlowRead) {
            tokio::time::sleep(Duration::from_millis(125)).await;
        }
        if matches!(self.behavior, Behavior::SilentRead) {
            self.read_started.notify_one();
            std::future::pending::<()>().await;
        }
        let len = if matches!(self.behavior, Behavior::StallLastPrefetchedRead) {
            // A one-byte probe makes offsets equal to request positions.
            if offset == 16 {
                self.read_started.notify_one();
                std::future::pending::<()>().await;
            }
            1
        } else {
            len
        };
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
        handle: SftpHandle,
        offset: u64,
        data: Vec<u8>,
    ) -> Result<Status, Self::Error> {
        if matches!(self.behavior, Behavior::RejectWrite) {
            return Err(StatusCode::PermissionDenied);
        }
        if matches!(
            self.behavior,
            Behavior::SlowWrite | Behavior::LostFirstWriteReply
        ) {
            tokio::time::sleep(Duration::from_millis(125)).await;
        }
        let handle = self.handles.get(&handle).ok_or(StatusCode::Failure)?;
        let mut files = self.files.lock().unwrap();
        let contents = files.get_mut(&handle.path).ok_or(StatusCode::NoSuchFile)?;
        let offset = usize::try_from(offset).map_err(|_| StatusCode::Failure)?;
        if matches!(self.behavior, Behavior::RejectUnalignedRepairWrite)
            && offset == 5192 + 8192
            && !self.rejected_write.swap(true, Ordering::Relaxed)
        {
            return Err(StatusCode::Failure);
        }
        if matches!(self.behavior, Behavior::RejectSmallWrite)
            && offset == 3000
            && !self.rejected_write.swap(true, Ordering::Relaxed)
        {
            return Err(StatusCode::Failure);
        }
        if matches!(self.behavior, Behavior::RejectOnePipelinedWrite)
            && offset == 2 * 1024 * 1024
            && contents.len() == offset
        {
            return Err(StatusCode::Failure);
        }
        if matches!(self.behavior, Behavior::AppendOnlyWrites) && offset != contents.len() {
            return Err(StatusCode::Failure);
        }
        if contents.len() < offset + data.len() {
            contents.resize(offset + data.len(), 0);
        }
        contents[offset..offset + data.len()].copy_from_slice(&data);
        if matches!(self.behavior, Behavior::LostFirstWriteReply) && offset == 0
            // The second WRITE of an 8 KiB or a 32 KiB upload layout.
            || matches!(self.behavior, Behavior::LostWindowWriteReply)
                && matches!(offset, 8192 | 32768)
        {
            // Reply to an unknown ID so this WRITE stays unacknowledged while later replies arrive.
            return Ok(success(0));
        }
        Ok(success(id))
    }

    async fn close(&mut self, id: u32, handle: SftpHandle) -> Result<Status, Self::Error> {
        self.handles.remove(&handle).ok_or(StatusCode::Failure)?;
        if matches!(self.behavior, Behavior::RejectClose) {
            return Err(StatusCode::Failure);
        }
        Ok(success(id))
    }
}

// This variant backs each SSH session's SFTP channels with the same temporary
// directory. The OS supplies directory, file, and symlink semantics.
struct Filesystem {
    root: PathBuf,
    behavior: Behavior,
    handles: BTreeMap<SftpHandle, DiskHandle>,
}

enum DiskHandle {
    File(fs::File),
    Directory(fs::ReadDir),
}

fn status(error: io::Error) -> StatusCode {
    match error.kind() {
        io::ErrorKind::NotFound => StatusCode::NoSuchFile,
        io::ErrorKind::PermissionDenied => StatusCode::PermissionDenied,
        _ => StatusCode::Failure,
    }
}

fn native_path(bytes: &[u8]) -> Result<&Path, StatusCode> {
    #[cfg(unix)]
    {
        use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
        Ok(Path::new(OsStr::from_bytes(bytes)))
    }
    #[cfg(not(unix))]
    {
        std::str::from_utf8(bytes)
            .map(Path::new)
            .map_err(|_| StatusCode::Failure)
    }
}

fn wire_path(path: &Path) -> Result<SftpString, StatusCode> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        Ok(path.as_os_str().as_bytes().into())
    }
    #[cfg(not(unix))]
    {
        let path = path.to_str().ok_or(StatusCode::Failure)?;
        Ok(path.replace(std::path::MAIN_SEPARATOR, "/").into())
    }
}

impl Filesystem {
    fn local_path(&self, remote: &SftpString, follow: bool) -> Result<PathBuf, StatusCode> {
        if matches!(remote.as_bytes(), b"." | b"/") {
            return Ok(self.root.clone());
        }
        let relative = remote.strip_prefix(b"/").ok_or(StatusCode::NoSuchFile)?;
        let local = self.root.join(native_path(relative)?);
        let resolved = match local.file_name() {
            Some(name) if !follow || !local.is_symlink() => {
                let parent = local.parent().ok_or(StatusCode::Failure)?;
                parent.canonicalize().map_err(status)?.join(name)
            }
            _ => local.canonicalize().map_err(status)?,
        };
        if resolved.starts_with(&self.root) {
            Ok(resolved)
        } else {
            Err(StatusCode::PermissionDenied)
        }
    }

    fn handle(&mut self, id: u32, value: DiskHandle) -> Handle {
        let handle = binary_handle(id);
        self.handles.insert(handle.clone(), value);
        Handle { id, handle }
    }

    fn file(&mut self, handle: &SftpHandle) -> Result<&mut fs::File, StatusCode> {
        match self.handles.get_mut(handle) {
            Some(DiskHandle::File(file)) => Ok(file),
            _ => Err(StatusCode::Failure),
        }
    }
}

impl russh_sftp::server::Handler for Filesystem {
    type Error = StatusCode;

    fn unimplemented(&self) -> StatusCode {
        StatusCode::OpUnsupported
    }

    async fn realpath(&mut self, id: u32, path: SftpString) -> Result<Name, StatusCode> {
        let local = self
            .local_path(&path, true)?
            .canonicalize()
            .map_err(status)?;
        let relative = local
            .strip_prefix(&self.root)
            .map_err(|_| StatusCode::PermissionDenied)?;
        let path = SftpString::from("/").join(wire_path(relative)?);
        Ok(Name {
            id,
            files: vec![File::dummy(path)],
        })
    }

    async fn stat(&mut self, id: u32, path: SftpString) -> Result<Attrs, StatusCode> {
        let meta = self.local_path(&path, true)?.metadata().map_err(status)?;
        Ok(Attrs {
            id,
            attrs: (&meta).into(),
        })
    }

    async fn lstat(&mut self, id: u32, path: SftpString) -> Result<Attrs, StatusCode> {
        let meta = self
            .local_path(&path, false)?
            .symlink_metadata()
            .map_err(status)?;
        let mut attrs = FileAttributes::from(&meta);
        if matches!(self.behavior, Behavior::MissingFileSize) {
            attrs.size = None;
        }
        Ok(Attrs { id, attrs })
    }

    async fn fstat(&mut self, id: u32, handle: SftpHandle) -> Result<Attrs, StatusCode> {
        let meta = self.file(&handle)?.metadata().map_err(status)?;
        Ok(Attrs {
            id,
            attrs: (&meta).into(),
        })
    }

    async fn setstat(
        &mut self,
        id: u32,
        path: SftpString,
        attrs: FileAttributes,
    ) -> Result<Status, StatusCode> {
        let path = self.local_path(&path, false)?;
        let meta = path.symlink_metadata().map_err(status)?;
        if meta.is_symlink() {
            return Err(StatusCode::PermissionDenied);
        }
        #[cfg(unix)]
        if let Some(mode) = attrs.permissions {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(mode & 0o7777)).map_err(status)?;
        }
        #[cfg(not(unix))]
        let _ = attrs;
        Ok(success(id))
    }

    async fn fsetstat(
        &mut self,
        id: u32,
        handle: SftpHandle,
        _attrs: FileAttributes,
    ) -> Result<Status, StatusCode> {
        let _file = self.file(&handle)?;
        #[cfg(unix)]
        if let Some(mode) = _attrs.permissions {
            use std::os::unix::fs::PermissionsExt;
            _file
                .set_permissions(fs::Permissions::from_mode(mode & 0o7777))
                .map_err(status)?;
        }
        Ok(success(id))
    }

    async fn opendir(&mut self, id: u32, path: SftpString) -> Result<Handle, StatusCode> {
        let directory = fs::read_dir(self.local_path(&path, true)?).map_err(status)?;
        Ok(self.handle(id, DiskHandle::Directory(directory)))
    }

    async fn readdir(&mut self, id: u32, handle: SftpHandle) -> Result<Name, StatusCode> {
        let Some(DiskHandle::Directory(directory)) = self.handles.get_mut(&handle) else {
            return Err(StatusCode::Failure);
        };
        let mut files = Vec::new();
        for child in directory.take(32) {
            let child = child.map_err(status)?;
            let meta = child.path().symlink_metadata().map_err(status)?;
            files.push(File::new(
                wire_path(Path::new(&child.file_name()))?,
                (&meta).into(),
            ));
        }
        if files.is_empty() {
            return Err(StatusCode::Eof);
        }
        Ok(Name { id, files })
    }

    async fn mkdir(
        &mut self,
        id: u32,
        path: SftpString,
        _attrs: FileAttributes,
    ) -> Result<Status, StatusCode> {
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        if let Some(mode) = _attrs.permissions {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(mode & 0o7777);
        }
        builder
            .create(self.local_path(&path, false)?)
            .map_err(status)?;
        Ok(success(id))
    }

    async fn rmdir(&mut self, id: u32, path: SftpString) -> Result<Status, StatusCode> {
        fs::remove_dir(self.local_path(&path, false)?).map_err(status)?;
        Ok(success(id))
    }

    async fn remove(&mut self, id: u32, path: SftpString) -> Result<Status, StatusCode> {
        fs::remove_file(self.local_path(&path, false)?).map_err(status)?;
        Ok(success(id))
    }

    async fn rename(
        &mut self,
        id: u32,
        old: SftpString,
        new: SftpString,
    ) -> Result<Status, StatusCode> {
        let new = self.local_path(&new, false)?;
        if new.symlink_metadata().is_ok() {
            return Err(StatusCode::Failure);
        }
        fs::rename(self.local_path(&old, false)?, new).map_err(status)?;
        Ok(success(id))
    }

    #[cfg(unix)]
    async fn symlink(
        &mut self,
        id: u32,
        first: SftpString,
        second: SftpString,
    ) -> Result<Status, StatusCode> {
        let (link, target) = if matches!(self.behavior, Behavior::OpenSshSymlinkOrder) {
            (second, first)
        } else {
            (first, second)
        };
        let target = if target.starts_with(b"/") {
            // Keep the literal target, including any repeated separators.
            let mut local = self.root.as_os_str().to_owned();
            local.push(native_path(target.as_bytes())?);
            PathBuf::from(local)
        } else {
            PathBuf::from(&target)
        };
        std::os::unix::fs::symlink(target, self.local_path(&link, false)?).map_err(status)?;
        Ok(success(id))
    }

    #[cfg(unix)]
    async fn readlink(&mut self, id: u32, path: SftpString) -> Result<Name, StatusCode> {
        let target = fs::read_link(self.local_path(&path, false)?).map_err(status)?;
        let target = if target.is_absolute() {
            use std::os::unix::ffi::OsStrExt;
            let suffix = target
                .as_os_str()
                .as_bytes()
                .strip_prefix(self.root.as_os_str().as_bytes())
                .ok_or(StatusCode::PermissionDenied)?;
            match suffix {
                b"" => SftpString::from("/"),
                [b'/', ..] => SftpString::from(suffix),
                _ => return Err(StatusCode::PermissionDenied),
            }
        } else {
            SftpString::from(target)
        };
        Ok(Name {
            id,
            files: vec![File::dummy(target)],
        })
    }

    async fn open(
        &mut self,
        id: u32,
        path: SftpString,
        flags: OpenFlags,
        _attrs: FileAttributes,
    ) -> Result<Handle, StatusCode> {
        let exclusive = flags.contains(OpenFlags::CREATE | OpenFlags::EXCLUDE);
        let path = self.local_path(&path, !exclusive)?;
        let mut options = fs::OpenOptions::from(flags);
        #[cfg(unix)]
        if let Some(mode) = _attrs.permissions {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(mode & 0o7777);
        }
        let file = options.open(path).map_err(status)?;
        Ok(self.handle(id, DiskHandle::File(file)))
    }

    async fn read(
        &mut self,
        id: u32,
        handle: SftpHandle,
        offset: u64,
        len: u32,
    ) -> Result<Data, StatusCode> {
        if matches!(self.behavior, Behavior::EarlyReadEof) && offset > 0 {
            return Err(StatusCode::Eof);
        }
        let file = self.file(&handle)?;
        file.seek(SeekFrom::Start(offset)).map_err(status)?;
        let mut data = vec![0; len.min(64 * 1024) as usize];
        let count = file.read(&mut data).map_err(status)?;
        if count == 0 {
            return Err(StatusCode::Eof);
        }
        data.truncate(count);
        Ok(Data { id, data })
    }

    async fn write(
        &mut self,
        id: u32,
        handle: SftpHandle,
        offset: u64,
        data: Vec<u8>,
    ) -> Result<Status, StatusCode> {
        let file = self.file(&handle)?;
        file.seek(SeekFrom::Start(offset)).map_err(status)?;
        file.write_all(&data).map_err(status)?;
        Ok(success(id))
    }

    async fn close(&mut self, id: u32, handle: SftpHandle) -> Result<Status, StatusCode> {
        self.handles.remove(&handle).ok_or(StatusCode::Failure)?;
        Ok(success(id))
    }
}
