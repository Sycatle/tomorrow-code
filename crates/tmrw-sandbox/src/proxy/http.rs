//! HTTP proxy requests and `CONNECT`.

use std::io;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
use tokio::time::timeout;

use super::tls::Admission;
use super::upstream::Upstream;
use super::{Client, HEAD_LIMIT, IO_TIMEOUT};

pub(super) async fn serve(upstream: &Upstream, mut client: Client) -> io::Result<()> {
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
    let connect = request.method.eq_ignore_ascii_case("CONNECT");
    let admission = match connect {
        true => upstream.admit(&host),
        false => Admission::Opaque,
    };
    if matches!(admission, Admission::Full) {
        return too_many_tunnels(&mut client).await;
    }
    let stream = match upstream.open(&host, port).await {
        Ok(stream) => stream,
        Err(error) => {
            let message = format!("tmrw sandbox: connection to {host}:{port} refused: {error}");
            return reply(&mut client, 403, &message).await;
        }
    };
    if connect {
        client
            .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
            .await?;
        return upstream.tunnel(&host, admission, client, stream).await;
    }
    upstream
        .plain(&host, request.forward(), client, stream)
        .await
}

/// Claude Code's answer past `maxTunnels`.
async fn too_many_tunnels(client: &mut Client) -> io::Result<()> {
    let message = "tmrw sandbox: too many TLS-terminated tunnels are open";
    let response = format!(
        "HTTP/1.1 503 Service Unavailable\r\nX-Proxy-Error: too-many-tunnels\r\n\
         Content-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{message}",
        message.len()
    );
    client.write_all(response.as_bytes()).await?;
    client.shutdown().await
}

async fn reply(client: &mut Client, status: u16, message: &str) -> io::Result<()> {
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

/// The request line and headers, up to and including the empty line; whatever follows stays in
/// the reader.
async fn read_head(client: &mut Client) -> io::Result<String> {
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
    use super::*;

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
}
