//! The HTTP server loop: accepts connections and serves the router on them, with the limits
//! a public-facing listener needs.
//!
//! - At most `max_connections` connections are served at once; more wait in the listen backlog.
//! - A connection has `header_read_timeout_secs` to send the headers of each request, so
//!   it is also closed when it stays idle (before its first request or between requests)
//!   for that long. A request body may not stall for longer than `body_read_timeout_secs`.
//! - HTTP/1.1 only, as before (a reverse proxy in front speaks HTTP/2 and TLS to clients).
//! - Each request carries the peer's address (`ConnectInfo`), for `client_ip`.
//! - On shutdown no new connections are accepted and requests in progress may finish.

use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::Request;
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper_util::rt::{TokioIo, TokioTimer};
use hyper_util::server::graceful::GracefulShutdown;
use tokio::net::TcpListener;
use tokio::sync::Semaphore;
use tower::Service as _;
use tower_http::timeout::TimeoutBody;
use tracing::warn;

use crate::config::Config;

#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub max_connections: usize,
    pub header_read_timeout: Duration,
    pub body_read_timeout: Duration,
}

impl Limits {
    pub fn of(cfg: &Config) -> Self {
        Limits {
            max_connections: cfg.max_connections,
            header_read_timeout: Duration::from_secs(cfg.header_read_timeout_secs),
            body_read_timeout: Duration::from_secs(cfg.body_read_timeout_secs),
        }
    }
}

/// Serves `router` on `listener` until `shutdown` completes, then waits for the requests
/// in progress.
pub async fn serve(
    listener: TcpListener,
    router: Router,
    limits: Limits,
    shutdown: impl Future<Output = ()>,
) {
    let mut builder = http1::Builder::new();
    builder
        .timer(TokioTimer::new())
        .header_read_timeout(limits.header_read_timeout);
    let graceful = GracefulShutdown::new();
    let permits = Arc::new(Semaphore::new(limits.max_connections));
    tokio::pin!(shutdown);
    loop {
        // a free place first, so that connections beyond the limit are not even accepted
        let permit = tokio::select! {
            p = permits.clone().acquire_owned() => p.expect("the semaphore is never closed"),
            _ = &mut shutdown => break,
        };
        let (stream, peer) = tokio::select! {
            r = listener.accept() => match r {
                Ok(x) => x,
                Err(e) => {
                    // e.g. out of file descriptors: do not spin
                    warn!("accept failed: {e}");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                }
            },
            _ = &mut shutdown => break,
        };
        let _ = stream.set_nodelay(true);
        let router = router.clone();
        let body_timeout = limits.body_read_timeout;
        let service = hyper::service::service_fn(move |req: Request<Incoming>| {
            let mut req = req.map(|b| Body::new(TimeoutBody::new(body_timeout, b)));
            req.extensions_mut().insert(ConnectInfo::<SocketAddr>(peer));
            let mut router = router.clone();
            async move { router.call(req).await }
        });
        let conn = graceful.watch(builder.serve_connection(TokioIo::new(stream), service));
        tokio::spawn(async move {
            // errors here are the client's (reset, timeout, malformed request)
            let _ = conn.await;
            drop(permit);
        });
    }
    drop(listener);
    graceful.shutdown().await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::routing::{get, post};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;
    use tokio::sync::oneshot;

    async fn start(limits: Limits) -> (SocketAddr, oneshot::Sender<()>, tokio::task::JoinHandle<()>) {
        let router = Router::new()
            .route(
                "/ip",
                get(|ConnectInfo(a): ConnectInfo<SocketAddr>| async move { a.ip().to_string() }),
            )
            .route("/echo", post(|body: axum::body::Bytes| async move { body }));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (stop, stopped) = oneshot::channel::<()>();
        let task = tokio::spawn(serve(listener, router, limits, async {
            let _ = stopped.await;
        }));
        (addr, stop, task)
    }

    fn limits() -> Limits {
        Limits {
            max_connections: 8,
            header_read_timeout: Duration::from_millis(300),
            body_read_timeout: Duration::from_millis(300),
        }
    }

    /// Reads until the server closes the connection (or 5 s pass).
    async fn read_all(s: &mut TcpStream) -> String {
        let mut out = Vec::new();
        let _ = tokio::time::timeout(Duration::from_secs(5), s.read_to_end(&mut out)).await;
        String::from_utf8_lossy(&out).into_owned()
    }

    #[tokio::test]
    async fn serves_requests_with_the_peer_address_and_stops() {
        let (addr, stop, task) = start(limits()).await;
        let mut s = TcpStream::connect(addr).await.unwrap();
        s.write_all(b"GET /ip HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        let r = read_all(&mut s).await;
        assert!(r.starts_with("HTTP/1.1 200") && r.ends_with("127.0.0.1"), "{r}");
        stop.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("shuts down")
            .unwrap();
        assert!(TcpStream::connect(addr).await.is_err(), "no longer listening");
    }

    #[tokio::test]
    async fn slow_headers_idle_connections_and_stalled_bodies_are_cut_off() {
        let (addr, _stop, _task) = start(limits()).await;
        let started = std::time::Instant::now();

        // headers that never end
        let mut slow = TcpStream::connect(addr).await.unwrap();
        slow.write_all(b"GET /ip HTTP/1.1\r\nHost: x\r\n").await.unwrap();
        // a connection that sends nothing at all
        let mut idle = TcpStream::connect(addr).await.unwrap();
        // a body that stalls after its first bytes
        let mut stalled = TcpStream::connect(addr).await.unwrap();
        stalled
            .write_all(b"POST /echo HTTP/1.1\r\nHost: x\r\nContent-Length: 100\r\n\r\nabc")
            .await
            .unwrap();

        let r = read_all(&mut slow).await;
        assert!(!r.contains("200"), "{r}");
        assert_eq!(read_all(&mut idle).await, "");
        let r = read_all(&mut stalled).await;
        assert!(r.starts_with("HTTP/1.1 4"), "a stalled body is an error, not a wait: {r}");
        assert!(started.elapsed() < Duration::from_secs(4), "closed by the timeouts");
    }

    #[tokio::test]
    async fn connections_beyond_the_limit_wait() {
        let (addr, _stop, _task) = start(Limits {
            max_connections: 1,
            header_read_timeout: Duration::from_millis(500),
            body_read_timeout: Duration::from_millis(500),
        })
        .await;
        // the first connection holds the only place without sending anything
        let mut first = TcpStream::connect(addr).await.unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        let mut second = TcpStream::connect(addr).await.unwrap();
        second
            .write_all(b"GET /ip HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        let mut buf = [0u8; 16];
        let early = tokio::time::timeout(Duration::from_millis(200), second.read(&mut buf)).await;
        assert!(early.is_err(), "not served while the place is taken");
        // the first one times out; then the second is served
        assert_eq!(read_all(&mut first).await, "");
        let r = read_all(&mut second).await;
        assert!(r.contains("127.0.0.1"), "{r}");
    }
}
