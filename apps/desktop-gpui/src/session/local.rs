//! Bridge blocking PTY I/O to the same parser and ordered command queue as SSH.

use std::io::{self, Read};
use std::sync::Arc;

use local_terminal::LocalTerminal;

use super::*;
use crate::i18n::tr_args;

pub(super) fn failure(error: impl std::fmt::Display) -> String {
    tr_args("local-terminal-error", &[("error", &error.to_string())])
}

// The blocking writer can retain its own handle during a large paste. Closing
// the PTY independently interrupts both workers when the view or window goes away.
struct LocalShell {
    terminal: Arc<LocalTerminal>,
    commands: Arc<CommandQueue>,
}

impl Drop for LocalShell {
    fn drop(&mut self) {
        self.commands.close();
        let _ = self.terminal.close();
    }
}

pub(super) async fn run(
    size: TerminalSize,
    commands: Arc<CommandQueue>,
    events: &Sender<SessionEvent>,
    output: TerminalOutput,
) -> Result<(), String> {
    let (shell, mut reader) = tokio::task::spawn_blocking(move || {
        let mut terminal = LocalTerminal::spawn(size.columns as u16, size.rows as u16)?;
        let reader = terminal.take_reader()?;
        Ok::<_, io::Error>((Arc::new(terminal), reader))
    })
    .await
    .map_err(failure)?
    .map_err(failure)?;
    let shell = LocalShell {
        terminal: shell,
        commands: commands.clone(),
    };
    let (sender, packets) = async_channel::bounded(4);
    tokio::task::spawn_blocking(move || {
        let mut buffer = vec![0; OUTPUT_CHUNK_SIZE];
        loop {
            let event = match reader.read(&mut buffer) {
                Ok(0) => Ok(TerminalEvent::Closed),
                Ok(n) => Ok(TerminalEvent::Data(buffer[..n].to_vec())),
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) => Err(failure(err)),
            };
            let done = !matches!(&event, Ok(TerminalEvent::Data(_)));
            if sender.send_blocking(event).is_err() || done {
                break;
            }
        }
    });
    let terminal = shell.terminal.clone();
    let input = commands.clone();
    let write = tokio::task::spawn_blocking(move || {
        let runtime = Handle::current();
        while let Some(command) = runtime.block_on(input.recv()) {
            match command {
                Command::Write(bytes) => terminal.write(&bytes),
                Command::Resize(size) => terminal.resize(size.columns as u16, size.rows as u16),
            }?;
        }
        Ok::<_, io::Error>(())
    });
    events
        .send(SessionEvent::Ready(None))
        .await
        .map_err(|_| tr("session-window-closed"))?;
    let read = pump_output(TerminalReader::Local(packets), &commands, events, output);
    tokio::pin!(read);
    tokio::select! {
        result = &mut read => result,
        result = write => {
            commands.close();
            match result.map_err(failure)? {
                // A write racing with shell exit can fail before trailing output
                // and EOF have made their way through the parser.
                Ok(()) => read.await,
                Err(err) if err.kind() == io::ErrorKind::BrokenPipe => read.await,
                Err(err) => Err(failure(err)),
            }
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test]
    async fn local_resize_and_trailing_output_reach_the_terminal_grid() {
        let model = crate::terminal_output::new_terminal(terminal_alacritty::TerminalSize {
            columns: 80,
            rows: 24,
        });
        let session = Session::open(
            &Handle::current(),
            TerminalTarget::Local,
            TerminalSize::default(),
            model.clone(),
        );
        tokio::time::timeout(Duration::from_secs(10), async {
            assert!(matches!(
                session.events.recv().await.unwrap(),
                SessionEvent::Ready(_)
            ));
            session
                .send(Command::Resize(TerminalSize {
                    columns: 93,
                    rows: 31,
                    ..TerminalSize::default()
                }))
                .unwrap();
            session
                .send(Command::Write(b"stty size\rexit\r".to_vec()))
                .unwrap();
            let mut closed = false;
            loop {
                match session.events.recv().await.unwrap() {
                    SessionEvent::Terminal(TerminalEvent::Closed) => closed = true,
                    SessionEvent::Ended => break,
                    SessionEvent::Failed(error) => panic!("{error}"),
                    _ => {}
                }
            }
            let text: String = model
                .lock()
                .content()
                .display_iter
                .map(|cell| cell.c)
                .collect();
            assert!(closed && text.contains("31 93"), "{text}");
        })
        .await
        .expect("local PTY did not finish");
    }
}
