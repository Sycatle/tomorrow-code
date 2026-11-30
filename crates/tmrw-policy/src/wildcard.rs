//! The `*` filter shared by command rules, tool names, domains and parameters.

/// Whether the pattern holds an unescaped `*`.
pub(crate) fn has_wildcard(pattern: &str) -> bool {
    split_wildcards(pattern).len() > 1
}

/// The pattern with its escapes removed: `\*` is a star and `\\` a backslash.
pub(crate) fn unescape(pattern: &str) -> String {
    split_wildcards(pattern).concat()
}

/// Literal parts around the unescaped `*`; `\*` is a literal star and `\\` a backslash.
fn split_wildcards(pattern: &str) -> Vec<String> {
    let mut parts = vec![String::new()];
    let mut chars = pattern.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '*' => parts.push(String::new()),
            '\\' => match chars.next() {
                Some(next @ ('*' | '\\')) => parts.last_mut().expect("never empty").push(next),
                Some(next) => {
                    let part = parts.last_mut().expect("never empty");
                    part.push('\\');
                    part.push(next);
                }
                None => parts.last_mut().expect("never empty").push('\\'),
            },
            _ => parts.last_mut().expect("never empty").push(ch),
        }
    }
    parts
}

/// `*` matches any text, anything else must match as written.
pub(crate) fn wildcard(pattern: &str, text: &str) -> bool {
    let parts = split_wildcards(pattern);
    let last = parts.len() - 1;
    let Some(mut rest) = text.strip_prefix(parts[0].as_str()) else {
        return false;
    };
    if last == 0 {
        return rest.is_empty();
    }
    for part in &parts[1..last] {
        match rest.find(part.as_str()) {
            Some(at) => rest = &rest[at + part.len()..],
            None => return false,
        }
    }
    rest.ends_with(parts[last].as_str())
}
