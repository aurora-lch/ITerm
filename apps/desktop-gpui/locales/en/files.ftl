files-panel-title = SFTP — { $host }
files-up = Up
files-parent-directory = Parent directory
files-path = Remote directory path
files-name = Name
files-size = Size
files-modified = Last modified
files-permissions = Permissions
files-refresh = Refresh
files-upload = Upload…
files-download = Download
files-picker-upload = Upload
files-kind-folder = Folder
files-kind-file = File
files-kind-other = Other
files-empty = This folder is empty.
files-loading-directory = Loading directory
files-disconnected = SSH session disconnected.
files-refresh-error = { $message } Could not refresh the directory: { $error }
files-load-error = Could not load the directory: { $error }
files-picker-error = File picker failed: { $error }
files-uploading = Uploading { $name }…
files-downloading = Downloading { $name }…
files-uploaded =
    { $count ->
        [one] Uploaded { $name } ({ $count } byte).
       *[other] Uploaded { $name } ({ $count } bytes).
    }
files-downloaded =
    { $count ->
        [one] Downloaded { $name } ({ $count } byte).
       *[other] Downloaded { $name } ({ $count } bytes).
    }
files-upload-error = Uploading { $name } failed: { $error }
files-download-error = Downloading { $name } failed: { $error }
files-sftp-open-error = Could not open SFTP
files-session-ended = The SSH session has ended.
files-resolve-directory-error = Could not resolve the directory
files-invalid-directory = The server returned an invalid directory path.
files-list-directory-error = Could not list the directory
files-utf8-name-required = The selected file needs a UTF-8 filename.
files-backslash-in-name = Upload filenames cannot contain a backslash.
files-already-exists = { $name } already exists in this directory.
files-upload-failed = Upload failed
files-download-failed = Download failed
files-error-without-details = { $action }.
files-error-with-details = { $action }: { $details }
files-invalid-path = Invalid file path.
files-fs-unsafe-name = Drive names are reserved at the root. Choose a different name.
files-fs-folder-inside-itself = Choose a destination outside the selected folder.
files-fs-path-changed = { $path } has changed. Refresh the directory and try again.
files-fs-inspect-failed = Could not check the remote item
files-fs-create-failed = Could not create the folder
files-fs-delete-failed = Could not delete the item
files-fs-rename-failed = Could not rename or move the item
files-fs-copy-failed = Could not copy the file
files-fs-copy-unsupported = Cannot copy { $path }. Only regular files, folders, and symbolic links can be copied.
files-fs-link-failed = Could not copy the symbolic link
files-fs-permissions-failed = Could not set permissions on the remote copy
files-fs-link-order-unknown = The server returned an unexpected symbolic link target.
files-fs-copy-published = The item was copied.
files-fs-cleanup-failed = { $outcome } Could not remove the temporary folder { $path } ({ $error })
files-action-create = New folder
files-action-delete = Delete
files-action-rename = Rename
files-action-copy = Copy
files-action-paste = Paste
files-action-cut = Cut
files-action-name = Name
files-action-cancel = Cancel
files-action-confirm-delete = Delete { $name }?
files-action-delete-detail = This permanently removes the remote entry and any contents.
files-creating = Creating folder { $name }…
files-renaming = Renaming { $name }…
files-deleting = Deleting { $name }…
files-moving = Moving { $name }…
files-copying = Copying { $name }…
files-action-failed = { $action } failed: { $error }
files-copy-ready = Copied { $name }. Paste into the destination directory.
files-cut-ready = Cut { $name }. Paste into the destination directory to move it.
files-menu-create = { files-action-create }…
files-menu-rename = { files-action-rename }…
files-menu-delete = { files-action-delete }…
files-action-create-confirm = Create
files-name-required = Enter a name.
files-invalid-name = Names cannot contain “/”, “\”, or null characters. “.” and “..” are reserved.
files-save-download-error = Could not save the download in { $path }: { $error }
