//! Breaking a client's connection on purpose, after everything already written to it
//! has gone out.
//!
//! An interrupted stream (ADR 0004 item 6) must end, on replay and when passing an
//! upstream failure through, with every event the client is owed and then a broken
//! connection, not a normal end of the response. A response body can only break the
//! connection by failing, and when it fails hyper drops the connection at once, with
//! whatever is still in its write buffer: with a client that is behind, the last events.
//! Nothing a body can do tells it when hyper's buffer has been written out.
//!
//! The connection's IO can tell. Hyper flushes the IO only once its own buffer is fully
//! written, and it flushes after every poll of the body that returns pending. So the
//! body asks the connection's [`Breaker`] to break it and stays pending; at the next
//! flush, which comes after the last byte, [`BreakableIo`] shuts down its write side
//! (the client reads every byte, then the end of the connection) and fails, so hyper
//! drops the connection. On HTTP/1.1 chunked responses the client sees the body end
//! without its terminating chunk.

use axum::extract::connect_info::Connected;
use axum::serve::{IncomingStream, Listener};
use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll, ready};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

/// Breaks the connection it belongs to. Handlers get it as `ConnectInfo<Breaker>`.
#[derive(Debug, Clone, Default)]
pub struct Breaker(Arc<AtomicBool>);

impl Breaker {
    /// Breaks the connection once everything written to it so far is flushed. The
    /// response body calling this must then stay pending forever: anything it produced
    /// later could be lost, and ending would end the response normally.
    pub fn break_after_flush(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    pub(crate) fn requested(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

impl<L: Listener> Connected<IncomingStream<'_, BreakableListener<L>>> for Breaker {
    fn connect_info(stream: IncomingStream<'_, BreakableListener<L>>) -> Breaker {
        stream.io().breaker.clone()
    }
}

/// A listener whose connections each have a [`Breaker`].
pub struct BreakableListener<L>(pub L);

impl<L: Listener> Listener for BreakableListener<L> {
    type Io = BreakableIo<L::Io>;
    type Addr = L::Addr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        let (io, addr) = self.0.accept().await;
        let io = BreakableIo {
            io,
            breaker: Breaker::default(),
        };
        (io, addr)
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        self.0.local_addr()
    }
}

/// A connection's IO, which fails its first flush after its [`Breaker`] was used.
pub struct BreakableIo<T> {
    io: T,
    breaker: Breaker,
}

impl<T: AsyncRead + Unpin> AsyncRead for BreakableIo<T> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_read(cx, buf)
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for BreakableIo<T> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.io).poll_write(cx, buf)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.io).poll_write_vectored(cx, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        self.io.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        ready!(Pin::new(&mut self.io).poll_flush(cx))?;
        if !self.breaker.requested() {
            return Poll::Ready(Ok(()));
        }
        ready!(Pin::new(&mut self.io).poll_shutdown(cx))?;
        Poll::Ready(Err(io::Error::other(
            "the recorded stream was interrupted here",
        )))
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_shutdown(cx)
    }
}

/// Ends a response body as an interrupted stream: asks the connection's `breaker` to
/// break it once everything the body produced is written, and never returns.
pub async fn interrupt(breaker: &Breaker) -> io::Error {
    breaker.break_after_flush();
    std::future::pending().await
}

#[cfg(test)]
pub(crate) mod testing {
    pub struct OneConnection(pub Option<tokio::io::DuplexStream>);

    impl axum::serve::Listener for OneConnection {
        type Io = tokio::io::DuplexStream;
        type Addr = ();

        async fn accept(&mut self) -> (Self::Io, ()) {
            match self.0.take() {
                Some(io) => (io, ()),
                None => std::future::pending().await,
            }
        }

        fn local_addr(&self) -> std::io::Result<()> {
            Ok(())
        }
    }

    pub struct Dechunked {
        pub body: Vec<u8>,
        pub terminated: bool,
    }

    pub fn dechunk(raw: &[u8]) -> Dechunked {
        let head_end = raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
        assert!(raw.starts_with(b"HTTP/1.1 200"));
        let mut rest = &raw[head_end..];
        let mut body = Vec::new();
        loop {
            let Some(line_end) = rest.windows(2).position(|w| w == b"\r\n") else {
                return Dechunked {
                    body,
                    terminated: false,
                };
            };
            let size = std::str::from_utf8(&rest[..line_end]).unwrap();
            let size = usize::from_str_radix(size, 16).unwrap();
            rest = &rest[line_end + 2..];
            if size == 0 {
                return Dechunked {
                    body,
                    terminated: true,
                };
            }
            if rest.len() < size + 2 {
                return Dechunked {
                    body,
                    terminated: false,
                };
            }
            body.extend_from_slice(&rest[..size]);
            rest = &rest[size + 2..];
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::{Dechunked, OneConnection, dechunk};
    use super::*;
    use axum::extract::ConnectInfo;
    use std::time::Duration;

    const DUPLEX_BUFFER: usize = 1024;
    const RESPONSE_GRACE: Duration = Duration::from_millis(50);
    use futures_util::StreamExt;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    async fn interrupted_response(chunks: Vec<String>) -> Dechunked {
        let app =
            axum::Router::new().fallback(move |ConnectInfo(breaker): ConnectInfo<Breaker>| {
                let chunks = chunks.clone();
                async move {
                    let ok = futures_util::stream::iter(chunks.into_iter().map(Ok::<_, io::Error>));
                    let end =
                        futures_util::stream::once(async move { Err(interrupt(&breaker).await) });
                    axum::response::Response::new(axum::body::Body::from_stream(ok.chain(end)))
                }
            });
        let (mut client, server) = tokio::io::duplex(DUPLEX_BUFFER);
        let listener = BreakableListener(OneConnection(Some(server)));
        let app = app.into_make_service_with_connect_info::<Breaker>();
        let serve = tokio::spawn(axum::serve(listener, app).into_future());
        client
            .write_all(b"GET / HTTP/1.1\r\nhost: retake\r\n\r\n")
            .await
            .unwrap();
        tokio::time::sleep(RESPONSE_GRACE).await;
        let mut raw = Vec::new();
        client.read_to_end(&mut raw).await.unwrap();
        serve.abort();
        dechunk(&raw)
    }

    #[tokio::test]
    async fn the_break_comes_after_everything_written_before_it() {
        let chunks: Vec<String> = (0..100)
            .map(|n| format!("{n:03}{}\n", "y".repeat(500)))
            .collect();
        let Dechunked { body, terminated } = interrupted_response(chunks.clone()).await;
        assert!(!terminated, "no terminating chunk");
        assert_eq!(body.len(), chunks.concat().len(), "every byte arrives");
        assert_eq!(String::from_utf8(body).unwrap(), chunks.concat());

        let Dechunked { body, terminated } = interrupted_response(Vec::new()).await;
        assert!(!terminated);
        assert!(body.is_empty());
    }
}
