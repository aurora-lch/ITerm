use std::{
    future::Future,
    io,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::TcpStream,
    time::Sleep,
};

/// The protocol keepalive loop cannot run while russh awaits a socket flush.
/// Bound an established write stall, without timing out pre-auth user input.
pub(super) struct EstablishedStream {
    socket: TcpStream,
    active: Arc<AtomicBool>,
    timeout: Option<Duration>,
    stalled: Option<Pin<Box<Sleep>>>,
}

impl EstablishedStream {
    pub(super) fn new(
        socket: TcpStream,
        active: Arc<AtomicBool>,
        timeout: Option<Duration>,
    ) -> Self {
        Self {
            socket,
            active,
            timeout,
            stalled: None,
        }
    }
}

impl AsyncRead for EstablishedStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().socket).poll_read(cx, buffer)
    }
}

impl AsyncWrite for EstablishedStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        match Pin::new(&mut this.socket).poll_write(cx, bytes) {
            Poll::Ready(result) => {
                this.stalled = None;
                Poll::Ready(result)
            }
            Poll::Pending => {
                if this.active.load(Ordering::Acquire)
                    && let Some(timeout) = this.timeout
                {
                    let deadline = this
                        .stalled
                        .get_or_insert_with(|| Box::pin(tokio::time::sleep(timeout)));
                    if deadline.as_mut().poll(cx).is_ready() {
                        return Poll::Ready(Err(io::Error::new(
                            io::ErrorKind::TimedOut,
                            "stalled SSH transport write",
                        )));
                    }
                }
                Poll::Pending
            }
        }
    }
    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().socket).poll_flush(cx)
    }
    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().socket).poll_shutdown(cx)
    }
}
