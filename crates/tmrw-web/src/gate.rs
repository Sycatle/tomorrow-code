//! Who may talk to the server: a `Host` that names this machine (or an allowed name, such as the
//! Tailscale one), and an `Origin`, when there is one, of that same host. A page of another site
//! cannot reach the daemon, nor can one that rebinds its own name to 127.0.0.1. No CORS at all.

use std::future::Future;
use std::pin::Pin;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::http::{HeaderMap, Method, header};

pub(crate) struct Gate {
    /// Lowercase host names, without port.
    hosts: Vec<String>,
    tailnet: Tailnet,
}

impl Gate {
    /// `localhost` and `127.0.0.1`, plus `allowed`, plus the Tailscale name of the machine.
    pub(crate) fn new(allowed: &[String], tailnet: Tailnet) -> Self {
        let mut hosts = vec!["localhost".to_owned(), "127.0.0.1".to_owned()];
        hosts.extend(
            allowed
                .iter()
                .map(|host| hostname(host.trim()).to_ascii_lowercase())
                .filter(|host| !host.is_empty()),
        );
        Self { hosts, tailnet }
    }

    /// A request whose `Host` is ours and whose `Origin`, required unless it reads, is the same
    /// host. One that came through the public Funnel is only let read a shared link
    /// (`/share/<token>`): nothing else is published.
    pub(crate) async fn admits(&self, method: &Method, path: &str, headers: &HeaderMap) -> bool {
        if headers.contains_key(crate::access::FUNNEL_HEADER)
            && !(path.starts_with("/share/") && matches!(*method, Method::GET | Method::HEAD))
        {
            return false;
        }
        let Some(host) = headers
            .get(header::HOST)
            .and_then(|value| value.to_str().ok())
            .map(hostname)
        else {
            return false;
        };
        if !self
            .hosts
            .iter()
            .any(|known| known.eq_ignore_ascii_case(host))
            && !self.tailnet.names(host).await
        {
            return false;
        }
        match headers.get(header::ORIGIN).map(|value| value.to_str()) {
            None => matches!(*method, Method::GET | Method::HEAD),
            Some(Ok(origin)) => origin
                .strip_prefix("http://")
                .or_else(|| origin.strip_prefix("https://"))
                .is_some_and(|authority| hostname(authority).eq_ignore_ascii_case(host)),
            Some(Err(_)) => false,
        }
    }
}

/// Reads the Tailscale name of the machine, `None` while Tailscale is down.
pub(crate) type Lookup = fn() -> Pin<Box<dyn Future<Output = Option<String>> + Send>>;

/// The Tailscale name of the machine. Tailscale may come up after the daemon: a host it does not
/// name has the name read again, at most once per [`Tailnet::REREAD`].
pub(crate) struct Tailnet {
    lookup: Lookup,
    reading: Mutex<Reading>,
}

struct Reading {
    /// Lowercase.
    name: Option<String>,
    at: Instant,
}

impl Tailnet {
    const REREAD: Duration = Duration::from_secs(10);

    /// Reads the name a first time.
    pub(crate) async fn read(lookup: Lookup) -> Self {
        let name = lookup().await;
        Self::new(name, lookup)
    }

    fn new(name: Option<String>, lookup: Lookup) -> Self {
        Self {
            lookup,
            reading: Mutex::new(Reading {
                name: name.map(|name| name.to_ascii_lowercase()),
                at: Instant::now(),
            }),
        }
    }

    /// Whether `host` is the Tailscale name, read again when it is not and the last reading is
    /// old enough.
    async fn names(&self, host: &str) -> bool {
        {
            let mut reading = self.reading.lock().unwrap_or_else(|e| e.into_inner());
            if reading
                .name
                .as_deref()
                .is_some_and(|name| name.eq_ignore_ascii_case(host))
            {
                return true;
            }
            if reading.at.elapsed() < Self::REREAD {
                return false;
            }
            reading.at = Instant::now();
        }
        let name = (self.lookup)().await.map(|name| name.to_ascii_lowercase());
        let named = name
            .as_deref()
            .is_some_and(|name| name.eq_ignore_ascii_case(host));
        self.reading.lock().unwrap_or_else(|e| e.into_inner()).name = name;
        named
    }
}

/// The host of an authority, without its port: `[::1]:80` gives `[::1]`, `a.ts.net:443` gives
/// `a.ts.net`.
fn hostname(authority: &str) -> &str {
    if authority.starts_with('[') {
        return authority
            .find(']')
            .map_or(authority, |end| &authority[..=end]);
    }
    match authority.rsplit_once(':') {
        Some((host, port)) if port.bytes().all(|byte| byte.is_ascii_digit()) => host,
        _ => authority,
    }
}

#[cfg(test)]
mod tests {
    use axum::http::HeaderValue;

    use super::*;

    fn down() -> Pin<Box<dyn Future<Output = Option<String>> + Send>> {
        Box::pin(async { None })
    }

    fn up() -> Pin<Box<dyn Future<Output = Option<String>> + Send>> {
        Box::pin(async { Some("Box.tail1.ts.net".to_owned()) })
    }

    /// A name last read long enough ago to be read again.
    fn stale(name: Option<&str>, lookup: Lookup) -> Tailnet {
        Tailnet {
            lookup,
            reading: Mutex::new(Reading {
                name: name.map(str::to_owned),
                at: Instant::now() - Tailnet::REREAD,
            }),
        }
    }

    fn headers(host: &'static str, origin: Option<&'static str>) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_static(host));
        if let Some(origin) = origin {
            headers.insert(header::ORIGIN, HeaderValue::from_static(origin));
        }
        headers
    }

    #[tokio::test]
    async fn local_and_allowed_hosts_pass() {
        let gate = Gate::new(&["box.tail1.ts.net".to_owned()], Tailnet::new(None, down));
        assert!(
            gate.admits(&Method::GET, "/", &headers("127.0.0.1:7420", None))
                .await
        );
        assert!(
            gate.admits(&Method::GET, "/", &headers("localhost:7420", None))
                .await
        );
        assert!(
            gate.admits(
                &Method::POST,
                "/",
                &headers("box.tail1.ts.net", Some("https://box.tail1.ts.net"))
            )
            .await
        );
    }

    #[tokio::test]
    async fn foreign_host_or_origin_is_refused() {
        let gate = Gate::new(&[], stale(None, down));
        assert!(
            !gate
                .admits(&Method::GET, "/", &headers("evil.example:7420", None))
                .await
        );
        assert!(
            !gate
                .admits(
                    &Method::POST,
                    "/",
                    &headers("127.0.0.1:7420", Some("https://evil.example"))
                )
                .await
        );
        assert!(
            !gate
                .admits(&Method::POST, "/", &headers("127.0.0.1:7420", None))
                .await
        );
        assert!(
            !gate
                .admits(&Method::GET, "/", &headers("127.0.0.1:7420", Some("null")))
                .await
        );
        assert!(!gate.admits(&Method::GET, "/", &HeaderMap::new()).await);
    }

    #[tokio::test]
    async fn the_funnel_reads_shared_links_only() {
        let gate = Gate::new(&[], Tailnet::new(Some("box.tail1.ts.net".to_owned()), down));
        let mut funnel = headers("box.tail1.ts.net:8443", None);
        funnel.insert(crate::access::FUNNEL_HEADER, HeaderValue::from_static("?1"));
        assert!(gate.admits(&Method::GET, "/share/abc", &funnel).await);
        assert!(!gate.admits(&Method::POST, "/share/abc", &funnel).await);
        assert!(!gate.admits(&Method::GET, "/", &funnel).await);
        assert!(!gate.admits(&Method::GET, "/api/snapshot", &funnel).await);
    }

    #[tokio::test]
    async fn the_tailscale_name_is_read_again_when_tailscale_comes_up_later() {
        let gate = Gate::new(&[], stale(None, up));
        let tailnet = headers("box.tail1.ts.net", Some("https://box.tail1.ts.net"));
        assert!(gate.admits(&Method::POST, "/", &tailnet).await);
        assert!(
            !gate
                .admits(&Method::GET, "/", &headers("evil.example", None))
                .await
        );

        let fresh = Gate::new(&[], Tailnet::new(None, up));
        assert!(
            !fresh
                .admits(&Method::GET, "/", &headers("box.tail1.ts.net", None))
                .await,
            "a fresh reading is not read again"
        );
    }
}
