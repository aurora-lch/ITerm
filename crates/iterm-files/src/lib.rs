//! Independent SFTP operations on the authenticated transport retained by a file tab.

mod i18n;
pub use i18n::{set_file_localizer, supported_locales, ui_locale};
mod download;
mod download_journal;
mod operations;
mod remote_path;
mod shell_directory;
pub use remote_path::{display_remote_path, remote_path_bytes, remote_path_id};
pub use shell_directory::{directory_from_prompt, directory_from_shell_title};
mod transfer_rate;
pub use transfer_rate::TransferRate;
mod upload;
mod upload_journal;
pub use download::DownloadAttempt;
use download_journal::DownloadJournal;
pub use download_journal::PendingDownload;
pub use upload::UploadCommand;
use upload_journal::{Endpoint, UploadJournal};
pub use upload_journal::{PendingUpload, UploadLease};

use std::{fmt::Display, future::Future, sync::Arc};

use iterm_core::{
    sftp::{self, protocol::FileType},
    ssh::{ConnectionState, SshConnection},
};
use tokio::{
    runtime::Handle,
    sync::{Semaphore, watch},
};

/// Downloads that run at once per backend. Each holds an SFTP channel for its
/// whole transfer, so a cap keeps channels free for directory reads; the core
/// connection budget queues any further channel.
const DOWNLOADS_PER_BACKEND: usize = 2;

use crate::i18n::{tr, tr_args};

#[derive(Clone, Debug)]
pub struct RemoteEntry {
    /// Presentation label for this directory row.
    pub name: String,
    /// Lossless identity returned by the server, used for all operations.
    pub path: String,
    pub kind: FileType,
    pub size: Option<u64>,
    pub modified: Option<u32>,
    pub permissions: Option<u32>,
}

#[derive(Clone)]
pub struct FilesBackend {
    pub host: String,
    pub runtime: Handle,
    pub closed: watch::Receiver<ConnectionState>,
    upload_scheduler: iterm_core::session::UploadScheduler,
    connection: SshConnection,
    uploads: UploadJournal,
    downloads: DownloadJournal,
    download_slots: Arc<Semaphore>,
}

impl FilesBackend {
    pub async fn open(
        host: String,
        port: u16,
        username: String,
        connection: SshConnection,
        manager: &iterm_core::session::SessionManager,
    ) -> Result<Self, String> {
        if !connection.matches_endpoint(&host, port, &username) {
            return Err(tr("files-endpoint-mismatch"));
        }
        let endpoint = Endpoint {
            host: host.clone(),
            port,
            username,
            host_key: connection.server_fingerprint().to_owned(),
        };
        let backend = Self {
            uploads: UploadJournal::new(endpoint.clone()),
            downloads: DownloadJournal::new(endpoint),
            host,
            runtime: Handle::current(),
            closed: connection.subscribe(),
            upload_scheduler: manager.upload_scheduler(connection.id()),
            connection,
            download_slots: Arc::new(Semaphore::new(DOWNLOADS_PER_BACKEND)),
        };
        // Complete subsystem negotiation, including its version handshake, before
        // the UI commits the tab. Directory reads and transfers own new channels.
        drop(backend.open_channel().await?);
        Ok(backend)
    }

    /// Use an application-specific journal directory (for instance, an isolated test container).
    pub fn with_journal_root(mut self, root: &std::path::Path) -> Self {
        self.uploads.directory = Some(root.join("uploads"));
        self.downloads.directory = Some(root.join("downloads"));
        self
    }

    pub fn is_open(&self) -> bool {
        self.connection.is_open()
    }

    pub async fn wait_closed(&self) {
        let mut state = self.closed.clone();
        let _ = state
            .wait_for(|state| *state != ConnectionState::Connected)
            .await;
    }

    async fn open_channel(&self) -> Result<sftp::SftpSession, String> {
        self.connection
            .open_sftp()
            .await
            .map_err(|e| operation_error("files-sftp-open-error", e))
    }

    async fn while_connected<T>(
        &self,
        operation: impl Future<Output = Result<T, String>>,
    ) -> Result<T, String> {
        tokio::select! {
            biased;
            _ = self.wait_closed() => Err(tr("files-session-ended")),
            result = operation => result,
        }
    }

    // Each request owns its channel. Dropping the future closes that channel
    // even during setup or a stalled transfer, without interrupting the shell.
    pub async fn list(&self, path: String) -> Result<(String, Vec<RemoteEntry>), String> {
        self.while_connected(async {
            let channel = self.open_channel().await?;
            let directory = channel
                .canonicalize(remote_path_bytes(&path)?)
                .await
                .map_err(|e| operation_error("files-resolve-directory-error", e))?;
            let directory_id = remote_path_id(directory.as_bytes())?;
            if !valid_directory(&directory_id) {
                return Err(tr("files-invalid-directory"));
            }
            let listing = channel
                .read_dir(directory)
                .await
                .map_err(|e| operation_error("files-list-directory-error", e))?;
            let mut entries: Vec<_> = listing
                .filter_map(|entry| {
                    let name = remote_path_id(entry.file_name().as_bytes()).ok()?;
                    let path = child_path(&directory_id, &name).ok()?;
                    let metadata = entry.metadata();
                    let kind = metadata.file_type();
                    Some(RemoteEntry {
                        name: display_remote_path(&name),
                        path,
                        kind,
                        size: metadata.size,
                        modified: metadata.mtime,
                        permissions: metadata.permissions,
                    })
                })
                .collect();
            entries.sort_by(|a, b| {
                b.kind
                    .is_dir()
                    .cmp(&a.kind.is_dir())
                    .then_with(|| a.name.cmp(&b.name))
                    .then_with(|| a.path.cmp(&b.path))
            });
            Ok((directory_id, entries))
        })
        .await
    }
}

fn operation_error(action_id: &str, error: impl Display) -> String {
    let action = tr(action_id);
    let details = error.to_string();
    if details.trim().is_empty() {
        tr_args("files-error-without-details", &[("action", &action)])
    } else {
        tr_args(
            "files-error-with-details",
            &[("action", &action), ("details", &details)],
        )
    }
}

/// Extract the remote path from a shell's OSC 7 file URI. The SSH transport
/// supplies the endpoint independently, so shell hostnames may be aliases.
pub fn osc7_directory(report: &str) -> Option<String> {
    let uri = fluent_uri::Uri::parse(report).ok()?;
    let authority = uri.authority()?;
    if !uri.scheme()?.as_str().eq_ignore_ascii_case("file")
        || authority.userinfo().is_some()
        || authority.port().is_some()
        || uri.query().is_some()
        || uri.fragment().is_some()
    {
        return None;
    }
    let path = uri.path().as_estr().decode().into_string().ok()?;
    (valid_directory(&path) && !path.chars().any(char::is_control)).then(|| path.into_owned())
}

fn valid_directory(directory: &str) -> bool {
    directory.starts_with('/')
        && (!directory.contains('\0') || remote_path_bytes(directory).is_ok())
        && !directory.split('/').any(|part| matches!(part, "." | ".."))
}

fn child_path(directory: &str, name: &str) -> Result<String, String> {
    if !valid_directory(directory)
        || matches!(name, "" | "." | "..")
        || name.contains('/')
        || (name.contains('\0') && remote_path_bytes(name).is_err())
    {
        return Err(tr("files-invalid-path"));
    }
    Ok(format!("{}/{name}", directory.trim_end_matches('/')))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joins_remote_children_without_native_path_separators() {
        assert_eq!(child_path("/", "hello 界.txt").unwrap(), "/hello 界.txt");
        assert_eq!(child_path("/", r"a\b:c").unwrap(), r"/a\b:c");
        assert_eq!(child_path("/C:/Users", "test").unwrap(), "/C:/Users/test");
        assert_eq!(
            child_path("/home/alice/", ".env").unwrap(),
            "/home/alice/.env"
        );
    }

    #[test]
    fn keeps_server_errors_visible_when_the_failure_has_no_detail() {
        assert_eq!(operation_error("files-upload-failed", ""), "Upload failed.");
        assert_eq!(
            operation_error("files-upload-failed", "Access denied"),
            "Upload failed: Access denied"
        );
    }

    #[test]
    fn rejects_invalid_remote_names() {
        for name in ["", ".", "..", "/outside", "a/b", "bad\0name"] {
            assert!(child_path("/home/alice", name).is_err(), "{name:?}");
        }
    }
}

#[cfg(test)]
#[path = "../../core/tests/support/sftp_server.rs"]
mod server;

#[cfg(test)]
mod transfer_tests {
    use super::server::{Behavior, DEADLINE, TestServer};
    use iterm_core::{session::SessionManager, ssh::Authentication};
    use tokio::time::timeout;

    pub(super) async fn start(server: &TestServer) -> (SessionManager, super::FilesBackend) {
        let manager = SessionManager::new();
        let config = server.config();
        let connection = manager
            .connect(config.clone(), Authentication::Password("secret".into()))
            .await
            .unwrap();
        let files = super::FilesBackend::open(
            config.host,
            config.port,
            config.username,
            connection,
            &manager,
        )
        .await
        .unwrap();
        (manager, files)
    }

    #[tokio::test]
    async fn navigates_into_a_subdirectory_and_back_to_root() {
        timeout(DEADLINE, async {
            let server = TestServer::start(Behavior::Nested).await;
            let (_session, files) = start(&server).await;
            let (root, entries) = files.list(".".into()).await.unwrap();
            let nested = &entries[0];
            assert_eq!(nested.path, "/nested");
            assert!(nested.kind.is_dir());
            assert_eq!(nested.permissions, Some(0o040755));
            assert_eq!(nested.modified, None);
            assert!(!nested.kind.is_file());
            let (path, children) = files.list(nested.path.clone()).await.unwrap();
            assert_eq!(path, "/nested");
            assert_eq!(children.len(), 1);
            assert_eq!(children[0].path, "/nested/inside.bin");
            assert!(children[0].kind.is_file());
            assert_eq!(children[0].permissions, Some(0o100644));
            assert_eq!(children[0].modified, Some(1_700_000_000));
            assert_eq!(
                children[0].size,
                Some(server.files.lock().unwrap()["/nested/inside.bin"].len() as u64)
            );
            assert_eq!(files.list(format!("{path}/..")).await.unwrap().0, root);
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn lists_and_transfers_without_replacing_existing_destinations() {
        timeout(DEADLINE, async {
            let server = TestServer::start(Behavior::Normal).await;
            server
                .files
                .lock()
                .unwrap()
                .insert("/../escape".into(), vec![]);
            let (_session, files) = start(&server).await;
            let (home, entries) = files.list(".".into()).await.unwrap();
            assert_eq!(home, "/");
            assert_eq!(entries.len(), 2);
            assert_eq!(entries[1].name, "hello.bin");
            assert_eq!(entries[1].path, "/hello.bin");
            assert!(entries[1].kind.is_file());
            assert!(!entries[1].kind.is_dir());

            let temp = tempfile::tempdir().unwrap();
            let source = temp.path().join("archive.bin");
            let downloads = temp.path().join("Downloads");
            let local_copy = downloads.join("archive.bin");
            std::fs::write(&source, b"hello\0\xff").unwrap();
            assert_eq!(files.upload(source.clone(), home.clone()).await.unwrap(), 7);
            std::fs::write(&source, b"replacement").unwrap();
            assert!(files.upload(source, home).await.is_err());
            let remote = "/archive.bin".to_owned();
            assert_eq!(
                files.download(remote, downloads).await.unwrap(),
                (7, local_copy.clone())
            );
            assert_eq!(std::fs::read(local_copy).unwrap(), b"hello\0\xff");
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn concurrent_downloads_preserve_existing_files_and_save_both_copies() {
        timeout(DEADLINE, async {
            let server = TestServer::start(Behavior::Normal).await;
            let (_session, files) = start(&server).await;
            let disk = tempfile::tempdir().unwrap();
            let directory = disk.path();
            std::fs::write(directory.join("hello.bin"), b"keep").unwrap();
            let (first, second) = tokio::join!(
                files.download("/hello.bin".into(), directory.to_owned()),
                files.download("/hello.bin".into(), directory.to_owned())
            );
            first.unwrap();
            second.unwrap();
            assert_eq!(std::fs::read(directory.join("hello.bin")).unwrap(), b"keep");
            let expected = &server.files.lock().unwrap()["/hello.bin"];
            for copy in ["hello (1).bin", "hello (2).bin"] {
                assert_eq!(&std::fs::read(directory.join(copy)).unwrap(), expected);
            }
            assert_eq!(std::fs::read_dir(directory).unwrap().count(), 3);
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn disconnect_keeps_a_download_partial_in_its_original_directory() {
        let server = TestServer::start(Behavior::Normal).await;
        let content: Vec<u8> = (0..4 * 1024 * 1024).map(|i| (i % 251) as u8).collect();
        server
            .files
            .lock()
            .unwrap()
            .insert("/large".into(), content.clone());
        let (_manager, files) = start(&server).await;
        let destination = tempfile::tempdir().unwrap();
        let (_control, paused) = tokio::sync::watch::channel(false);
        let mut interrupted = false;
        let result = files
            .download_with_progress(
                "/large".into(),
                "large".into(),
                destination.path().to_owned(),
                |done, _| {
                    if done >= 2 * 1024 * 1024 && !interrupted {
                        interrupted = true;
                        server.break_transport();
                    }
                },
                paused,
            )
            .await;
        assert!(interrupted && result.is_err());
        assert!(!destination.path().join("large").exists());
        let partials: Vec<_> = std::fs::read_dir(destination.path()).unwrap().collect();
        assert_eq!(
            partials.len(),
            1,
            "disconnect discarded the download partial"
        );
        assert!(partials[0].as_ref().unwrap().metadata().unwrap().len() > 0);
        drop(files);
        drop(_manager);

        let (_new_session, reconnected) = start(&server).await;
        let records = reconnected.pending_downloads().await.unwrap();
        assert_eq!(records.len(), 1);
        let job = &records[0];
        assert!(!job.active && job.completed > 0);
        assert_eq!(job.directory, destination.path());
        let mut first_progress = None;
        let (_control, paused) = tokio::sync::watch::channel(false);
        let result = reconnected
            .run_download(
                super::DownloadAttempt::Resume {
                    id: job.id,
                    strict: false,
                },
                job.remote.clone(),
                job.name.clone(),
                job.directory.clone(),
                |bytes, _| {
                    first_progress.get_or_insert(bytes);
                },
                paused,
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(first_progress, Some(job.completed));
        assert_eq!(
            result,
            (content.len() as u64, destination.path().join("large"))
        );
        assert_eq!(std::fs::read(result.1).unwrap(), content);
        assert!(reconnected.pending_downloads().await.unwrap().is_empty());
        assert_eq!(std::fs::read_dir(destination.path()).unwrap().count(), 1);
    }

    #[tokio::test]
    async fn a_disconnect_before_the_first_read_can_be_resumed() {
        let server = TestServer::start(Behavior::SilentRead).await;
        let (_session, files) = start(&server).await;
        let destination = tempfile::tempdir().unwrap();
        let download = files.download("/hello.bin".into(), destination.path().to_owned());
        tokio::pin!(download);
        tokio::select! {
            result = &mut download => panic!("download ended before disconnect: {result:?}"),
            _ = server.read_started.notified() => server.break_transport(),
        }
        assert!(download.await.is_err());
        let (_new_session, reconnected) = start(&server).await;
        let jobs = reconnected.pending_downloads().await.unwrap();
        assert_eq!(jobs.len(), 1);
        assert_eq!((jobs[0].completed, jobs[0].total), (0, Some(8)));
        assert_eq!(
            reconnected.discard_download(jobs[0].id).await.unwrap(),
            None
        );
    }

    #[tokio::test]
    async fn cancelling_a_download_releases_its_channel_and_leaves_the_session_open() {
        timeout(DEADLINE, async {
            let mut server = TestServer::start(Behavior::SilentRead).await;
            let (_session, files) = start(&server).await;
            let temp = tempfile::tempdir().unwrap();
            let directory = temp.path();
            server.channel_closed().await; // initial subsystem probe
            let mut download = Box::pin(files.download("/hello.bin".into(), directory.to_owned()));
            tokio::select! {
                _ = server.read_started.notified() => {}
                result = &mut download => panic!("expected a pending read: {result:?}"),
            }
            drop(download);
            server.channel_closed().await;
            assert_eq!(std::fs::read_dir(directory).unwrap().count(), 0);
            assert!(files.list(".".into()).await.is_ok());
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn truncated_remote_download_never_publishes_a_numbered_copy() {
        let server = TestServer::start(Behavior::Normal).await;
        server
            .files
            .lock()
            .unwrap()
            .insert("/archive".into(), vec![11; 512 * 1024]);
        let (_session, files) = start(&server).await;
        let disk = tempfile::tempdir().unwrap();
        let original = disk.path().join("archive");
        std::fs::write(&original, b"previous download").unwrap();
        let (_control, paused) = tokio::sync::watch::channel(false);
        let result = files
            .download_with_progress(
                "/archive".into(),
                "archive".into(),
                disk.path().to_owned(),
                |done, _| {
                    if done == 0 {
                        server
                            .files
                            .lock()
                            .unwrap()
                            .get_mut("/archive")
                            .unwrap()
                            .truncate(43);
                    }
                },
                paused,
            )
            .await;
        assert!(result.is_err());
        assert_eq!(std::fs::read(&original).unwrap(), b"previous download");
        assert!(!disk.path().join("archive (1)").exists());
        for job in files.pending_downloads().await.unwrap() {
            assert_eq!(files.discard_download(job.id).await.unwrap(), None);
        }
        assert_eq!(std::fs::read_dir(disk.path()).unwrap().count(), 1);
    }

    #[tokio::test]
    async fn rejected_remote_close_keeps_the_partial_unpublished() {
        timeout(DEADLINE, async {
            let server = TestServer::start(Behavior::RejectClose).await;
            let (_session, files) = start(&server).await;
            let disk = tempfile::tempdir().unwrap();
            assert!(
                files
                    .download("/hello.bin".into(), disk.path().to_owned())
                    .await
                    .is_err()
            );
            assert!(!disk.path().join("hello.bin").exists());
            let jobs = files.pending_downloads().await.unwrap();
            assert_eq!(jobs.len(), 1);
            assert_eq!(jobs[0].completed, 8);
            assert_eq!(files.discard_download(jobs[0].id).await.unwrap(), None);
            assert_eq!(std::fs::read_dir(disk.path()).unwrap().count(), 0);
        })
        .await
        .unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn upload_rejects_local_names_that_windows_servers_can_treat_as_paths() {
        timeout(DEADLINE, async {
            let server = TestServer::start(Behavior::Normal).await;
            let (_session, files) = start(&server).await;
            let temp = tempfile::tempdir().unwrap();
            let source = temp.path().join(r"..\escape");
            std::fs::write(&source, b"data").unwrap();
            assert!(files.upload(source, "/".into()).await.is_err());
            assert_eq!(server.files.lock().unwrap().len(), 2);
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn reconnecting_to_the_same_host_cannot_reactivate_old_file_operations() {
        timeout(DEADLINE, async {
            let server = TestServer::start(Behavior::Normal).await;
            let (first, stale) = start(&server).await;
            drop(first);
            let (_second, current) = start(&server).await;
            let temp = tempfile::tempdir().unwrap();
            let local = temp.path().join("new.bin");
            std::fs::write(&local, b"new").unwrap();
            assert!(stale.upload(local.clone(), "/".into()).await.is_err());
            assert_eq!(current.upload(local, "/".into()).await.unwrap(), 3);
        })
        .await
        .unwrap();
    }
}

#[cfg(test)]
mod operations_tests;
#[cfg(test)]
mod upload_tests;

#[cfg(test)]
mod osc7_tests {
    #[test]
    fn osc7_directory_extracts_only_an_absolute_remote_path() {
        for (uri, path) in [
            (
                "file://server.internal/logs/%E6%97%A5%20%E5%BF%97",
                "/logs/日 志",
            ),
            ("file://[::1]/foo%2520bar%23a", "/foo%20bar#a"),
            ("file:///", "/"),
        ] {
            assert_eq!(super::osc7_directory(uri).as_deref(), Some(path));
        }
        for invalid in [
            "",
            "notes",
            "file:relative",
            "file://server",
            "sftp://other/dir",
            "file://me@other/path",
            "file://other:22/logs",
            "file://other/log?x",
            "file:///log#fragment",
            "file:///bad%GG",
            "file:///bad%FF",
            "file:///bad%00path",
            "file:///bad%1Bpath",
            "file:///var/%2e%2e/etc",
        ] {
            assert_eq!(super::osc7_directory(invalid), None, "{invalid:?}");
        }
    }
}
