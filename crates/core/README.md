# ITerm shared SSH and SFTP core

The `core` workspace package exposes the Rust library `iterm_core`. Its `ssh`
module separates an authenticated `SshConnection` from independently owned
`TerminalSession` PTY/shell channels, using russh 0.66.2 with the ring crypto
backend, RSA support, and compression. Frontends share this backend.
The `sftp` module adds SFTP v3 channels using russh-sftp 4.0.0, reusing the
authenticated SSH transport. The `session` module manages connection reuse,
terminal registration and background transfers.

This implementation changes no frontend. Local PTYs, terminal emulation/rendering,
desktop file-manager wiring, certificates, configuration-file parsing, jump hosts,
forwarding, and automatic reconnection remain outside this implementation.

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
use iterm_core::session::SessionManager;
use iterm_core::ssh::{
    Authentication, HostKeyPolicy, SshConfig, TerminalEvent,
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
    let manager = SessionManager::new();
    let connection = manager.connect(config, auth).await?;
    let mut terminal = manager.open_terminal(connection.id(), TerminalOptions::default()).await?;

    // A UI can retain this handle while another task reads session events.
    let writer = terminal.writer();
    let input = tokio::spawn(async move {
        writer.resize(TerminalSize { columns: 120, rows: 40, ..Default::default() }).await?;
        writer.write(b"printf 'Hello, SSH\\n'; exit\n").await
    });

    while let Some(event) = terminal.next_event().await? {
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
    manager.shutdown().await;
    Ok(())
}
```

For private-key authentication, use
`Authentication::PrivateKey { path, passphrase: Option<String> }` with an
OpenSSH/PEM key file. Passwords and passphrases are redacted from `Debug` output.
Each single method performs one authentication attempt. An explicitly ordered
`Authentication::Methods` list supports fallback or multiple required factors on
the same transport, following the server's remaining-method/partial-success replies.

## First-use trust, keepalive and interactive authentication

`HostKeyPolicy::KnownHosts` and `Sha256Fingerprint` remain strict. For first-use
confirmation, choose `ConfirmUnknown(known_hosts_path)` and provide an
`Arc<dyn ConnectionHandler>`. Its `confirm_host_key` receives host, port, key
algorithm and SHA-256 fingerprint and returns `Reject`, `AcceptOnce` or
`AcceptAndStore`. A matching stored key proceeds without prompting. Changed or
revoked keys, certificates and unreadable entries for this host are rejected
without asking or sending credentials. `HostKeyRejected.reason` distinguishes
these cases.

`AcceptOnce` leaves the trust file untouched. `AcceptAndStore` rechecks it after
confirmation and persists the actual handshake key before authentication. Core
serializes its own file check/append operations and preserves existing entries;
this does not lock out external programs editing that file. Each inspection
evaluates keys and marker rules from one file snapshot. A host
with stored keys but no matching presented key is Changed even when the algorithm
differs. Spaces/tabs, OpenSSH hashed hostnames, `*`/`?` wildcards and `!`
negations follow OpenSSH: a matching negation excludes its line. A matching
`@revoked` entry rejects that key (`Revoked`). `@cert-authority` entries (host
certificates are refused anyway), unknown markers and malformed lines are
skipped, so lines for other hosts never block a connection. A line that matches
this host but whose key cannot be parsed fails closed (`UnsupportedKnownHosts`)
instead of becoming first use. File I/O runs on
Tokio's blocking pool and explicitly reports write/flush errors. Cancellation
closes TCP and drops pending interaction, although an already-started blocking
file operation may finish afterward. There is no automatic acceptance or key
replacement. Without a handler, unknown-host confirmation returns
`InteractionRequired`.

SSH-level keepalive is enabled by default (`KeepaliveConfig::default()`: a probe
after 15 seconds of silence, failure after 3 unanswered probes), so half-open TCP
connections left by sleep, network changes or NAT expiry are detected. Override it
with `config.keepalive = Some(KeepaliveConfig { interval, max_missed })`; both
values must be nonzero. Set `None` to disable it. These settings drive russh's keepalive/no-response detection and participate in
connection reuse identity. Incoming traffic counts as liveness. Failure uses the
existing connection/channel failure path and never reconnects or restores a shell.
Once authentication completes, a continuously blocked TCP write is also bounded by
`interval * (max_missed + 1)` so socket backpressure cannot suspend keepalive
failure detection indefinitely. Settings must represent this duration without
overflow. This established-write bound does not shorten authentication interaction.

Additional authentication methods:

- `Agent { socket, fingerprint }` uses a Unix SSH-agent socket; `None` resolves
  `SSH_AUTH_SOCK`. An optional SHA-256 fingerprint selects a plain public key;
  otherwise eligible identities are tried until success, partial success or the
  server no longer permits public-key authentication. Private keys stay in the
  agent. Core attempts OpenSSH session binding for destination-constrained keys;
  agents rejecting that optional extension may still serve unrestricted keys.
  Agent certificates and forwarding are deferred. Non-Unix platforms return
  `UnsupportedPlatform` for agent authentication.
- `KeyboardInteractive { identity }` uses a nonempty, nonsecret credential-profile
  label for reuse. `answer_authentication` receives the server's name,
  instructions and ordered prompts with echo flags. Return `Some(answers)` with
  exactly one answer per prompt, including an empty vector for zero prompts.
  Return `None` to cancel. No handler returns `InteractionRequired`.
- `Methods(vec![...])` is an explicit, nonempty, nonnested list of at most 16
  methods. Full success stops the list; rejection/partial success can proceed to
  the next server-permitted method on the same connection. Transport, key-file
  and agent errors remain errors rather than silently falling back.
- `Interactive(Box::new(first))` signs in with a password, key or agent and passes
  anything else the server asks for, such as a one-time code, to
  `answer_authentication`. A password also answers the server's own password prompt.
  As in OpenSSH, keyboard-interactive goes before the password method, because servers
  that need a code reject a password sent alone. A key that is not accepted ends the
  attempt without asking for anything.

Interactive authentication is bounded to 64 rounds across the entire method list,
64 prompts and 64 KiB of
server text per round. The existing total `connect_timeout` includes time spent
waiting for confirmation/answers; raise it when human interaction needs longer.
`authentication_answered` tells the handler that answers are on their way, after which a
server may wait minutes for an approval on a phone.
Core never caches or logs answers. Passwords/passphrases remain redacted from
Debug and retained only as digests in reuse keys.

The handler returns `InteractionFuture`, a boxed Send future. This keeps the
trait object-safe and lets a Rust app or future FFI host implement a channel-based
question/answer bridge without making core depend on UI types. A pending handler
is cancelled on setup timeout, caller cancellation or manager shutdown.

```no_run
use std::{path::PathBuf, sync::Arc, time::Duration};
use iterm_core::{
    session::{ConnectOptions, SessionError, SessionManager},
    ssh::{Authentication, ConnectionHandler, HostKeyPolicy, KeepaliveConfig,
          SshConfig, SshConnection},
};

async fn connect(
    manager: &SessionManager,
    mut config: SshConfig,
    known_hosts: PathBuf,
    handler: Arc<dyn ConnectionHandler>,
) -> Result<SshConnection, SessionError> {
    config.host_key = HostKeyPolicy::ConfirmUnknown(known_hosts);
    config.connect_timeout = Duration::from_secs(120);
    config.keepalive = Some(KeepaliveConfig {
        interval: Duration::from_secs(30), max_missed: 3,
    });
    let auth = Authentication::Methods(vec![
        Authentication::Agent { socket: None, fingerprint: None },
        Authentication::KeyboardInteractive { identity: "work-account".into() },
    ]);
    manager.connect_with_options(config, auth, ConnectOptions {
        handler: Some(handler), ..Default::default()
    }).await
}
```

The application implements the handler and supplies an available agent socket.
`SshConnection::connect_with_handler` provides the same interaction without a
manager. `ConnectOptions::reuse` retains the explicit independent-connection
choice. Handlers are transient: reusing a live connection does not prompt or
authenticate again. Agent identity uses normalized socket/selector; keyboard
identity uses the supplied profile label; method order is significant. Live
connections do not recheck changed agent contents or key/trust files. Disconnect
or request an independent connection to apply those changes. Existing constructors
remain available; code using a full SshConfig struct literal must supply the new
`keepalive` field (normally `Some(KeepaliveConfig::default())`).

## Session ownership and connection reuse

Keep one application-scoped `SessionManager` alive. It uses standard Rust maps,
weak references and Tokio synchronization; no UI state-management library is
required. Typed `ConnectionId`, `TerminalId` and `TransferId` identify resources.

- `connect(config, auth)` reuses a live connection with identical configuration
  and authentication identity, including username, trust policy and credentials.
  Concurrent requests for that identity serialize setup and share a successful
  connection. Before reuse, the transport must answer an SSH ping within
  `min(connect_timeout, 5s)`; otherwise a fresh connection replaces it in the
  reuse slot and the stale one is left to its keepalive.
  `connect_with_reuse(..., ConnectionReuse::Independent)` explicitly
  creates another transport. Terminal size/type are per channel.
- Reuse is based on exact configured values, not DNS aliases. File paths are
  made absolute. Private-key identity uses the configured key path and passphrase;
  changing a key/trust file does not re-authenticate an already live connection.
  Choose an independent connection or disconnect first to apply file changes.
  Agent socket/selectors, keyboard profile labels and method ordering also bound
  reuse. Cache keys retain SHA-256 credential digests, never plaintext credentials, and
  are not exposed through Debug. Credentials are not persisted by the manager.
- `SshConnection` clones, active terminals, SFTP channels and transfer tasks each
  retain a connection lease. The manager's connection/channel maps are weak:
  after the final backend user releases its lease, TCP closes. There is no idle
  pool. A retained `SshConnection` intentionally keeps its transport alive.
- Each `TerminalSession` owns one independent channel, PTY and shell. Closing or
  dropping it invalidates its writers and releases its lease; sibling terminals
  and SFTP work continue. Retained writer clones do not keep closed channels alive.
  Dropping a UI view alone need not close a terminal: its owner can retain the
  `TerminalSession` in a reader task. `close_terminal(id)` explicitly closes it.
  Set `TerminalOptions::command` to run a command in the PTY in place of the login
  shell. The server hands it to the user's shell to parse, so quote it accordingly.
- A per-terminal reader task drains the SSH channel independently of event
  consumers, preserving ordered events in a 1 MiB buffer including event overhead.
  If a consumer falls behind that limit, core reports `TerminalOutputLimit`,
  fails/closes only that terminal and preserves the already buffered prefix.
  Sibling terminal and SFTP channels continue; memory never grows without bound.
- `connection`, `writer`, `connections`, `terminals` and `transfers` provide core
  lookup/snapshots without UI types. Lists contain registered live resources;
  terminal and transfer lists contain only active entries. Connection, terminal
  and transfer handles expose `state` and `subscribe` watch receivers, independent
  of terminal event reading. Watches retain the latest state, not every transition.
- `disconnect(connection_id)` closes every channel on that transport. Connection
  loss reports failure and never reconnects, replays commands or retries files.
  A later explicit `connect` may create a new connection.
- `shutdown().await` rejects new work, cancels pending connection setup and
  background transfers, closes all managed transports and waits for their workers
  to finish. It can close a pending setup even when its caller stops polling.
  The last manager
  drop also requests cancellation and synchronously closes TCP, even if external
  connection handles remain. Keep the runtime alive for asynchronous cleanup.
  Sessions live only inside this application process; there is no daemon.

The low-level `SshConnection` API can also be used without a manager. The existing
`SshSession` API remains a legacy combined transport/terminal owner: **dropping or
disconnecting it ends the entire connection, including its SFTP channels**.

## Background transfers

Call `SessionManager::start_upload` once per selected file from the host Tokio
runtime. Each call immediately returns a handle. A connection runs up to two
managed uploads at a time. Further uploads report `Queued` and start in
submission order as slots become available. Views sharing a connection share
its queue. Each running upload opens its own SFTP channel. Cancelling a queued
upload leaves both file paths untouched.

Clients that journal partial files or publish through a temporary remote path
can submit their worker with `manager.upload_scheduler(connection.id()).start(...)`.
It uses the same upload slots and returns the same transfer handle as `start_upload`.

`start_download` opens an independent SFTP channel immediately. Each running
task reports `Running`, followed by `Completed { bytes }`, `Failed { error }` or
`Cancelled`. The failure preserves the setup or transfer error for inspection.

```no_run
use iterm_core::{
    session::{SessionManager, TransferState},
    sftp::Overwrite,
    ssh::{Authentication, SshConfig, TerminalOptions},
};

async fn upload(config: SshConfig, auth: Authentication) -> Result<(), Box<dyn std::error::Error>> {
    let manager = SessionManager::new();
    let connection = manager.connect(config, auth).await?;
    let terminal = manager.open_terminal(connection.id(), TerminalOptions::default()).await?;
    let transfer = manager.start_upload(
        connection.id(), "./archive.tar", "/tmp/archive.tar", Overwrite::Deny,
    )?;
    drop(terminal);
    drop(connection); // The transfer still retains the transport.
    match transfer.wait().await {
        TransferState::Completed { bytes } => println!("Uploaded {bytes} bytes"),
        state => eprintln!("Transfer ended: {state:?}"),
    }
    manager.shutdown().await;
    Ok(())
}
```

Dropping a transfer handle does not cancel its task. Retrieve queued and running handles with
`transfers()`; completed entries leave the registry, while retained handles keep
their final state. Call `cancel()` to request cancellation and `wait().await` to
observe resource cleanup. Completion can race a cancellation request. Cancellation
can leave partial files and retires only the task's SFTP channel. No automatic
retry, destination deletion, resume, persistent queue or byte-progress reporting
is implemented. Tokio filesystem work already running on the blocking pool can
finish after cancellation; there is no rollback or fsync guarantee.

## SFTP client and file transfers

Open an SFTP channel on an authenticated `SshConnection`. It uses the same
credentials, host verification, TCP connection and application-owned Tokio
runtime and requires no terminal, PTY or shell. `SessionManager::open_sftp(id)`
and the legacy `SshSession::open_sftp()` are also available.

```no_run
use iterm_core::{
    sftp::{Overwrite, download_file, upload_file},
    ssh::SshConnection,
};

async fn files(ssh: &SshConnection) -> Result<(), Box<dyn std::error::Error>> {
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
Keep the SFTP owner alive while using those handles. `sftp.open(path)`
returns a file implementing Tokio `AsyncRead`/`AsyncWrite`/`AsyncSeek`; writable
opens require the appropriate upstream API, such as `sftp.create(path)`.

- `open_sftp()` defaults to a 15-second total deadline for channel opening,
  subsystem acknowledgement and protocol initialization, and 10 seconds for each
  SFTP request. Use `open_sftp_with_options(SftpOptions { setup_timeout,
  request_timeout_secs, max_concurrent_reads })` to override them; none may be zero.
  The upstream client starts each request timer when the request is sent. The
  transfer helpers (`upload_file`, `download_file`, `download_to_file*`,
  `download_resumable`) instead fail when the channel receives nothing for
  `request_timeout_secs`, so a slow link is not failed by read-ahead queueing.
  While a helper streams, its requests and any other requests on the same
  session use the extended backstop `request_timeout_secs * (window + 1)`,
  which also bounds a single lost reply amid other traffic. Direct reads through the
  upstream file API keep send-time deadlines. A server's
  subsystem rejection returns `SshError::RequestRejected("sftp")`; handshake
  protocol failures retain the underlying `SshError::Sftp` error.
- A connection keeps at most `CHANNELS_PER_CONNECTION` (10, OpenSSH's default
  `MaxSessions`) terminal and SFTP channels open. A terminal beyond it fails at
  once with `SshError::ChannelLimit`; an SFTP or upload channel waits in FIFO
  order for a free slot before its setup deadline starts. A slot is released when
  its terminal is retired or its SFTP channel's bridge ends.
  `SshConnection::available_channels()` reports the remaining room, and
  `SessionManager` reuses a connection only while it has at least two free.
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
- An active SFTP session retains its own connection lease; closing/dropping it,
  helper cancellation or transport loss releases that lease. Legacy `SshSession`
  still closes the transport and every SFTP channel when dropped/disconnected.
- `upload_file` and `download_file` stream with bounded buffers and return byte
  counts, including zero for empty files. Upload validates that its local source
  is a regular file without blocking on Unix FIFOs. Downloads complete their
  first remote read before touching local output. Success requires remote CLOSE acknowledgement; downloads
  also flush local writes. This is not a filesystem durability/fsync guarantee.
- `Overwrite::Deny` uses exclusive creation at the destination. Replacing a file
  requires explicit `Overwrite::Allow` and truncates it. Native local and remote
  server path/symlink semantics apply; callers choose and authorize both paths.
- With the single-attempt helpers, cancellation, timeout or an I/O error can leave partial output, including a
  truncated old destination when overwrite was allowed. No rollback, automatic
  retry or resume is performed by those helpers.
  Applications can use the remote file streams for their own progress/cancel
  flow and apply a deadline to the entire transfer. `TransferError` retains the
  local/stream I/O or remote open error as returned by the SDK. Remote OPEN
  errors retain SFTP status codes; russh-sftp 4.0.0 can reduce rejected READ,
  WRITE and CLOSE statuses to a message-only I/O error, including an empty
  message. Those stream status codes cannot be recovered by this wrapper.

For a resumable upload, open an `UploadSession` on the authenticated connection
and call its `upload_resumable` method with a task-owned partial and the final
path. This uses one SFTP channel. The convenience function that takes an
existing filesystem `SftpSession` opens a separate upload channel on that
connection for the lifetime of the operation. The caller owns task persistence,
local file identity and reconnection.

Progress advances as each consecutive WRITE receives a successful server reply.
`upload_resumable` takes an `UploadLayout`, which fixes the WRITE size and the
number of writes in flight after the first acknowledged block.
`UploadLayout::V2` (the current layout) sends 32 KiB writes, up to 32 at a time
(1 MiB in flight). `UploadLayout::V1` sends 8 KiB writes, up to 16 at a time
(128 KiB in flight). Persist the layout with the partial: recovery of a partial
needs the layout that wrote it, and a partial written by an earlier version
uses `V1`. A mismatched layout makes recovery fail verification instead of
adopting a hole.
If the server advertises `fsync@openssh.com`, the client syncs once after the
last acknowledgement. Publication requires successful CLOSE and RENAME.
To save round trips, the destination check goes out with the partial's first
request, and FSYNC, CLOSE and the partial's size check go out together. SFTP
servers process requests on one file in order, and RENAME is sent only after
all three succeed. An existing destination fails with
`io::ErrorKind::AlreadyExists` before the first progress report; a partial that
the refused attempt created is removed again.
Save the initial progress count of every attempt before returning from the
callback. Save later acknowledged counts as desired and pass
`UploadStart::FromCheckpoint(count)` on retry. Recovery checks up to 256 KiB
before that count and all subsequent bytes. A whole zero-filled write block of
the layout, followed by matching data in the final in-flight window or (for
`V1`) a legacy interrupted group, can be replayed. The same check applies to
explicit discard, which takes the same layout.
Servers with WRITE payloads below the layout's block size
receive one acknowledged fragment at a time, so disconnects leave a contiguous
prefix. Recovery first truncates a verified sparse partial to the restart offset
when the server requires smaller writes or a replayed write would cross the old
end of file. This keeps another interrupted repair recoverable. Records from
earlier versions can contain smaller gaps of uncertain origin, which fail
verification.
Recovery assumes the earlier acknowledged prefix stayed unchanged. Passing
`true` without a checkpoint requires the entire final 256 KiB (or a shorter
partial) to match. Both this helper and `download_to_file_with_progress`
accept byte-progress callbacks.

For a download that must survive reconnects, pass an exclusively owned local
partial to `download_resumable`. Persist each `DownloadCheckpoint` together
with the endpoint, remote path and partial identity. A new SSH connection can
continue the same job with `DownloadStart::Resume`. Progress advances after
each successful local write. The checkpoint callback records the bytes synced
to disk and available for recovery.
Only `DownloadOutcome::Complete` is ready for publication. Strict resume
rechecks the full remote prefix. Fast resume checks up to 128 KiB when the
size and modification time match, and falls back to full verification when
either attribute is unavailable. Each sample uses the upstream reader's initial
probe, which can fetch one packet beyond the sample. Its read-ahead window
is reset between samples.

Local files use Tokio's normal filesystem access. Browsing local files or
uploading/downloading them does **not** require a local SFTP server.

## Trust and lifecycle

- `HostKeyPolicy::KnownHosts(path)` requires an existing matching OpenSSH
  known_hosts entry. Host and port are both checked, including `[host]:port`
  entries for nonstandard ports and hashed hostnames supported by russh. The core
  does not add a key under this policy. Unknown, changed or revoked keys fail
  before authentication. Wildcard/negated patterns, `@revoked` and skipped lines
  behave as described under first-use trust above.
- `HostKeyPolicy::Sha256Fingerprint(value)` requires the exact canonical
  `SHA256:…` public-key fingerprint. MD5 fingerprints and certificates are
  rejected. There is no accept-all policy.
- `connect_timeout` defaults to 15 seconds and bounds DNS, TCP, key exchange and
  authentication; each new terminal's channel/PTY/shell setup has a separate
  deadline of the same duration. Legacy `SshSession::connect` keeps one deadline
  for both stages together. Both PTY and shell requests
  require success replies. Output arriving before those replies is retained in
  order, subject to a 1 MiB budget including event overhead. Timeout, rejection,
  or cancellation closes the unfinished resource: connection setup closes TCP,
  channel setup closes only that channel. Blocking key-file/decryption work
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
- `SshConnection::disconnect(&self)` ends every channel across all clones and
  waits up to five seconds for local SSH shutdown. The final connection lease
  dropping synchronously closes TCP, including outside an active runtime context.
  `TerminalSession::close(self)` ends only that terminal. Keep its owner alive
  while using its writer. The legacy `SshSession::disconnect(self)` still consumes
  the combined owner and closes the entire transport.
- Terminal close releases its lease and wakes local readers immediately. Its
  channel-close request is owned asynchronous cleanup; cancelling the caller or
  exceeding the five-second wait does not abandon an unqueued request. That
  cleanup retains no connection lease and ends when sent or the transport closes.

## Verification

```sh
cargo fmt -p core -- --check
cargo test --locked -p core
cargo clippy --locked -p core --all-targets -- -D warnings
cargo doc --locked -p core --no-deps
```

Tests start a real russh server on an ephemeral loopback port; they do not need
an external SSH server or user credentials. CI runs these checks on Linux and
macOS; the existing desktop workflow also tests the entire workspace on macOS.
Unix agent tests additionally start an isolated foreground OpenSSH `ssh-agent`
on a temporary socket and kill it afterward; the normal OpenSSH client tools must
be installed. They never modify the user's agent or global SSH_AUTH_SOCK.

## Latency benchmark

`benches/sftp_latency.rs` measures connection setup and SFTP transfers through
a loopback proxy that delays traffic by a configurable round-trip time. It uses
the in-memory test server, so it needs no external host or credentials.

```sh
cargo bench -p core --bench sftp_latency -- --rtt 0,10,50,100 --size-mib 8 --runs 3
cargo bench -p core --bench sftp_latency -- --help
```

For each transfer it reports the effective rate for the whole file, the steady
streaming rate, the bytes kept in flight (steady rate × RTT), and the fixed
time of a 64 KiB file, which approximates the round trips every transfer pays.
