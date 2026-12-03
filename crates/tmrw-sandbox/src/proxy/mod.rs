//! The proxy on the host: the only way out of the sandbox. HTTP proxy requests, `CONNECT` and
//! SOCKS5 arrive on one Unix socket, which the relay inside the sandbox exposes on two loopback
//! ports. Each target is checked by the [`Gate`] before anything connects.

mod aws;
mod blocked;
mod http;
mod inject;
mod socks;
mod tls;
mod upstream;

use std::io;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::time::timeout;

pub(crate) use self::blocked::Mark;
pub(crate) use self::inject::Injector;
pub(crate) use self::tls::Terminator;
pub use self::tls::TlsTerminate;
use self::upstream::Upstream;
use crate::{Blocked, Gate};

const HEAD_LIMIT: usize = 64 * 1024;
const IO_TIMEOUT: Duration = Duration::from_secs(30);

/// A connection of the sandbox, buffered so that the first byte can be peeked.
type Client = BufReader<UnixStream>;

pub(crate) struct Proxy {
    upstream: Upstream,
}

impl Proxy {
    pub fn new(
        gate: Arc<dyn Gate>,
        terminator: Option<Arc<Terminator>>,
        injector: Injector,
    ) -> Arc<Self> {
        Arc::new(Self {
            upstream: Upstream::new(gate, terminator, injector),
        })
    }

    pub fn grant(&self, hosts: Vec<String>) -> u64 {
        self.upstream.grant(hosts)
    }

    pub fn revoke(&self, id: u64) {
        self.upstream.revoke(id);
    }

    /// The end of the log of refused connections: a mark for [`Proxy::blocked_since`].
    pub fn mark(&self) -> Mark {
        self.upstream.blocked().mark()
    }

    pub fn blocked_since(&self, mark: Mark) -> Vec<Blocked> {
        self.upstream.blocked().since(mark)
    }

    pub async fn serve(self: Arc<Self>, listener: UnixListener) {
        while let Ok((stream, _)) = listener.accept().await {
            let proxy = self.clone();
            tokio::spawn(async move {
                // A connection that fails or hangs only concerns its own command.
                let _ = timeout(Duration::from_secs(3600), proxy.handle(stream)).await;
            });
        }
    }

    async fn handle(&self, stream: UnixStream) -> io::Result<()> {
        let mut client = BufReader::new(stream);
        let first = timeout(IO_TIMEOUT, client.fill_buf())
            .await??
            .first()
            .copied();
        match first {
            None => Ok(()),
            Some(5) => socks::serve(&self.upstream, client).await,
            Some(_) => http::serve(&self.upstream, client).await,
        }
    }
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;
    use crate::Verdict;

    /// Allows `127.0.0.2` on any port and refuses the rest.
    struct Local;

    impl Gate for Local {
        fn check<'a>(&'a self, host: &'a str, port: u16) -> crate::Checking<'a> {
            Box::pin(std::future::ready(match host {
                "127.0.0.2" => Verdict::Allow,
                _ => Verdict::Deny(format!("{host}:{port} is not allowed")),
            }))
        }
    }

    /// A server that answers every request with its own request line, and the proxy in front.
    async fn setup() -> (tempfile::TempDir, u16, Arc<Proxy>) {
        let server = TcpListener::bind("0.0.0.0:0").await.unwrap();
        let port = server.local_addr().unwrap().port();
        tokio::spawn(async move {
            loop {
                let (mut stream, _) = server.accept().await.unwrap();
                tokio::spawn(async move {
                    let mut reader = BufReader::new(&mut stream);
                    let mut request = String::new();
                    reader.read_line(&mut request).await.unwrap();
                    let body = format!("served {}", request.trim());
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    stream.write_all(response.as_bytes()).await.unwrap();
                });
            }
        });
        let dir = tempfile::tempdir().unwrap();
        let listener = UnixListener::bind(dir.path().join("proxy.sock")).unwrap();
        let proxy = Proxy::new(Arc::new(Local), None, Injector::default());
        tokio::spawn(proxy.clone().serve(listener));
        (dir, port, proxy)
    }

    async fn talk(dir: &tempfile::TempDir, request: &[u8]) -> Vec<u8> {
        let mut stream = UnixStream::connect(dir.path().join("proxy.sock"))
            .await
            .unwrap();
        stream.write_all(request).await.unwrap();
        let mut response = Vec::new();
        timeout(Duration::from_secs(10), stream.read_to_end(&mut response))
            .await
            .unwrap()
            .unwrap();
        response
    }

    #[tokio::test]
    async fn an_allowed_http_request_is_forwarded_and_a_refused_one_is_reported() {
        let (dir, port, proxy) = setup().await;
        let allowed = format!("GET http://127.0.0.2:{port}/a?b=1 HTTP/1.1\r\nHost: x\r\n\r\n");
        let response = String::from_utf8(talk(&dir, allowed.as_bytes()).await).unwrap();
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        assert!(
            response.ends_with("served GET /a?b=1 HTTP/1.1"),
            "{response}"
        );

        let refused = "GET http://example.com/ HTTP/1.1\r\nHost: example.com\r\n\r\n";
        let response = String::from_utf8(talk(&dir, refused.as_bytes()).await).unwrap();
        assert!(response.starts_with("HTTP/1.1 403"), "{response}");
        assert!(
            response.contains("example.com:80 is not allowed"),
            "{response}"
        );

        let blocked = proxy.blocked_since(Mark::default());
        assert_eq!(blocked.len(), 1);
        assert_eq!(
            (blocked[0].host.as_str(), blocked[0].port),
            ("example.com", 80)
        );
        assert!(proxy.blocked_since(proxy.mark()).is_empty());
    }

    #[tokio::test]
    async fn connect_tunnels_to_an_allowed_host_and_refuses_the_others() {
        let (dir, port, _proxy) = setup().await;
        let request = format!("CONNECT 127.0.0.2:{port} HTTP/1.1\r\n\r\n");
        let mut stream = UnixStream::connect(dir.path().join("proxy.sock"))
            .await
            .unwrap();
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut reader = BufReader::new(stream);
        let mut status = String::new();
        reader.read_line(&mut status).await.unwrap();
        assert!(status.starts_with("HTTP/1.1 200"), "{status}");
        reader.read_line(&mut status).await.unwrap();
        reader
            .write_all(b"GET /tunnel HTTP/1.1\r\n\r\n")
            .await
            .unwrap();
        let mut body = String::new();
        reader.read_to_string(&mut body).await.unwrap();
        assert!(body.ends_with("served GET /tunnel HTTP/1.1"), "{body}");

        let response = talk(&dir, b"CONNECT github.com:443 HTTP/1.1\r\n\r\n").await;
        assert!(String::from_utf8_lossy(&response).starts_with("HTTP/1.1 403"));
    }

    #[tokio::test]
    async fn socks5_connects_to_an_allowed_host_and_refuses_the_others() {
        let (dir, port, proxy) = setup().await;
        let mut request = vec![5, 1, 0, 5, 1, 0, 1, 127, 0, 0, 2];
        request.extend(port.to_be_bytes());
        request.extend(b"GET /socks HTTP/1.1\r\n\r\n");
        let response = talk(&dir, &request).await;
        assert_eq!(response[..2], [5, 0], "method");
        assert_eq!(response[2..12], [5, 0, 0, 1, 0, 0, 0, 0, 0, 0], "connect");
        assert!(String::from_utf8_lossy(&response[12..]).ends_with("served GET /socks HTTP/1.1"));

        let mut refused = vec![5, 1, 0, 5, 1, 0, 3, 10];
        refused.extend(b"github.com");
        refused.extend(443u16.to_be_bytes());
        let response = talk(&dir, &refused).await;
        assert_eq!(response[2..4], [5, 2], "not allowed by ruleset");
        assert!(
            proxy
                .blocked_since(Mark::default())
                .iter()
                .any(|b| b.host == "github.com")
        );
    }

    #[tokio::test]
    async fn socks5_reports_an_allowed_host_that_refuses_the_connection_as_unreachable() {
        let (dir, _port, _proxy) = setup().await;
        // Nothing listens on port 1 of `127.0.0.2`.
        let mut request = vec![5, 1, 0, 5, 1, 0, 1, 127, 0, 0, 2];
        request.extend(1u16.to_be_bytes());
        let response = talk(&dir, &request).await;
        assert_eq!(response[2..4], [5, 4], "host unreachable");
    }
}
