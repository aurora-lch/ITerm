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
files-download = Download…
files-picker-upload = Upload
files-kind-folder = Folder
files-kind-file = File
files-kind-other = Other
files-empty = This folder is empty.
files-loading-directory = Loading directory…
files-disconnected = SSH session disconnected.
files-confirm-close = Cancel the file transfer and close this window?
files-confirm-close-detail = Cancelling can leave a partial file at the destination.
files-keep-transferring = Keep Transferring
files-cancel-transfer-close = Cancel Transfer and Close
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
