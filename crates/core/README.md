# ITerm shared terminal core

The `core` workspace package exposes the Rust library `iterm_core`. Its `ssh`
module provides one authenticated SSH connection and interactive PTY shell per
`SshSession`, using russh 0.65.2 with the ring crypto backend, RSA support, and
compression. GPUI and future foreign-language adapters can share this backend.

The GPUI app remains a static preview. Local PTYs, terminal emulation/rendering,
SFTP, SSH agents, keyboard-interactive authentication, certificates, and automatic
reconnection are outside this implementation.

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
- Drop, disconnect, transport loss, and remote channel close cancel pending and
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
