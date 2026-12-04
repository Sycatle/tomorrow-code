//! Who may talk to the server: a `Host` that names this machine (or an allowed name, such as the
//! Tailscale one), and an `Origin`, when there is one, of that same host. A page of another site
//! cannot reach the daemon, nor can one that rebinds its own name to 127.0.0.1. No CORS at all.

use axum::http::{HeaderMap, Method, header};

pub(crate) struct Gate {
    /// Lowercase host names, without port.
    hosts: Vec<String>,
}

impl Gate {
    /// `localhost` and `127.0.0.1`, plus `allowed`.
    pub(crate) fn new(allowed: &[String], tailnet: Option<&str>) -> Self {
        let mut hosts = vec!["localhost".to_owned(), "127.0.0.1".to_owned()];
        hosts.extend(
            allowed
                .iter()
                .map(|host| hostname(host.trim()).to_ascii_lowercase())
                .filter(|host| !host.is_empty()),
        );
        hosts.extend(tailnet.map(str::to_ascii_lowercase));
        Self { hosts }
    }

    /// A request whose `Host` is ours and whose `Origin`, required unless it reads, is the same
    /// host. One that came through the public Funnel is only let read a shared link
    /// (`/share/<token>`): nothing else is published.
    pub(crate) fn admits(&self, method: &Method, path: &str, headers: &HeaderMap) -> bool {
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

    fn headers(host: &'static str, origin: Option<&'static str>) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_static(host));
        if let Some(origin) = origin {
            headers.insert(header::ORIGIN, HeaderValue::from_static(origin));
        }
        headers
    }

    #[test]
    fn local_and_allowed_hosts_pass() {
        let gate = Gate::new(&["box.tail1.ts.net".to_owned()], None);
        assert!(gate.admits(&Method::GET, "/", &headers("127.0.0.1:7420", None)));
        assert!(gate.admits(&Method::GET, "/", &headers("localhost:7420", None)));
        assert!(gate.admits(
            &Method::POST,
            "/",
            &headers("box.tail1.ts.net", Some("https://box.tail1.ts.net"))
        ));
    }

    #[test]
    fn foreign_host_or_origin_is_refused() {
        let gate = Gate::new(&[], None);
        assert!(!gate.admits(&Method::GET, "/", &headers("evil.example:7420", None)));
        assert!(!gate.admits(
            &Method::POST,
            "/",
            &headers("127.0.0.1:7420", Some("https://evil.example"))
        ));
        assert!(!gate.admits(&Method::POST, "/", &headers("127.0.0.1:7420", None)));
        assert!(!gate.admits(&Method::GET, "/", &headers("127.0.0.1:7420", Some("null"))));
        assert!(!gate.admits(&Method::GET, "/", &HeaderMap::new()));
    }

    #[test]
    fn the_funnel_reads_shared_links_only() {
        let gate = Gate::new(&[], Some("box.tail1.ts.net"));
        let mut funnel = headers("box.tail1.ts.net:8443", None);
        funnel.insert(
            crate::access::FUNNEL_HEADER,
            HeaderValue::from_static("?1"),
        );
        assert!(gate.admits(&Method::GET, "/share/abc", &funnel));
        assert!(!gate.admits(&Method::POST, "/share/abc", &funnel));
        assert!(!gate.admits(&Method::GET, "/", &funnel));
        assert!(!gate.admits(&Method::GET, "/api/snapshot", &funnel));
    }
}
