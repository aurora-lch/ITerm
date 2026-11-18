# ITerm shared SSH and SFTP core

The `core` workspace package exposes the Rust library `iterm_core`. Its `ssh`
module provides one authenticated SSH connection and interactive PTY shell per
`SshSession`, using russh 0.65.2 with the ring crypto backend, RSA support, and
compression. GPUI and future foreign-language adapters can share this backend.
The `sftp` module adds SFTP v3 channels using russh-sftp 3.0.1, reusing the
authenticated SSH transport.

The GPUI app remains a static preview. Local PTYs, terminal emulation/rendering,
desktop file-manager wiring, SSH agents, keyboard-interactive authentication,
certificates, and automatic reconnection are outside this implementation.

## Use from an application

Use an explicit dependency alias to avoid confusion with Rust's built-in `core`:

```toml
[dependencies]
iterm-core = { package = "core", path = "../../crates/core" }
tokio = { version = "1", features = ["macros", "rt-multi-thread", "net", "time"] }
```

The application owns the Tokio runtime; enable both I/O and timers and keep it
alive for the session's lifetime. Run SSH work on that runtime rather than
blocking the UI thread. The core never creates a runtime or renders terminal text.

This example reads connection details from the environment. Obtain the host
fingerprint through a trusted channel before connecting.

```no_run
use std::io::{self, Write};
use iterm_core::ssh::{
    Authentication, HostKeyPolicy, SshConfig, SshSession, TerminalEvent,
    TerminalOptions, TerminalSize,
};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut config = SshConfig::new(
        std::env::var("SSH_HOST")?,
        std::env::var("SSH_USER")?,
        HostKeyPolicy::Sha256Fingerprint(std::env::var("SSH_HOST_SHA256")?),
    );
    config.port = std::env::var("SSH_PORT").unwrap_or_else(|_| "22".into()).parse()?;
    let auth = Authentication::Password(std::env::var("SSH_PASSWORD")?);
    let mut session = SshSession::connect(config, auth, TerminalOptions::default()).await?;

    // A UI can retain this handle while another task reads session events.
    let writer = session.writer();
    let input = tokio::spawn(async move {
        writer.resize(TerminalSize { columns: 120, rows: 40, ..Default::default() }).await?;
        writer.write(b"printf 'Hello, SSH\\n'; exit\n").await
    });

    while let Some(event) = session.next_event().await? {
        match event {
            TerminalEvent::Data(bytes) => io::stdout().write_all(&bytes)?,
            TerminalEvent::ExtendedData { code: 1, data } => io::stderr().write_all(&data)?,
            TerminalEvent::ExitStatus(code) => eprintln!("Remote exit status: {code}"),
            TerminalEvent::ExitSignal { signal, .. } => eprintln!("Remote signal: {signal}"),
            TerminalEvent::Closed => break,
            _ => {}
        }
    }
    input.await??;
    session.disconnect().await?;
    Ok(())
}
```

For private-key authentication, use
`Authentication::PrivateKey { path, passphrase: Option<String> }` with an
OpenSSH/PEM key file. Passwords and passphrases are redacted from `Debug` output.
The API performs one authentication attempt and returns an error on rejection.

## SFTP client and file transfers

Open an SFTP channel on an existing authenticated `SshSession`. It uses the same
credentials, host verification, TCP connection and application-owned Tokio
runtime; it does not request a second PTY or shell. The current SSH connection
API still establishes its original terminal, so this entry point requires a
server that allows that terminal as well as the SFTP subsystem.

```no_run
use iterm_core::{
    sftp::{Overwrite, download_file, upload_file},
    ssh::SshSession,
};

async fn files(ssh: &SshSession) -> Result<(), Box<dyn std::error::Error>> {
    let sftp = ssh.open_sftp().await?;
    let home = sftp.canonicalize(".").await?;
    for entry in sftp.read_dir(home).await? {
        println!("{}", entry.file_name());
    }

    // These paths name individual files, not destination directories.
    let uploaded = upload_file(&sftp, "./archive.tar", "/tmp/archive.tar", Overwrite::Deny).await?;
    let downloaded = download_file(&sftp, "/tmp/archive.tar", "./download.tar", Overwrite::Deny).await?;
    println!("Uploaded {uploaded} bytes; downloaded {downloaded} bytes");

    sftp.close().await?;
    Ok(())
}
```

`SftpSession` manages channel teardown and dereferences to russh-sftp's client;
`SftpError`, `fs`, and `protocol` are re-exported. Callers can use the upstream directory
operations, metadata, rename/remove, and asynchronous remote file handles.
Keep both the SFTP and SSH owners alive while using those handles. `sftp.open(path)`
returns a file implementing Tokio `AsyncRead`/`AsyncWrite`/`AsyncSeek`; writable
opens require the appropriate upstream API, such as `sftp.create(path)`.

- `open_sftp()` defaults to a 15-second total deadline for channel opening,
  subsystem acknowledgement and protocol initialization, and 10 seconds for each
  SFTP request. Use `open_sftp_with_options(SftpOptions { setup_timeout,
  request_timeout_secs })` to override them; neither may be zero. A server's
  subsystem rejection returns `SshError::RequestRejected("sftp")`; handshake
  protocol failures retain the underlying `SshError::Sftp` error.
- Each call creates an independent channel. Closing/dropping an SFTP client, or
  cancelling/timing out its setup, does not disconnect the terminal or another
  SFTP channel. Cleanup is best-effort asynchronous work; keep the runtime alive
  to let it finish. If channel acceptance is delayed, an owned waiter drains
  and closes the late confirmation, or ends when the SSH transport closes.
  Close remote files explicitly before closing their client.
- Cancelling `upload_file`/`download_file`, or a remote OPEN timeout in either
  helper, retires that SFTP channel to release potentially unreturned server file
  handles. Open a fresh SFTP channel to continue; the SSH terminal and other
  SFTP clients remain usable. Other concurrent work on the retired channel ends.
  Direct calls to the upstream filesystem API inherit its cancellation limits:
  if an OPEN/OPENDIR is abandoned, close that SFTP client before continuing.
- Keep the SSH owner alive for every SFTP client and remote file. Dropping or
  disconnecting `SshSession` closes its transport and ends all channels.
- `upload_file` and `download_file` stream with bounded buffers and return byte
  counts, including zero for empty files. Upload validates that its local source
  is a regular file without blocking on Unix FIFOs. Downloads complete their
  first remote read before touching local output. Success requires remote CLOSE acknowledgement; downloads
  also flush local writes. This is not a filesystem durability/fsync guarantee.
- `Overwrite::Deny` uses exclusive creation at the destination. Replacing a file
  requires explicit `Overwrite::Allow` and truncates it. Native local and remote
  server path/symlink semantics apply; callers choose and authorize both paths.
- Cancellation, timeout or an I/O error can leave partial output, including a
  truncated old destination when overwrite was allowed. No rollback, automatic
  retry, recursive transfer, progress queue or resume is implemented here.
  Applications can use the remote file streams for their own progress/cancel
  flow and apply a deadline to the entire transfer. `TransferError` retains the
  local/stream I/O or remote open error as returned by the SDK. Remote OPEN
  errors retain SFTP status codes; russh-sftp 3.0.1 can reduce rejected READ,
  WRITE and CLOSE statuses to a message-only I/O error, including an empty
  message. Those stream status codes cannot be recovered by this wrapper.

Local files use Tokio's normal filesystem access. Browsing local files or
uploading/downloading them does **not** require a local SFTP server.

## Trust and lifecycle

- `HostKeyPolicy::KnownHosts(path)` requires an existing matching OpenSSH
  known_hosts entry. Host and port are both checked, including `[host]:port`
  entries for nonstandard ports and hashed hostnames supported by russh. The core
  never adds a key. Unknown or changed keys fail before authentication. Files
  containing marker entries such as `@revoked` or `@cert-authority` are rejected
  in full: russh's matcher does not enforce those markers. Use a marker-free
  trust file or an independently verified fingerprint instead.
- `HostKeyPolicy::Sha256Fingerprint(value)` requires the exact canonical
  `SHA256:…` public-key fingerprint. MD5 fingerprints and certificates are
  rejected. There is no accept-all policy.
- `connect_timeout` defaults to 15 seconds and bounds DNS, TCP, key exchange,
  authentication, PTY and shell setup together. Both PTY and shell requests
  require success replies. Output arriving before those replies is retained in
  order, subject to a 1 MiB budget including event overhead. Timeout, rejection,
  or cancellation closes the TCP transport. Blocking key-file/decryption work
  already running on Tokio's blocking pool may finish after cancellation.
- `TerminalWriter` clones support concurrent input and resize while the session
  is being read. Writes and EOF are serialized, and writes honor SSH flow control.
  Cancelling a write may leave a prefix sent; do not blindly retry it. Reads are
  cancellation-safe. Apply application-specific timeouts to established-session
  operations as needed; there is no default idle deadline.
- Drop, disconnect, transport loss, and remote terminal-channel close cancel pending and
  queued writer operations, including a write blocked on the remote flow-control
  window. Remote close invalidates writers even if event reading is paused.
- `send_eof()` half-closes input and is idempotent. Read through `Eof`, exit
  status, and exit signal events to `Closed`/`None` so trailing output survives.
  A transport error is returned once and ends the event stream. All payloads
  remain raw bytes, including ANSI sequences, partial UTF-8, NUL and non-UTF-8.
- `disconnect()` consumes the session and waits up to five seconds for local
  SSH shutdown. Dropping a session immediately shuts down its TCP connection,
  including outside an active runtime context, and invalidates writer clones.
  Keep the session alive while using its writer.

## Verification

```sh
cargo fmt --all -- --check
cargo test --locked -p core
cargo clippy --locked -p core --all-targets -- -D warnings
cargo doc --locked -p core --no-deps
```

Tests start a real russh server on an ephemeral loopback port; they do not need
an external SSH server or user credentials. CI runs these checks on Linux and
macOS; the existing desktop workflow also tests the entire workspace on macOS.
