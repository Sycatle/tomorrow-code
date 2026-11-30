//! `WebFetch(domain:...)` rules, and the domain lists of the sandbox.

use crate::wildcard::wildcard;

/// Lower-cased host of a URL, without port, user info or trailing dot.
pub(crate) fn host(url: &str) -> Option<String> {
    let rest = url
        .trim()
        .split_once("://")
        .map_or(url.trim(), |(_, rest)| rest);
    let authority = rest.split(['/', '?', '#']).next()?;
    let authority = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let host = match authority.strip_prefix('[') {
        Some(ipv6) => ipv6.split(']').next()?,
        None => authority.split(':').next()?,
    };
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    (!host.is_empty()).then_some(host)
}

/// `*` alone matches every domain, a leading `*.` every subdomain at any depth (not the domain
/// itself), and any other `*` only the text between two dots.
pub(crate) fn domain_matches(pattern: &str, host: &str) -> bool {
    let pattern = pattern.trim().trim_end_matches('.').to_ascii_lowercase();
    if pattern == "*" {
        return true;
    }
    if let Some(suffix) = pattern.strip_prefix("*.") {
        return host.len() > suffix.len() + 1
            && host.ends_with(suffix)
            && host[..host.len() - suffix.len()].ends_with('.');
    }
    let (pattern, host) = (pattern.split('.').collect::<Vec<_>>(), host.split('.'));
    pattern.len() == host.clone().count()
        && pattern
            .iter()
            .zip(host)
            .all(|(pattern, label)| wildcard(pattern, label))
}

/// The port an entry of a domain list is bound to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EntryPort {
    Any,
    Exact(u16),
    /// The entry names a port that is not a number: it matches no connection.
    Unmatchable,
}

/// An entry of `allowedDomains` or `deniedDomains`: a domain, wildcard or IP literal, with an
/// optional `:port`. An IPv6 address is written in brackets to carry a port.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DomainEntry {
    pattern: String,
    port: EntryPort,
    bracketed: bool,
}

impl DomainEntry {
    pub(crate) fn parse(entry: &str) -> Self {
        let entry = entry.trim();
        let (pattern, port, bracketed) = match entry.strip_prefix('[') {
            Some(rest) => match rest.split_once(']') {
                Some((address, tail)) => (address, tail.strip_prefix(':'), true),
                None => (entry, None, false),
            },
            None => match entry.split_once(':') {
                // More than one colon without brackets is an address, not a port.
                Some((name, port)) if !port.contains(':') => (name, Some(port), false),
                _ => (entry, None, false),
            },
        };
        let port = match port {
            None => EntryPort::Any,
            Some(port) => port
                .parse::<u16>()
                .map_or(EntryPort::Unmatchable, EntryPort::Exact),
        };
        Self {
            pattern: pattern.to_string(),
            port,
            bracketed,
        }
    }

    /// The entry covers this host and port.
    pub(crate) fn matches(&self, host: &str, port: u16) -> bool {
        let port_ok = match self.port {
            EntryPort::Any => true,
            EntryPort::Exact(expected) => expected == port,
            EntryPort::Unmatchable => false,
        };
        port_ok && domain_matches(&self.pattern, host)
    }

    /// The host as the `blocked_domains` of a search API writes it: lower-case, without port or
    /// `*.` (a subdomain is always included). `None` for what the API cannot express: a bracketed
    /// or other address, an empty host or a wildcard in the middle.
    pub(crate) fn blocked_search_host(&self) -> Option<String> {
        if self.bracketed {
            return None;
        }
        let host = self.pattern.to_ascii_lowercase();
        let host = host
            .strip_prefix("*.")
            .unwrap_or(&host)
            .trim_end_matches('.');
        (!host.is_empty() && !host.contains(['*', '[', ':'])).then(|| host.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts_are_extracted_from_urls() {
        assert_eq!(
            host("https://Example.com/a?b#c").as_deref(),
            Some("example.com")
        );
        assert_eq!(
            host("http://example.com:8080/").as_deref(),
            Some("example.com")
        );
        assert_eq!(
            host("https://user:pw@example.com./x").as_deref(),
            Some("example.com")
        );
        assert_eq!(host("https://[::1]:80/x").as_deref(), Some("::1"));
        assert_eq!(host("example.com/docs").as_deref(), Some("example.com"));
        assert_eq!(
            host("https://example.com@evil.com/").as_deref(),
            Some("evil.com")
        );
        assert_eq!(host("https:///x"), None);
        assert_eq!(host(""), None);
    }

    #[test]
    fn domain_entries_match_a_host_and_an_optional_port() {
        let matches =
            |entry: &str, host: &str, port: u16| DomainEntry::parse(entry).matches(host, port);
        assert!(matches("github.com", "github.com", 443));
        assert!(matches("github.com:443", "github.com", 443));
        assert!(!matches("github.com:443", "github.com", 80));
        assert!(matches("*.npmjs.org", "registry.npmjs.org", 443));
        assert!(!matches("*.npmjs.org", "npmjs.org", 443));
        assert!(matches("[::1]", "::1", 80));
        assert!(matches("[::1]:443", "::1", 443));
        assert!(!matches("[::1]:443", "::1", 80));
        assert!(matches("127.0.0.2", "127.0.0.2", 8080));
        // A port that is not a number matches no connection.
        assert!(!matches("github.com:https", "github.com", 443));
    }

    #[test]
    fn search_hosts_leave_out_what_the_api_cannot_express() {
        let host = |entry: &str| DomainEntry::parse(entry).blocked_search_host();
        assert_eq!(host(" *.Evil.com:443 ").as_deref(), Some("evil.com"));
        assert_eq!(host("bad.io.").as_deref(), Some("bad.io"));
        assert_eq!(host("[::1]:443"), None);
        assert_eq!(host("[abc]"), None);
        assert_eq!(host("::1"), None);
        assert_eq!(host("api-*.example.com"), None);
        assert_eq!(host(""), None);
    }

    #[test]
    fn domains_match_like_claude_code() {
        assert!(domain_matches("example.com", "example.com"));
        assert!(domain_matches("Example.com.", "example.com"));
        assert!(!domain_matches("example.com", "api.example.com"));
        assert!(domain_matches("*.example.com", "api.example.com"));
        assert!(domain_matches("*.example.com", "a.b.example.com"));
        assert!(!domain_matches("*.example.com", "example.com"));
        assert!(!domain_matches("*.example.com", "badexample.com"));
        assert!(domain_matches("*", "anything.org"));
        assert!(domain_matches("example.*", "example.org"));
        assert!(!domain_matches("example.*", "example.evil.com"));
        assert!(domain_matches("api-*.example.com", "api-v2.example.com"));
    }
}
