//! The proxy on the host: the only way out of the sandbox. HTTP proxy requests, `CONNECT` and
//! SOCKS5 arrive on one Unix socket, which the relay inside the sandbox exposes on two loopback
//! ports. Each target is checked by the [`Gate`] before anything connects.

use std::io;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, copy_bidirectional};
use tokio::net::{TcpStream, UnixListener, UnixStream, lookup_host};
use tokio::time::timeout;

use crate::{Blocked, Gate, Verdict};

const HEAD_LIMIT: usize = 64 * 1024;
const IO_TIMEOUT: Duration = Duration::from_secs(30);

pub(crate) struct Proxy {
    gate: Arc<dyn Gate>,
    blocked: Mutex<Vec<Blocked>>,
}

impl Proxy {
    pub fn new(gate: Arc<dyn Gate>) -> Arc<Self> {
        Arc::new(Self {
            gate,
            blocked: Mutex::default(),
        })
    }

    /// How many connections were refused so far: a mark for [`Proxy::blocked_since`].
    pub fn mark(&self) -> usize {
        self.blocked
            .lock()
            .expect("the lock is never poisoned")
            .len()
    }

    pub fn blocked_since(&self, mark: usize) -> Vec<Blocked> {
        let blocked = self.blocked.lock().expect("the lock is never poisoned");
        let mut seen = Vec::<Blocked>::new();
        for entry in blocked.iter().skip(mark) {
            if !seen
                .iter()
                .any(|known| known.host == entry.host && known.port == entry.port)
            {
                seen.push(entry.clone());
            }
        }
        seen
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
            Some(5) => self.socks(client).await,
            Some(_) => self.http(client).await,
        }
    }

    /// Refuses or connects: the stream is the tunnel when it is `Ok`.
    async fn open(&self, host: &str, port: u16) -> Result<TcpStream, String> {
        if let Verdict::Deny(reason) = self.gate.check(host, port) {
            self.blocked
                .lock()
                .expect("the lock is never poisoned")
                .push(Blocked {
                    host: host.to_string(),
                    port,
                    reason: reason.clone(),
                });
            return Err(reason);
        }
        let addresses = resolve(host, port).await?;
        let mut last = String::from("no address");
        for address in addresses {
            match timeout(Duration::from_secs(15), TcpStream::connect(address)).await {
                Ok(Ok(stream)) => return Ok(stream),
                Ok(Err(error)) => last = error.to_string(),
                Err(_) => last = "timed out".into(),
            }
        }
        Err(format!("cannot connect to {host}:{port}: {last}"))
    }

    async fn http(&self, mut client: BufReader<UnixStream>) -> io::Result<()> {
        let head = timeout(IO_TIMEOUT, read_head(&mut client)).await??;
        let Some(request) = Request::parse(&head) else {
            return reply(
                &mut client,
                400,
                "tmrw sandbox: the proxy request cannot be read",
            )
            .await;
        };
        let Some((host, port)) = request.target() else {
            return reply(
                &mut client,
                400,
                "tmrw sandbox: the request has no proxy target",
            )
            .await;
        };
        let mut upstream = match self.open(&host, port).await {
            Ok(upstream) => upstream,
            Err(reason) => {
                let message =
                    format!("tmrw sandbox: connection to {host}:{port} refused: {reason}");
                return reply(&mut client, 403, &message).await;
            }
        };
        if request.method.eq_ignore_ascii_case("CONNECT") {
            client
                .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                .await?;
        } else {
            upstream.write_all(request.forward().as_bytes()).await?;
        }
        copy_bidirectional(&mut client, &mut upstream).await?;
        Ok(())
    }

    async fn socks(&self, mut client: BufReader<UnixStream>) -> io::Result<()> {
        let mut greeting = [0u8; 2];
        client.read_exact(&mut greeting).await?;
        let mut methods = vec![0u8; usize::from(greeting[1])];
        client.read_exact(&mut methods).await?;
        if !methods.contains(&0) {
            return client.write_all(&[5, 0xff]).await;
        }
        client.write_all(&[5, 0]).await?;

        let mut head = [0u8; 4];
        client.read_exact(&mut head).await?;
        let host = match head[3] {
            1 => {
                let mut octets = [0u8; 4];
                client.read_exact(&mut octets).await?;
                IpAddr::from(octets).to_string()
            }
            4 => {
                let mut octets = [0u8; 16];
                client.read_exact(&mut octets).await?;
                IpAddr::from(octets).to_string()
            }
            3 => {
                let length = client.read_u8().await?;
                let mut name = vec![0u8; usize::from(length)];
                client.read_exact(&mut name).await?;
                String::from_utf8_lossy(&name).into_owned()
            }
            _ => return socks_reply(&mut client, 8).await,
        };
        let port = client.read_u16().await?;
        if head[1] != 1 {
            return socks_reply(&mut client, 7).await;
        }
        match self.open(&host, port).await {
            Ok(mut upstream) => {
                socks_reply(&mut client, 0).await?;
                copy_bidirectional(&mut client, &mut upstream).await?;
                Ok(())
            }
            // 2 is "connection not allowed by ruleset", 4 "host unreachable".
            Err(reason) if reason.starts_with("cannot connect") => {
                socks_reply(&mut client, 4).await
            }
            Err(_) => socks_reply(&mut client, 2).await,
        }
    }
}

async fn socks_reply(client: &mut BufReader<UnixStream>, code: u8) -> io::Result<()> {
    client.write_all(&[5, code, 0, 1, 0, 0, 0, 0, 0, 0]).await
}

async fn reply(client: &mut BufReader<UnixStream>, status: u16, message: &str) -> io::Result<()> {
    let reason = match status {
        403 => "Forbidden",
        _ => "Bad Request",
    };
    let response = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\n\
         Connection: close\r\n\r\n{message}",
        message.len()
    );
    client.write_all(response.as_bytes()).await?;
    client.shutdown().await
}

/// Addresses to connect to. A name that only resolves to a local address is refused, as it
/// would reach the host itself; `localhost` and an IP written out are the user's choice, and
/// the gate has already decided on them.
async fn resolve(host: &str, port: u16) -> Result<Vec<SocketAddr>, String> {
    let host = host.trim_matches(['[', ']']);
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Ok(vec![SocketAddr::new(ip, port)]);
    }
    let addresses = lookup_host((host, port))
        .await
        .map_err(|error| format!("cannot resolve {host}: {error}"))?
        .collect::<Vec<_>>();
    let name = host.trim_end_matches('.').to_ascii_lowercase();
    if name == "localhost" || name.ends_with(".localhost") {
        return Ok(addresses);
    }
    let remote = addresses
        .into_iter()
        .filter(|address| !is_local(address.ip()))
        .collect::<Vec<_>>();
    match remote.is_empty() {
        true => Err(format!("{host} resolves to a local address only")),
        false => Ok(remote),
    }
}

fn is_local(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => ip.is_loopback() || ip.is_unspecified() || ip.is_link_local(),
        IpAddr::V6(ip) => {
            ip.is_loopback()
                || ip.is_unspecified()
                || (ip.segments()[0] & 0xffc0) == 0xfe80
                || ip.to_ipv4_mapped().is_some_and(|ip| is_local(ip.into()))
        }
    }
}

/// The request line and headers, up to and including the empty line; whatever follows stays in
/// the reader.
async fn read_head(client: &mut BufReader<UnixStream>) -> io::Result<String> {
    let mut head = Vec::new();
    loop {
        let before = head.len();
        if client.read_until(b'\n', &mut head).await? == 0 || head.len() > HEAD_LIMIT {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let line = &head[before..];
        if line == b"\r\n" || line == b"\n" {
            return Ok(String::from_utf8_lossy(&head).into_owned());
        }
    }
}

struct Request {
    method: String,
    target: String,
    version: String,
    headers: Vec<String>,
}

impl Request {
    fn parse(head: &str) -> Option<Self> {
        let mut lines = head.lines();
        let mut words = lines.next()?.split_whitespace();
        let (method, target, version) = (words.next()?, words.next()?, words.next()?);
        Some(Self {
            method: method.into(),
            target: target.into(),
            version: version.into(),
            headers: lines
                .take_while(|line| !line.is_empty())
                .map(str::to_string)
                .collect(),
        })
    }

    /// Host and port the request is for: the authority of a `CONNECT`, or of the absolute URL a
    /// proxy request carries.
    fn target(&self) -> Option<(String, u16)> {
        let connect = self.method.eq_ignore_ascii_case("CONNECT");
        let (authority, default) = match connect {
            true => (self.target.as_str(), 443),
            false => {
                let rest = self.target.strip_prefix("http://")?;
                (rest.split(['/', '?']).next()?, 80)
            }
        };
        let authority = authority
            .rsplit_once('@')
            .map_or(authority, |(_, host)| host);
        let (host, port) = match authority.strip_prefix('[') {
            Some(ipv6) => {
                let (host, rest) = ipv6.split_once(']')?;
                (host, rest.strip_prefix(':'))
            }
            None => match authority.split_once(':') {
                Some((host, port)) => (host, Some(port)),
                None => (authority, None),
            },
        };
        let port = port.map_or(Some(default), |port| port.parse().ok())?;
        (!host.is_empty()).then(|| (host.to_ascii_lowercase(), port))
    }

    /// The request as an origin server expects it. The connection is closed after one exchange,
    /// so that a client cannot reuse it for a host nobody checked.
    fn forward(&self) -> String {
        let rest = self.target.strip_prefix("http://").unwrap_or(&self.target);
        let path = rest.find(['/', '?']).map_or("/", |at| &rest[at..]);
        let path = match path.starts_with('?') {
            true => format!("/{path}"),
            false => path.to_string(),
        };
        let mut text = format!("{} {path} {}\r\n", self.method, self.version);
        for header in &self.headers {
            let name = header
                .split(':')
                .next()
                .unwrap_or_default()
                .to_ascii_lowercase();
            if !matches!(
                name.as_str(),
                "connection" | "proxy-connection" | "proxy-authorization" | "keep-alive"
            ) {
                text.push_str(header);
                text.push_str("\r\n");
            }
        }
        text.push_str("Connection: close\r\n\r\n");
        text
    }
}

#[cfg(test)]
mod tests {
    use tokio::net::TcpListener;

    use super::*;

    /// Allows `127.0.0.2` on any port and refuses the rest.
    struct Local;

    impl Gate for Local {
        fn check(&self, host: &str, port: u16) -> Verdict {
            match host {
                "127.0.0.2" => Verdict::Allow,
                _ => Verdict::Deny(format!("{host}:{port} is not allowed")),
            }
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
        let proxy = Proxy::new(Arc::new(Local));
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

        let blocked = proxy.blocked_since(0);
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
                .blocked_since(0)
                .iter()
                .any(|b| b.host == "github.com")
        );
    }

    #[test]
    fn proxy_targets_are_read_from_the_request() {
        let target = |line: &str| Request::parse(&format!("{line}\r\n\r\n")).unwrap().target();
        assert_eq!(
            target("CONNECT Example.com:8443 HTTP/1.1"),
            Some(("example.com".into(), 8443))
        );
        assert_eq!(
            target("GET http://user@a.org/x HTTP/1.1"),
            Some(("a.org".into(), 80))
        );
        assert_eq!(
            target("GET http://[::1]:8080/ HTTP/1.1"),
            Some(("::1".into(), 8080))
        );
        assert_eq!(target("GET /x HTTP/1.1"), None);
        assert_eq!(target("GET http://a.org:x/ HTTP/1.1"), None);
    }

    #[tokio::test]
    async fn a_name_that_resolves_to_this_machine_is_refused_but_localhost_is_not() {
        assert!(resolve("localhost", 80).await.is_ok());
        assert!(resolve("127.0.0.1", 80).await.is_ok());
        assert!(is_local("::ffff:127.0.0.1".parse().unwrap()));
        assert!(is_local("169.254.169.254".parse().unwrap()));
        assert!(!is_local("10.0.0.1".parse().unwrap()));
    }
}
