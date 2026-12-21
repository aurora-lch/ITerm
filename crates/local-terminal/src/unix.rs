use super::{Reader, Writer, closed};
use nix::errno::Errno;
use nix::fcntl::{FcntlArg, OFlag, fcntl};
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use nix::sys::signal::{Signal, killpg};
use nix::unistd::Pid;
use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
use std::fs::File;
use std::io::{self, Read, Write};
use std::net::Shutdown as SocketShutdown;
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

pub(super) struct Session {
    master: Box<dyn MasterPty + Send>,
    child: Box<dyn Child + Send + Sync>,
}

fn size(cols: u16, rows: u16) -> PtySize {
    PtySize {
        cols,
        rows,
        pixel_width: 0,
        pixel_height: 0,
    }
}

pub(super) fn start(cols: u16, rows: u16) -> io::Result<(Session, Reader, Writer, Shutdown)> {
    let pair = native_pty_system()
        .openpty(size(cols, rows))
        .map_err(io::Error::other)?;
    let (reader, writer, shutdown) = open_io(&*pair.master)
        .map_err(|err| io::Error::new(err.kind(), format!("setting up terminal I/O: {err}")))?;
    let mut command = CommandBuilder::new_default_prog();
    command.env("TERM", "xterm-256color");
    let child = pair.slave.spawn_command(command).map_err(|err| {
        io::Error::other(format!("starting the login shell on the terminal: {err:#}"))
    })?;
    Ok((
        Session {
            master: pair.master,
            child,
        },
        reader,
        writer,
        shutdown,
    ))
}

impl Session {
    pub(super) fn exited(&mut self) -> io::Result<bool> {
        self.child.try_wait().map(|status| status.is_some())
    }

    pub(super) fn resize(&self, cols: u16, rows: u16) -> io::Result<()> {
        self.master
            .resize(size(cols, rows))
            .map_err(io::Error::other)
    }

    pub(super) fn terminate(&mut self) -> io::Result<()> {
        if let Some(group) = self.master.process_group_leader()
            && group > 1
            && Some(group as u32) != self.child.process_id()
        {
            let _ = killpg(Pid::from_raw(group), Signal::SIGHUP);
        }
        self.child.kill()?;
        #[cfg(target_os = "macos")]
        {
            use nix::sys::termios::{FlushArg, tcflush};

            // macOS waits for PTY output to drain before the shell can exit.
            // Explicit close has cancelled the reader, so discard queued output
            // here, including any final writes made during shutdown.
            let fd = master_fd(&*self.master)?;
            loop {
                if self.child.try_wait()?.is_some() {
                    return Ok(());
                }
                match tcflush(fd, FlushArg::TCOFLUSH) {
                    Ok(()) => std::thread::sleep(std::time::Duration::from_millis(5)),
                    Err(Errno::EINTR) => continue,
                    // The slave has already closed. Just reap the shell.
                    Err(Errno::ENOTTY | Errno::EIO | Errno::ENXIO) => break,
                    Err(err) => return Err(err.into()),
                }
            }
        }
        self.child.wait()?;
        Ok(())
    }
}

pub(super) struct Shutdown {
    socket: UnixStream,
    closed: Arc<AtomicBool>,
}

impl Shutdown {
    pub(super) fn cancel(&self) {
        self.closed.store(true, Ordering::Release);
        self.shell_exited();
    }

    pub(super) fn shell_exited(&self) {
        let _ = self.socket.shutdown(SocketShutdown::Both);
    }
}

// A job can keep the slave open after the shell exits. Poll a separate wakeup
// socket so closing a tab also releases blocked reads and large pastes.
struct PtyStream {
    file: File,
    wakeup: UnixStream,
    closed: Arc<AtomicBool>,
}

fn master_fd(master: &dyn MasterPty) -> io::Result<BorrowedFd<'_>> {
    let fd = master
        .as_raw_fd()
        .ok_or_else(|| io::Error::other("missing PTY descriptor"))?;
    // The master owns this descriptor for the lifetime of the borrow.
    Ok(unsafe { BorrowedFd::borrow_raw(fd) })
}

fn open_io(master: &dyn MasterPty) -> io::Result<(Reader, Writer, Shutdown)> {
    let file = File::from(master_fd(master)?.try_clone_to_owned()?);
    let flags = OFlag::from_bits_retain(fcntl(&file, FcntlArg::F_GETFL)?);
    fcntl(&file, FcntlArg::F_SETFL(flags | OFlag::O_NONBLOCK))?;
    let (wakeup, cancel) = UnixStream::pair()?;
    let closed = Arc::new(AtomicBool::new(false));
    let reader = PtyStream {
        closed: Arc::clone(&closed),
        file: file.try_clone()?,
        wakeup: wakeup.try_clone()?,
    };
    let writer = PtyStream {
        file,
        wakeup,
        closed: Arc::clone(&closed),
    };
    Ok((
        Box::new(reader),
        Box::new(writer),
        Shutdown {
            socket: cancel,
            closed,
        },
    ))
}

impl PtyStream {
    fn wait_ready(&self, event: PollFlags) -> io::Result<bool> {
        let mut fds = [
            PollFd::new(self.file.as_fd(), event),
            PollFd::new(self.wakeup.as_fd(), PollFlags::POLLIN),
        ];
        loop {
            match poll(&mut fds, PollTimeout::NONE) {
                Err(Errno::EINTR) => continue,
                Err(err) => return Err(err.into()),
                Ok(_) => return Ok(fds[1].any() == Some(false)),
            }
        }
    }
}

impl Read for PtyStream {
    fn read(&mut self, data: &mut [u8]) -> io::Result<usize> {
        let mut woken = false;
        loop {
            if self.closed.load(Ordering::Acquire) {
                return Ok(0);
            }
            match self.file.read(data) {
                Err(err) if err.raw_os_error() == Some(Errno::EIO as i32) => return Ok(0),
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                    if woken {
                        return Ok(0);
                    }
                    // Retry the read after waking even on natural exit: the final
                    // bytes and the hangup can arrive in the same poll result.
                    woken = !self.wait_ready(PollFlags::POLLIN)?;
                }
                result => return result,
            }
        }
    }
}

impl Write for PtyStream {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        loop {
            if !self.wait_ready(PollFlags::POLLOUT)? {
                return Err(closed());
            }
            match self.file.write(data) {
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => continue,
                Err(err) if err.raw_os_error() == Some(Errno::EIO as i32) => return Err(closed()),
                result => return result,
            }
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
