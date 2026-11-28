//! `WebFetch(domain:...)` rules.

/// Lower-cased host of a URL, without port, user info or trailing dot.
pub fn host(url: &str) -> Option<String> {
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
pub fn domain_matches(pattern: &str, host: &str) -> bool {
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
            .all(|(pattern, label)| crate::bash::wildcard(pattern, label))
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
