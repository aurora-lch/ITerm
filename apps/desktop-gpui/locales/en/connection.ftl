## Connection form

connection-new = New connection
connection-host = Host
connection-port = Port
connection-username = Username
connection-password = Password
connection-use-private-key = Use public key
connection-private-key = Private key file
connection-choose-private-key = Choose file
connection-passphrase = Passphrase (optional)
connection-enter-private-key = Choose a private key file or enter its path.
connection-private-key-encoding = Choose a private key with a UTF-8 file path.
connection-key-picker-error = Could not select the private key file: { $error }
connection-fingerprint = SHA256 fingerprint
connection-host-placeholder = Hostname or IP address
connection-fingerprint-placeholder = SHA256:… (optional)
connection-connect = Connect
connection-connecting = Connecting…
connection-preparing = Preparing…
connection-cancel = Cancel
connection-invalid-host = Enter a valid hostname or IP address.
connection-invalid-port = Port must be a number between 1 and 65535.
connection-enter-username = Enter a username.
connection-enter-password = Enter a password.
connection-no-trust-store = No home directory found. Enter the server's SHA-256 fingerprint.

## Host key verification

connection-verify-host = Verify this server’s host key
connection-server-address = Host: { $host }   Port: { $port }
connection-key-algorithm = Algorithm: { $algorithm }
connection-verify-hint = Check this fingerprint with the server administrator. Accept and save adds the key to ~/.ssh/known_hosts.
connection-known-hosts-hint = Leave blank to verify with ~/.ssh/known_hosts. You will be asked to verify new host keys.
connection-reject = Reject
connection-accept-once = Accept once
connection-accept-save = Accept and save

## Saved connections and credentials

connection-saved-profile = Saved connection
connection-profile-title = { $name } · { $address }
connection-display-name = Display name
connection-name-placeholder = Defaults to user@host:port
connection-save = Save connection
connection-remember-password = Remember password
connection-save-hint = Connect saves the profile before dialing. Remembered passwords go in macOS Keychain.
connection-save-hint-windows = Connect saves the profile before dialing. Remembered passwords go in Windows Credential Manager.
connection-save-key-hint = Connect saves the profile and private key path before dialing. Your passphrase is used for this connection only.
connection-saved-password-hint = Saved if details match
connection-storage-unavailable = Saved connections are unavailable.
connection-password-retry = Could not use saved password. { $error } Enter a password to retry.
connection-password-missing = Saved password unavailable. Enter a password.
connection-no-home = Cannot locate your home directory.
connection-read-error = Could not read saved connections: { $error }
connection-invalid-json = Invalid connections.json at line { $line }, column { $column }.
connection-profile-changed = The saved connection changed. Reopen the connection dialog.
connection-enter-saved-password = Enter a password to remember for this connection.
connection-keychain-rollback = { $error }. Also failed to restore the saved password: { $rollback }
connection-lock-error = Could not lock saved connections: { $error }
connection-expected-directory = expected a directory at ~/.ITerm
connection-save-error = Could not save connections.json: { $error }
connection-invalid-keychain-password = The saved password is not valid UTF-8.
connection-read-keychain = Could not read the saved password: { $error }
connection-write-keychain = Could not update the saved password: { $error }
connection-no-keychain = Password storage is unavailable on this platform.
connection-windows-password-too-long = Windows Credential Manager accepts up to 2,560 UTF-8 bytes per password. Clear Save connection to use this password just once.

## Session errors

error-connection = Connection failed.
error-timeout = Connection timed out.
error-authentication = Authentication failed. Check your credentials.
error-host-key = Host key verification failed.
error-host-key-help = Verify the fingerprint with the server administrator.
session-window-closed = Window closed.
session-lifecycle-overflow = Terminal lifecycle queue exceeded; session closed.
session-input-full = Input could not be queued. The session was closed; reconnect to continue.
session-input-too-large = Input exceeds the 1 MiB limit. The session was closed.

## Saved connection picker

picker-title = Saved connections
picker-search = Search by name, host, or username
picker-no-matches = No matching connections.
picker-loading = Loading saved connections…
picker-reload = Reload connections
