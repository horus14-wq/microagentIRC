//! Socket deadlines for ordinary requests, idle keep-alive and long-lived streams.

use super::{Dispatch, http};
use hyper::{server::conn::http1, service::service_fn};
use hyper_util::rt::{TokioIo, TokioTimer};
use std::{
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
    time::{self, Sleep},
};

const HEADER: Duration = Duration::from_secs(2);
const IDLE: Duration = Duration::from_secs(60);
const WRITE: Duration = Duration::from_secs(5);

pub(super) async fn serve(stream: TcpStream, d: Dispatch) {
    let _ = stream.set_nodelay(true);
    let reading_body = Arc::new(AtomicBool::new(false));
    let socket = Socket {
        stream,
        reading_body: reading_body.clone(),
        header: Some(Box::pin(time::sleep(HEADER))),
        write: None,
    };
    let stop = d.stop.clone();
    let service = service_fn(move |req| {
        reading_body.store(true, Ordering::Relaxed);
        let reading_body = reading_body.clone();
        let d = d.clone();
        async move {
            let out = http::serve(d, req).await;
            reading_body.store(false, Ordering::Relaxed);
            out
        }
    });
    let connection = http1::Builder::new()
        .title_case_headers(true)
        .timer(TokioTimer::new())
        .header_read_timeout(IDLE)
        .serve_connection(TokioIo::new(socket), service);
    tokio::pin!(connection);
    tokio::select! {
        _=&mut connection=>(),
        _=stop.cancelled()=>{
            connection.as_mut().graceful_shutdown();
            let _=connection.await;
        }
    }
}

struct Socket {
    stream: TcpStream,
    reading_body: Arc<AtomicBool>,
    header: Option<Pin<Box<Sleep>>>,
    write: Option<Pin<Box<Sleep>>>,
}

impl AsyncRead for Socket {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        let result = Pin::new(&mut self.stream).poll_read(cx, buf);
        if self.reading_body.load(Ordering::Relaxed) {
            self.header = None;
        } else {
            // Hyper bounds the idle time. Start a shorter deadline on the first header byte.
            if buf.filled().len() > before && self.header.is_none() {
                self.header = Some(Box::pin(time::sleep(HEADER)));
            }
            if let Some(deadline) = &mut self.header
                && deadline.as_mut().poll(cx).is_ready()
            {
                return Poll::Ready(Err(io::ErrorKind::TimedOut.into()));
            }
        }
        result
    }
}

impl AsyncWrite for Socket {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        // Short, bodyless requests can complete without another read.
        self.header = None;
        let result = Pin::new(&mut self.stream).poll_write(cx, buf);
        if result.is_ready() {
            self.write = None;
        } else if self
            .write
            .get_or_insert_with(|| Box::pin(time::sleep(WRITE)))
            .as_mut()
            .poll(cx)
            .is_ready()
        {
            return Poll::Ready(Err(io::ErrorKind::TimedOut.into()));
        }
        result
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}
