use std::{fs, path::Path, time::Duration};

use super::{FilesBackend, RemoteEntry, server::TestServer, transfer_tests::start};
use tokio::time::timeout;

const DEADLINE: Duration = Duration::from_secs(20);

async fn entry(files: &FilesBackend, parent: &str, name: &str) -> RemoteEntry {
    files
        .list(parent.into())
        .await
        .unwrap()
        .1
        .into_iter()
        .find(|item| item.name == name)
        .unwrap_or_else(|| panic!("missing {name} in {parent}"))
}

fn seed_tree(root: &Path) {
    fs::create_dir_all(root.join("tree/nested")).unwrap();
    fs::create_dir(root.join("tree/empty")).unwrap();
    fs::write(root.join("tree/nested/data.bin"), b"\x00\xff\xfecontents").unwrap();
    fs::write(root.join("tree/top"), b"top").unwrap();
}

fn assert_tree(root: &Path) {
    assert!(root.join("empty").is_dir());
    assert_eq!(fs::read(root.join("top")).unwrap(), b"top");
    assert_eq!(
        fs::read(root.join("nested/data.bin")).unwrap(),
        b"\x00\xff\xfecontents"
    );
}

#[tokio::test]
async fn creates_renames_and_recursively_deletes_remote_folders() {
    timeout(DEADLINE, async {
        let disk = tempfile::tempdir().unwrap();
        let root = disk.path();
        seed_tree(root);
        let server = TestServer::start_filesystem(root).await;
        let (_session, files) = start(&server).await;
        files
            .create_directory("/tree".into(), "工作".into())
            .await
            .unwrap();
        assert!(root.join("tree/工作").is_dir());

        let folder = entry(&files, "/", "tree").await;
        files.rename_entry(folder, "project".into()).await.unwrap();
        assert!(!root.join("tree").exists());
        assert_tree(&root.join("project"));
        let file = entry(&files, "/project", "top").await;
        files.rename_entry(file, "hello.bin".into()).await.unwrap();
        assert_eq!(fs::read(root.join("project/hello.bin")).unwrap(), b"top");
        assert!(!root.join("project/top").exists());

        files
            .delete_entry(entry(&files, "/", "project").await)
            .await
            .unwrap();
        assert!(!root.join("project").exists());
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn pastes_copied_and_cut_trees_and_binary_files() {
    timeout(DEADLINE, async {
        let disk = tempfile::tempdir().unwrap();
        let root = disk.path();
        seed_tree(root);
        for name in ["copies", "moves"] {
            fs::create_dir(root.join(name)).unwrap();
        }
        let server = TestServer::start_filesystem(root).await;
        let (_session, files) = start(&server).await;
        let bytes: Vec<_> = (0..200_003).map(|i| (i % 251) as u8).collect();
        fs::write(root.join("tree/large"), &bytes).unwrap();
        fs::write(root.join("tree/empty.bin"), []).unwrap();
        let tree = entry(&files, "/", "tree").await;
        files
            .paste_entry(tree.clone(), "/copies".into(), false)
            .await
            .unwrap();
        assert_tree(&root.join("tree"));
        assert_tree(&root.join("copies/tree"));
        assert_eq!(fs::read(root.join("copies/tree/large")).unwrap(), bytes);
        assert!(
            fs::read(root.join("copies/tree/empty.bin"))
                .unwrap()
                .is_empty()
        );

        files
            .paste_entry(tree, "/moves".into(), true)
            .await
            .unwrap();
        assert!(!root.join("tree").exists());
        assert_tree(&root.join("moves/tree"));

        let file = entry(&files, "/copies/tree/nested", "data.bin").await;
        files
            .paste_entry(file.clone(), "/copies".into(), false)
            .await
            .unwrap();
        files
            .paste_entry(file, "/moves".into(), true)
            .await
            .unwrap();
        for name in ["copies/data.bin", "moves/data.bin"] {
            assert_eq!(fs::read(root.join(name)).unwrap(), b"\x00\xff\xfecontents");
        }
        assert!(!root.join("copies/tree/nested/data.bin").exists());
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn early_eof_during_copy_keeps_the_destination_unpublished() {
    timeout(DEADLINE, async {
        let disk = tempfile::tempdir().unwrap();
        let root = disk.path();
        fs::create_dir(root.join("tree")).unwrap();
        fs::create_dir(root.join("copies")).unwrap();
        // The test server returns EOF after the first read, which is at most 64 KiB.
        fs::write(root.join("tree/data"), vec![7; 256 * 1024]).unwrap();
        let server =
            TestServer::start_filesystem_with_behavior(root, super::server::Behavior::EarlyReadEof)
                .await;
        let (_session, files) = start(&server).await;
        for (parent, name) in [("/tree", "data"), ("/", "tree")] {
            let source = entry(&files, parent, name).await;
            assert!(
                files
                    .paste_entry(source, "/copies".into(), false)
                    .await
                    .is_err()
            );
            assert_eq!(fs::read_dir(root.join("copies")).unwrap().count(), 0);
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn copies_files_when_the_server_omits_their_size() {
    timeout(DEADLINE, async {
        let disk = tempfile::tempdir().unwrap();
        let root = disk.path();
        fs::create_dir(root.join("copies")).unwrap();
        fs::write(root.join("data"), b"contents").unwrap();
        let server = TestServer::start_filesystem_with_behavior(
            root,
            super::server::Behavior::MissingFileSize,
        )
        .await;
        let (_session, files) = start(&server).await;
        let source = entry(&files, "/", "data").await;
        files
            .paste_entry(source, "/copies".into(), false)
            .await
            .unwrap();
        assert_eq!(fs::read(root.join("copies/data")).unwrap(), b"contents");
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn invalid_names_and_existing_destinations_preserve_existing_entries() {
    timeout(DEADLINE, async {
        let disk = tempfile::tempdir().unwrap();
        let root = disk.path();
        fs::create_dir(root.join("to")).unwrap();
        fs::write(root.join("item"), b"source").unwrap();
        fs::write(root.join("occupied"), b"keep sibling").unwrap();
        fs::write(root.join("to/item"), b"keep").unwrap();
        let server = TestServer::start_filesystem(root).await;
        let (_session, files) = start(&server).await;
        let source = entry(&files, "/", "item").await;
        for name in ["", ".", "..", "to/escape", r"to\escape", "bad\0name"] {
            assert!(
                files
                    .rename_entry(source.clone(), name.into())
                    .await
                    .is_err(),
                "{name:?}"
            );
            assert!(
                files
                    .create_directory("/".into(), name.into())
                    .await
                    .is_err(),
                "{name:?}"
            );
        }
        assert!(
            files
                .rename_entry(source.clone(), "occupied".into())
                .await
                .is_err()
        );
        assert!(
            files
                .create_directory("/".into(), "item".into())
                .await
                .is_err()
        );
        for cut in [false, true] {
            assert!(
                files
                    .paste_entry(source.clone(), "/to".into(), cut)
                    .await
                    .is_err()
            );
        }
        assert_eq!(fs::read(root.join("item")).unwrap(), b"source");
        assert_eq!(fs::read(root.join("to/item")).unwrap(), b"keep");
        assert_eq!(fs::read(root.join("occupied")).unwrap(), b"keep sibling");
        assert_eq!(fs::read_dir(root).unwrap().count(), 3);
        assert_eq!(fs::read_dir(root.join("to")).unwrap().count(), 1);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn pasting_a_folder_into_itself_or_a_descendant_preserves_the_source() {
    timeout(DEADLINE, async {
        let disk = tempfile::tempdir().unwrap();
        let root = disk.path();
        seed_tree(root);
        let server = TestServer::start_filesystem(root).await;
        let (_session, files) = start(&server).await;
        let folder = entry(&files, "/", "tree").await;
        for destination in ["/tree", "/tree/nested"] {
            for cut in [false, true] {
                assert!(
                    files
                        .paste_entry(folder.clone(), destination.into(), cut)
                        .await
                        .is_err()
                );
            }
        }
        assert_tree(&root.join("tree"));
        assert!(!root.join("tree/tree").exists());
        assert!(!root.join("tree/nested/tree").exists());
    })
    .await
    .unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn deleting_a_tree_unlinks_directory_symlinks_without_deleting_the_target() {
    timeout(DEADLINE, async {
        let disk = tempfile::tempdir().unwrap();
        let root = disk.path();
        seed_tree(root);
        fs::create_dir(root.join("outside")).unwrap();
        fs::write(root.join("outside/keep"), b"keep").unwrap();
        std::os::unix::fs::symlink("../outside", root.join("tree/link")).unwrap();

        let server = TestServer::start_filesystem(root).await;
        let (_session, files) = start(&server).await;
        let link = entry(&files, "/tree", "link").await;
        files
            .rename_entry(link, "renamed link".into())
            .await
            .unwrap();
        let renamed = entry(&files, "/tree", "renamed link").await;
        files
            .paste_entry(renamed, "/outside".into(), true)
            .await
            .unwrap();
        assert_eq!(
            fs::read_link(root.join("outside/renamed link")).unwrap(),
            Path::new("../outside")
        );
        std::os::unix::fs::symlink("../outside", root.join("tree/another-link")).unwrap();
        files
            .delete_entry(entry(&files, "/", "tree").await)
            .await
            .unwrap();
        assert!(!root.join("tree").exists());
        assert_eq!(fs::read(root.join("outside/keep")).unwrap(), b"keep");
    })
    .await
    .unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn a_failed_recursive_copy_keeps_the_source_and_allows_retry() {
    timeout(DEADLINE, async {
        let disk = tempfile::tempdir().unwrap();
        let root = disk.path();
        seed_tree(root);
        fs::create_dir(root.join("copies")).unwrap();
        let path = root.join("tree/nested/socket");
        let socket = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let server = TestServer::start_filesystem(root).await;
        let (_session, files) = start(&server).await;
        let tree = entry(&files, "/", "tree").await;

        assert!(
            files
                .paste_entry(tree.clone(), "/copies".into(), false)
                .await
                .is_err()
        );
        assert_tree(&root.join("tree"));
        assert!(std::os::unix::net::UnixStream::connect(&path).is_ok());
        assert_eq!(fs::read_dir(root.join("copies")).unwrap().count(), 0);

        drop(socket);
        fs::remove_file(path).unwrap();
        files
            .paste_entry(tree, "/copies".into(), false)
            .await
            .unwrap();
        assert_tree(&root.join("copies/tree"));
    })
    .await
    .unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn copies_symlinks_with_literal_targets_on_both_sftp_wire_conventions() {
    use super::server::Behavior;
    timeout(DEADLINE, async {
        for behavior in [Behavior::Normal, Behavior::OpenSshSymlinkOrder] {
            let disk = tempfile::tempdir().unwrap();
            let root = disk.path();
            seed_tree(root);
            fs::create_dir(root.join("copies")).unwrap();
            std::os::unix::fs::symlink("../top", root.join("tree/nested/to-top")).unwrap();
            std::os::unix::fs::symlink("missing", root.join("tree/dangling")).unwrap();
            let server = TestServer::start_filesystem_with_behavior(root, behavior).await;
            let (_session, files) = start(&server).await;

            let tree = entry(&files, "/", "tree").await;
            files
                .paste_entry(tree, "/copies".into(), false)
                .await
                .unwrap();
            assert_tree(&root.join("copies/tree"));
            for folder in ["tree", "copies/tree"] {
                let dir = root.join(folder);
                assert_eq!(
                    fs::read_link(dir.join("nested/to-top")).unwrap(),
                    Path::new("../top")
                );
                assert_eq!(
                    fs::read_link(dir.join("dangling")).unwrap(),
                    Path::new("missing")
                );
            }
        }
    })
    .await
    .unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn copying_preserves_private_and_executable_permissions() {
    use std::os::unix::fs::PermissionsExt;
    timeout(DEADLINE, async {
        let disk = tempfile::tempdir().unwrap();
        let root = disk.path();
        fs::create_dir_all(root.join("project/private")).unwrap();
        fs::create_dir(root.join("project/reference")).unwrap();
        fs::create_dir(root.join("copies")).unwrap();
        fs::write(root.join("project/reference/notes"), b"notes").unwrap();
        fs::write(root.join("project/private/key"), b"private").unwrap();
        fs::write(root.join("project/script"), b"#!/bin/sh\n").unwrap();
        let modes = [
            ("project", 0o750),
            ("project/private", 0o700),
            ("project/private/key", 0o600),
            ("project/script", 0o751),
            ("project/reference", 0o550),
        ];
        for (path, mode) in modes {
            fs::set_permissions(root.join(path), fs::Permissions::from_mode(mode)).unwrap();
        }
        let server = TestServer::start_filesystem(root).await;
        let (_session, files) = start(&server).await;
        let project = entry(&files, "/", "project").await;
        let result = files.paste_entry(project, "/copies".into(), false).await;
        // Restore owner write access so the temporary directories can be removed.
        let readonly = root.join("project/reference");
        fs::set_permissions(&readonly, fs::Permissions::from_mode(0o700)).unwrap();
        result.unwrap();
        let copied = root.join("copies/project/reference");
        assert_eq!(fs::read(copied.join("notes")).unwrap(), b"notes");
        for (path, mode) in modes {
            let copied = root.join("copies").join(path);
            assert_eq!(
                copied.symlink_metadata().unwrap().permissions().mode() & 0o777,
                mode,
                "{path}"
            );
        }
        fs::set_permissions(copied, fs::Permissions::from_mode(0o700)).unwrap();
    })
    .await
    .unwrap();
}
