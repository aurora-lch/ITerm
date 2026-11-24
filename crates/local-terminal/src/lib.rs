//! Interactive login shells attached to the native PTY (ConPTY on Windows).

use std::io::{self, Read, Write};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

use platform::Session;

#[cfg(unix)]
#[path = "unix.rs"]
mod platform;
#[cfg(windows)]
#[path = "windows.rs"]
mod platform;

type Reader = Box<dyn Read + Send>;
type Writer = Box<dyn Write + Send>;

struct Process {
    session: Mutex<Option<Session>>,
    changed: Condvar,
    shutdown: platform::Shutdown,
}

pub struct LocalTerminal {
    process: Arc<Process>,
    reader: Mutex<Option<Reader>>,
    writer: Mutex<Option<Writer>>,
}

fn closed() -> io::Error {
    io::Error::new(io::ErrorKind::BrokenPipe, "local terminal is closed")
}

fn validate_size(cols: u16, rows: u16) -> io::Result<()> {
    if cols == 0 || rows == 0 || (cfg!(windows) && cols.max(rows) > i16::MAX as u16) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid terminal size",
        ));
    }
    Ok(())
}

impl LocalTerminal {
    /// Start the user's shell in their home directory.
    pub fn spawn(cols: u16, rows: u16) -> io::Result<Self> {
        validate_size(cols, rows)?;
        let (session, reader, writer, shutdown) = platform::start(cols, rows)?;
        let process = Arc::new(Process {
            session: Mutex::new(Some(session)),
            changed: Condvar::new(),
            shutdown,
        });
        let terminal = Self {
            process: Arc::clone(&process),
            reader: Mutex::new(Some(reader)),
            writer: Mutex::new(Some(writer)),
        };
        thread::Builder::new()
            .name("local-shell-reaper".into())
            .spawn(move || process.reap())?;
        Ok(terminal)
    }

    /// Transfer ownership of the blocking PTY output stream to one consumer.
    pub fn take_reader(&mut self) -> io::Result<Reader> {
        self.reader
            .get_mut()
            .unwrap()
            .take()
            .ok_or_else(|| io::Error::other("terminal reader already taken"))
    }

    pub fn write(&self, data: &[u8]) -> io::Result<()> {
        let mut writer = self.writer.lock().unwrap();
        let writer = writer.as_mut().ok_or_else(closed)?;
        writer.write_all(data)?;
        writer.flush()
    }

    pub fn resize(&self, cols: u16, rows: u16) -> io::Result<()> {
        validate_size(cols, rows)?;
        let session = self.process.session.lock().unwrap();
        session.as_ref().ok_or_else(closed)?.resize(cols, rows)
    }

    /// Interrupt pending I/O and terminate and reap the shell. Safe to repeat.
    pub fn close(&self) -> io::Result<()> {
        self.process.shutdown.cancel();
        let mut slot = self.process.session.lock().unwrap();
        if let Some(session) = slot.as_mut()
            && !session.exited()?
        {
            session.terminate()?;
        }
        let session = slot.take();
        self.process.changed.notify_one();
        drop(slot);
        // Closing ConPTY interrupts pending writes. Never wait for the writer
        // lock before closing the console.
        drop(session);
        self.writer.lock().unwrap().take();
        self.reader.lock().unwrap().take();
        Ok(())
    }
}

impl Process {
    fn reap(&self) {
        let mut slot = self.session.lock().unwrap();
        while let Some(session) = slot.as_mut() {
            match session.exited() {
                Ok(false) => {}
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                _ => {
                    let session = slot.take();
                    drop(slot);
                    self.shutdown.shell_exited();
                    // On Windows, releasing ConPTY closes the output pipe after
                    // flushing the last bytes. The reader can drain concurrently.
                    drop(session);
                    return;
                }
            }
            slot = self
                .changed
                .wait_timeout(slot, Duration::from_millis(250))
                .unwrap()
                .0;
        }
    }
}

impl Drop for LocalTerminal {
    fn drop(&mut self) {
        let _ = self.close();
    }
}
