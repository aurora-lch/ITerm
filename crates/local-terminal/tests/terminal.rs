use std::io::{self, Read};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use local_terminal::LocalTerminal;

type Output = mpsc::Receiver<io::Result<Vec<u8>>>;
const TIMEOUT: Duration = Duration::from_secs(15);

fn shell() -> (Arc<LocalTerminal>, Output) {
    let mut terminal = LocalTerminal::spawn(80, 24).unwrap();
    let mut reader = terminal.take_reader().unwrap();
    assert!(terminal.take_reader().is_err());
    let terminal = Arc::new(terminal);
    #[cfg(windows)]
    let session = Arc::downgrade(&terminal);
    let (tx, rx) = mpsc::sync_channel(2);
    thread::spawn(move || {
        let mut buf = [0; 8192];
        #[cfg(windows)]
        let mut matched = 0;
        loop {
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    // Answer cursor position queries from interactive programs.
                    #[cfg(windows)]
                    for &byte in &buf[..n] {
                        let query = b"\x1b[6n";
                        if byte == query[matched] {
                            matched += 1;
                            if matched == query.len() {
                                if let Some(session) = session.upgrade() {
                                    let _ = session.write(b"\x1b[1;1R");
                                }
                                matched = 0;
                            }
                        } else {
                            matched = usize::from(byte == query[0]);
                        }
                    }
                    if tx.send(Ok(buf[..n].to_vec())).is_err() {
                        break;
                    }
                }
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) => {
                    let _ = tx.send(Err(err));
                    break;
                }
            }
        }
    });
    (terminal, rx)
}

fn read_until(output: &Output, done: impl Fn(&[u8]) -> bool) -> Vec<u8> {
    let deadline = Instant::now() + TIMEOUT;
    let mut bytes = Vec::new();
    while !done(&bytes) {
        match output.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(chunk) => bytes.extend(chunk.unwrap()),
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => panic!("timed out waiting for shell output"),
        }
    }
    bytes
}

fn close_with_timeout(terminal: Arc<LocalTerminal>) {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let _ = tx.send(terminal.close());
    });
    rx.recv_timeout(TIMEOUT).unwrap().unwrap();
}

#[test]
fn shell_executes_input_and_delivers_output_before_eof() {
    let (terminal, output) = shell();
    terminal.resize(91, 37).unwrap();
    #[cfg(unix)]
    terminal.write(b"stty size\rexit\r").unwrap();
    #[cfg(windows)]
    terminal.write(b"hostname\rexit 259\r").unwrap();
    let bytes = read_until(&output, |_| false);
    let output = String::from_utf8_lossy(&bytes);
    #[cfg(unix)]
    assert!(output.contains("37 91"), "{output:?}");
    #[cfg(windows)]
    assert!(
        output
            .to_lowercase()
            .contains(&std::env::var("COMPUTERNAME").unwrap().to_lowercase()),
        "{output:?}"
    );
}

#[test]
fn closing_a_running_shell_ends_its_reader_and_rejects_input() {
    let (terminal, output) = shell();
    close_with_timeout(Arc::clone(&terminal));
    terminal.close().unwrap();
    read_until(&output, |_| false);
    assert!(terminal.write(b"x").is_err());
    assert!(terminal.resize(80, 25).is_err());
}

#[cfg(unix)]
#[test]
fn interrupting_a_foreground_job_returns_to_the_interactive_shell() {
    let (terminal, output) = shell();
    terminal
        .write(b"sh -c 'printf \"job-%s\\n\" started; exec sleep 30'\r")
        .unwrap();
    let started = b"job-started";
    let bytes = read_until(&output, |bytes| {
        bytes.windows(started.len()).any(|w| w == started)
    });
    assert!(bytes.windows(started.len()).any(|w| w == started));
    terminal.write(b"\x03").unwrap();
    terminal
        .write(b"printf 'shell-%s\\n' alive\rexit\r")
        .unwrap();
    let bytes = read_until(&output, |_| false);
    assert!(String::from_utf8_lossy(&bytes).contains("shell-alive"));
}

#[test]
fn closing_an_unread_busy_terminal_finishes() {
    let (terminal, output) = shell();
    #[cfg(unix)]
    terminal.write(b"yes terminal-output\r").unwrap();
    #[cfg(windows)]
    terminal
        .write(b"cmd.exe /d /c \"for /L %i in (1,1,9999999) do @echo %i terminal-output\"\r")
        .unwrap();
    let bytes = read_until(&output, |bytes| bytes.len() >= 128 * 1024);
    assert!(bytes.len() >= 128 * 1024);
    drop(output);
    close_with_timeout(terminal);
}

#[test]
fn can_drop_a_shell_before_attaching_a_reader() {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let result = LocalTerminal::spawn(80, 24).map(drop);
        let _ = tx.send(result);
    });
    rx.recv_timeout(TIMEOUT).unwrap().unwrap();
}
