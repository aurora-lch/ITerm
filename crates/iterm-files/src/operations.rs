use iterm_core::sftp::{
    SftpError, SftpSession,
    protocol::{FileAttributes, FileType, OpenFlags, SftpString, StatusCode},
};

use super::{
    FilesBackend, RemoteEntry, child_path, display_remote_path, operation_error, remote_path_bytes,
    remote_path_id, valid_directory,
};
use crate::i18n::{tr, tr_args};

impl FilesBackend {
    pub fn validate_name(directory: &str, name: &str) -> Result<(), String> {
        typed_child_path(directory, name).map(drop)
    }

    pub async fn create_directory(&self, directory: String, name: String) -> Result<(), String> {
        self.while_connected(async {
            let path = typed_child_path(&directory, &name)?;
            let channel = self.open_channel().await?;
            check_directory(&channel, &directory).await?;
            ensure_absent(&channel, &path).await?;
            channel
                .create_dir(remote_path_bytes(&path)?)
                .await
                .map_err(|e| operation_error("files-fs-create-failed", e))
        })
        .await
    }

    /// Returns the path of this folder in the login directory. A new folder is private to the
    /// account; an existing one keeps its permissions and may be a link to another folder.
    pub async fn open_home_folder(&self, name: &str) -> Result<String, String> {
        self.while_connected(async {
            let channel = self.open_channel().await?;
            let home = canonical_directory(&channel, ".").await?;
            let path = typed_child_path(&home, name)?;
            match channel.metadata(remote_path_bytes(&path)?).await {
                Ok(attributes) if attributes.file_type().is_dir() => {
                    return canonical_directory(&channel, &path).await;
                }
                Ok(_) => return Err(already_exists(name)),
                Err(SftpError::Status(status)) if status.status_code == StatusCode::NoSuchFile => {}
                Err(e) => return Err(operation_error("files-fs-inspect-failed", e)),
            }
            channel
                .create_dir(remote_path_bytes(&path)?)
                .await
                .map_err(|e| operation_error("files-fs-create-failed", e))?;
            chmod_directory(&channel, &path, 0o700).await?;
            Ok(path)
        })
        .await
    }

    pub async fn rename_entry(&self, entry: RemoteEntry, name: String) -> Result<(), String> {
        self.while_connected(async {
            let (directory, _) = entry_parts(&entry)?;
            let destination = typed_child_path(directory, &name)?;
            let channel = self.open_channel().await?;
            inspect(&channel, &entry.path, &entry).await?;
            if destination == entry.path {
                return Ok(());
            }
            rename(&channel, &entry.path, &destination).await
        })
        .await
    }

    pub async fn delete_entry(&self, entry: RemoteEntry) -> Result<(), String> {
        self.while_connected(async {
            entry_parts(&entry)?;
            let channel = self.open_channel().await?;
            delete_tree(&channel, &entry).await
        })
        .await
    }

    pub async fn paste_entry(
        &self,
        entry: RemoteEntry,
        directory: String,
        cut: bool,
    ) -> Result<(), String> {
        self.while_connected(async {
            let (_, name) = entry_parts(&entry)?;
            let destination = mutation_path(&directory, name)?;
            let channel = self.open_channel().await?;
            check_directory(&channel, &directory).await?;
            if entry.kind.is_dir() && is_within(&directory, &entry.path) {
                return Err(tr("files-fs-folder-inside-itself"));
            }
            if cut {
                inspect(&channel, &entry.path, &entry).await?;
                rename(&channel, &entry.path, &destination).await
            } else {
                ensure_absent(&channel, &destination).await?;
                stage_copy(&channel, &entry, &directory, &destination).await
            }
        })
        .await
    }
}

fn typed_child_path(directory: &str, name: &str) -> Result<String, String> {
    if name.contains('\0') {
        return Err(tr("files-invalid-name"));
    }
    mutation_path(directory, name)
}

fn is_within(path: &str, directory: &str) -> bool {
    path.strip_prefix(directory)
        .is_some_and(|suffix| suffix.is_empty() || suffix.starts_with('/'))
}

pub(super) fn mutation_path(directory: &str, name: &str) -> Result<String, String> {
    // Some SFTP servers also interpret backslashes as separators. A drive root
    // presented as a child of "/" must never be a recursive mutation target.
    if !valid_directory(directory) || directory.contains('\\') || directory.contains("//") {
        return Err(tr("files-invalid-path"));
    }
    if name.is_empty() {
        return Err(tr("files-name-required"));
    }
    if directory == "/"
        && name.len() == 2
        && name.as_bytes()[0].is_ascii_alphabetic()
        && name.ends_with(':')
    {
        return Err(tr("files-fs-unsafe-name"));
    }
    if name.contains('\\') {
        return Err(tr("files-invalid-name"));
    }
    child_path(directory, name).map_err(|_| tr("files-invalid-name"))
}

fn split_path(path: &str) -> Result<(&str, &str), String> {
    let (directory, name) = path
        .rsplit_once('/')
        .ok_or_else(|| tr("files-invalid-path"))?;
    Ok((if directory.is_empty() { "/" } else { directory }, name))
}

pub(super) fn entry_parts(entry: &RemoteEntry) -> Result<(&str, &str), String> {
    let (directory, name) = split_path(&entry.path)?;
    if display_remote_path(name) != entry.name || mutation_path(directory, name)? != entry.path {
        return Err(tr("files-invalid-path"));
    }
    Ok((directory, name))
}

pub(super) async fn canonical_directory(
    channel: &SftpSession,
    path: &str,
) -> Result<String, String> {
    let directory = channel
        .canonicalize(remote_path_bytes(path)?)
        .await
        .map_err(|e| operation_error("files-resolve-directory-error", e))?;
    let directory = remote_path_id(directory.as_bytes())?;
    if !valid_directory(&directory) {
        return Err(tr("files-invalid-directory"));
    }
    Ok(directory)
}

// Listings already give the window a canonical directory. Recheck it at each
// step so an ancestor replaced with a link between visits cannot redirect the
// remaining work. SFTP v3 has path-based requests, not openat-style operations.
pub(super) async fn check_directory(channel: &SftpSession, path: &str) -> Result<(), String> {
    check_resolved_directory(path, channel.canonicalize(remote_path_bytes(path)?).await)
}

pub(super) fn check_resolved_directory(
    path: &str,
    resolved: Result<SftpString, SftpError>,
) -> Result<(), String> {
    let actual = resolved.map_err(|e| operation_error("files-resolve-directory-error", e))?;
    let actual = remote_path_id(actual.as_bytes())?;
    if !valid_directory(&actual) || actual.trim_end_matches('/') != path.trim_end_matches('/') {
        return Err(tr_args(
            "files-fs-path-changed",
            &[("path", &display_remote_path(path))],
        ));
    }
    Ok(())
}

pub(super) async fn inspect(
    channel: &SftpSession,
    path: &str,
    selected: &RemoteEntry,
) -> Result<FileAttributes, String> {
    check_directory(channel, split_path(path)?.0).await?;
    let attributes = channel
        .symlink_metadata(remote_path_bytes(path)?)
        .await
        .map_err(|e| operation_error("files-fs-inspect-failed", e))?;
    // READDIR and LSTAT may each omit optional attributes. Only compare the
    // selected row with its own path, never with a descendant in a tree walk.
    if path == selected.path
        && (attributes.file_type() != selected.kind
            || selected
                .size
                .zip(attributes.size)
                .is_some_and(|(old, new)| old != new)
            || selected
                .modified
                .zip(attributes.mtime)
                .is_some_and(|(old, new)| old != new))
    {
        return Err(tr_args(
            "files-fs-path-changed",
            &[("path", &display_remote_path(path))],
        ));
    }
    Ok(attributes)
}

fn already_exists(name: &str) -> String {
    tr_args(
        "files-already-exists",
        &[("name", &display_remote_path(name))],
    )
}

async fn ensure_absent(channel: &SftpSession, path: &str) -> Result<(), String> {
    match channel.symlink_metadata(remote_path_bytes(path)?).await {
        Ok(_) => Err(already_exists(split_path(path)?.1)),
        Err(SftpError::Status(status)) if status.status_code == StatusCode::NoSuchFile => Ok(()),
        Err(e) => Err(operation_error("files-fs-inspect-failed", e)),
    }
}

async fn rename(channel: &SftpSession, source: &str, destination: &str) -> Result<(), String> {
    ensure_absent(channel, destination).await?;
    // SSH_FXP_RENAME in v3 refuses existing destinations. In particular, do
    // not fall back to removing the destination or copying then deleting.
    channel
        .rename(remote_path_bytes(source)?, remote_path_bytes(destination)?)
        .await
        .map_err(|e| operation_error("files-fs-rename-failed", e))
}

async fn children(channel: &SftpSession, directory: &str) -> Result<Vec<(String, String)>, String> {
    check_directory(channel, directory).await?;
    channel
        .read_dir(remote_path_bytes(directory)?)
        .await
        .map_err(|e| operation_error("files-list-directory-error", e))?
        .map(|child| {
            let name = remote_path_id(child.file_name().as_bytes())?;
            let path = mutation_path(directory, &name)?;
            Ok((name, path))
        })
        .collect()
}

async fn delete_tree(channel: &SftpSession, entry: &RemoteEntry) -> Result<(), String> {
    enum Step {
        Visit(String),
        RemoveEmptyDirectory(String),
    }
    let mut pending = vec![Step::Visit(entry.path.clone())];
    while let Some(step) = pending.pop() {
        match step {
            Step::Visit(path) => {
                if inspect(channel, &path, entry).await?.file_type().is_dir() {
                    let children = children(channel, &path).await?;
                    pending.push(Step::RemoveEmptyDirectory(path));
                    pending.extend(children.into_iter().map(|(_, path)| Step::Visit(path)));
                } else {
                    // REMOVE unlinks a symlink itself, including a dangling one.
                    channel
                        .remove_file(remote_path_bytes(&path)?)
                        .await
                        .map_err(|e| operation_error("files-fs-delete-failed", e))?;
                }
            }
            Step::RemoveEmptyDirectory(path) => {
                check_directory(channel, &path).await?;
                channel
                    .remove_dir(remote_path_bytes(&path)?)
                    .await
                    .map_err(|e| operation_error("files-fs-delete-failed", e))?;
            }
        }
    }
    Ok(())
}

// SFTP v3 servers use two wire conventions for SYMLINK. OpenSSH accepts the
// target first while the v3 draft puts the link first. Determine the order
// inside the exclusive staging directory before ever sending a real target.
#[derive(Clone, Copy)]
enum LinkOrder {
    LinkFirst,
    TargetFirst,
}

enum Created {
    File(String),
    Directory {
        path: String,
        permissions: u32,
        finalized: bool,
    },
}

fn permissions(mode: u32) -> FileAttributes {
    FileAttributes {
        permissions: Some(mode),
        ..FileAttributes::empty()
    }
}

async fn chmod_directory(channel: &SftpSession, path: &str, mode: u32) -> Result<(), String> {
    check_directory(channel, path).await?;
    channel
        .set_metadata(remote_path_bytes(path)?, permissions(mode))
        .await
        .map_err(|e| operation_error("files-fs-permissions-failed", e))
}

struct StagedCopy<'a> {
    channel: &'a SftpSession,
    directory: String,
    // Only remove paths we created. An unexpected item in staging must not be
    // recursively deleted if another client put it there during this copy.
    created: Vec<Created>,
    link_order: Option<LinkOrder>,
}

async fn stage_copy(
    channel: &SftpSession,
    entry: &RemoteEntry,
    directory: &str,
    destination: &str,
) -> Result<(), String> {
    let temporary_name = format!(".iterm-copy-{}", uuid::Uuid::new_v4());
    let temporary = mutation_path(directory, &temporary_name)?;
    channel
        .create_dir(remote_path_bytes(&temporary)?)
        .await
        .map_err(|e| operation_error("files-fs-create-failed", e))?;
    let mut stage = StagedCopy {
        channel,
        directory: temporary,
        created: Vec::new(),
        link_order: None,
    };
    let payload = mutation_path(&stage.directory, "payload")?;
    let result = async {
        chmod_directory(channel, &stage.directory, 0o700).await?;
        stage.copy_tree(entry, &temporary_name, &payload).await?;
        stage.finalize_directories().await?;
        check_directory(channel, &stage.directory).await?;
        check_directory(channel, directory).await?;
        rename(channel, &payload, destination).await?;
        stage.created.clear(); // All payload paths now belong to the published copy.
        Ok(())
    }
    .await;
    if let Err(cleanup) = stage.clean_up().await {
        let outcome = result
            .err()
            .unwrap_or_else(|| tr("files-fs-copy-published"));
        return Err(tr_args(
            "files-fs-cleanup-failed",
            &[
                ("outcome", &outcome),
                ("path", &display_remote_path(&stage.directory)),
                ("error", &cleanup),
            ],
        ));
    }
    result
}

impl StagedCopy<'_> {
    async fn copy_tree(
        &mut self,
        entry: &RemoteEntry,
        temporary_name: &str,
        payload: &str,
    ) -> Result<(), String> {
        let channel = self.channel;
        let mut pending = vec![(entry.path.clone(), payload.to_owned())];
        while let Some((source, destination)) = pending.pop() {
            let attributes = inspect(channel, &source, entry).await?;
            // Never reproduce setuid, setgid, or sticky bits on a new item.
            let mode = attributes.permissions.unwrap_or_default() & 0o777;
            check_directory(channel, split_path(&destination)?.0).await?;
            match attributes.file_type() {
                FileType::File => {
                    self.copy_file(&source, &destination, mode, attributes.size)
                        .await?;
                }
                FileType::Symlink => self.copy_link(&source, &destination).await?,
                FileType::Dir => {
                    let children = children(channel, &source).await?;
                    channel
                        .create_dir(remote_path_bytes(&destination)?)
                        .await
                        .map_err(|e| operation_error("files-fs-create-failed", e))?;
                    self.created.push(Created::Directory {
                        path: destination.clone(),
                        permissions: mode,
                        finalized: false,
                    });
                    chmod_directory(channel, &destination, 0o700).await?;
                    for (name, path) in children {
                        // A case-insensitive alias or mount can give the destination
                        // another canonical spelling. Never descend into our own stage.
                        if name == temporary_name {
                            return Err(tr("files-fs-folder-inside-itself"));
                        }
                        pending.push((path, mutation_path(&destination, &name)?));
                    }
                }
                FileType::Other => {
                    return Err(tr_args(
                        "files-fs-copy-unsupported",
                        &[("path", &display_remote_path(&source))],
                    ));
                }
            }
        }
        Ok(())
    }

    async fn copy_file(
        &mut self,
        source: &str,
        destination: &str,
        mode: u32,
        expected_size: Option<u64>,
    ) -> Result<(), String> {
        let mut input = self
            .channel
            .open(remote_path_bytes(source)?)
            .await
            .map_err(|e| operation_error("files-fs-copy-failed", e))?;
        let mut output = self
            .channel
            .open_with_flags_and_attributes(
                remote_path_bytes(destination)?,
                OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::EXCLUDE,
                permissions(mode),
            )
            .await
            .map_err(|e| operation_error("files-fs-copy-failed", e))?;
        self.created.push(Created::File(destination.to_owned()));
        let copied = async {
            let bytes = tokio::io::copy(&mut input, &mut output)
                .await
                .map_err(|e| operation_error("files-fs-copy-failed", e))?;
            if expected_size.is_some_and(|size| bytes != size) {
                return Err(tr_args(
                    "files-fs-path-changed",
                    &[("path", &display_remote_path(source))],
                ));
            }
            // OPEN applies the server's umask. Restore exact rwx bits on the
            // exclusive handle after writing, before publishing the copy.
            output
                .set_metadata(permissions(mode))
                .await
                .map_err(|e| operation_error("files-fs-permissions-failed", e))
        }
        .await;
        let output_closed = output.close().await;
        let input_closed = input.close().await;
        copied?;
        output_closed
            .and(input_closed)
            .map_err(|e| operation_error("files-fs-copy-failed", e))
    }

    async fn copy_link(&mut self, source: &str, destination: &str) -> Result<(), String> {
        let channel = self.channel;
        let target = channel
            .read_link(remote_path_bytes(source)?)
            .await
            .map_err(|e| operation_error("files-fs-link-failed", e))?;
        let order = match self.link_order {
            Some(order) => order,
            None => {
                let order = self.detect_link_order().await?;
                self.link_order = Some(order);
                order
            }
        };
        let destination_bytes = remote_path_bytes(destination)?;
        let (first, second) = match order {
            LinkOrder::LinkFirst => (&destination_bytes, &target),
            LinkOrder::TargetFirst => (&target, &destination_bytes),
        };
        channel
            .symlink(first, second)
            .await
            .map_err(|e| operation_error("files-fs-link-failed", e))?;
        self.created.push(Created::File(destination.to_owned()));
        Ok(())
    }

    async fn detect_link_order(&mut self) -> Result<LinkOrder, String> {
        let first = mutation_path(&self.directory, "probe-a")?;
        let second = mutation_path(&self.directory, "probe-b")?;
        let channel = self.channel;
        check_directory(channel, &self.directory).await?;
        channel
            .symlink(remote_path_bytes(&first)?, remote_path_bytes(&second)?)
            .await
            .map_err(|e| operation_error("files-fs-link-failed", e))?;
        let (order, link, expected_target) =
            match channel.symlink_metadata(remote_path_bytes(&first)?).await {
                Ok(metadata) if metadata.file_type().is_symlink() => {
                    (LinkOrder::LinkFirst, first, second)
                }
                Err(SftpError::Status(status)) if status.status_code == StatusCode::NoSuchFile => {
                    let metadata = channel
                        .symlink_metadata(remote_path_bytes(&second)?)
                        .await
                        .map_err(|e| operation_error("files-fs-link-failed", e))?;
                    if !metadata.file_type().is_symlink() {
                        return Err(tr("files-fs-link-order-unknown"));
                    }
                    (LinkOrder::TargetFirst, second, first)
                }
                Err(e) => return Err(operation_error("files-fs-link-failed", e)),
                Ok(_) => return Err(tr("files-fs-link-order-unknown")),
            };
        self.created.push(Created::File(link.clone()));
        let target = channel
            .read_link(remote_path_bytes(&link)?)
            .await
            .map_err(|e| operation_error("files-fs-link-failed", e))?;
        if target != remote_path_bytes(&expected_target)? {
            return Err(tr("files-fs-link-order-unknown"));
        }
        channel
            .remove_file(remote_path_bytes(&link)?)
            .await
            .map_err(|e| operation_error("files-fs-delete-failed", e))?;
        self.created.pop();
        Ok(order)
    }

    async fn finalize_directories(&mut self) -> Result<(), String> {
        // Applying a parent's readonly/search permissions earlier can prevent
        // both subsequent children and their metadata being copied.
        for item in self.created.iter_mut().rev() {
            if let Created::Directory {
                path,
                permissions,
                finalized,
            } = item
            {
                *finalized = true;
                chmod_directory(self.channel, path, *permissions).await?;
            }
        }
        Ok(())
    }

    async fn clean_up(&mut self) -> Result<(), String> {
        let channel = self.channel;
        // An eventual rename collision can occur after modes were finalized.
        // Restore traversal in creation order, starting at the payload root.
        for item in &self.created {
            if let Created::Directory {
                path,
                finalized: true,
                ..
            } = item
            {
                chmod_directory(channel, path, 0o700).await?;
            }
        }
        while let Some(created) = self.created.pop() {
            let path = match &created {
                Created::File(path) | Created::Directory { path, .. } => path,
            };
            check_directory(channel, split_path(path)?.0).await?;
            match created {
                Created::File(path) => channel.remove_file(remote_path_bytes(&path)?).await,
                Created::Directory { path, .. } => {
                    channel.remove_dir(remote_path_bytes(&path)?).await
                }
            }
            .map_err(|e| operation_error("files-fs-delete-failed", e))?;
        }
        check_directory(channel, &self.directory).await?;
        channel
            .remove_dir(remote_path_bytes(&self.directory)?)
            .await
            .map_err(|e| operation_error("files-fs-delete-failed", e))
    }
}
