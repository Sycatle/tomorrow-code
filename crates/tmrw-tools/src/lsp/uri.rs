//! `file://` URIs: those tmrw sends for a path, and the paths of those a server answers with,
//! shown as Claude Code shows them.

use std::path::{Component, Path};

/// The URI of the absolute `path`, percent-encoded as a URL would be.
pub(super) fn from_path(path: &Path) -> String {
    let mut uri = String::from("file://");
    for byte in path.to_string_lossy().bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' => uri.push(char::from(byte)),
            b'-' | b'.' | b'_' | b'~' | b'/' | b'!' | b'$' | b'&' | b'\'' | b'(' | b')' => {
                uri.push(char::from(byte));
            }
            b'*' | b'+' | b',' | b';' | b'=' | b':' | b'@' => uri.push(char::from(byte)),
            _ => uri.push_str(&format!("%{byte:02X}")),
        }
    }
    uri
}

/// The path a URI names: `file://` taken off, the drive of a Windows path freed of its slash,
/// and the escapes decoded (kept as written when they are not UTF-8).
pub(super) fn to_path(uri: &str) -> String {
    let mut path = uri.strip_prefix("file://").unwrap_or(uri);
    let bytes = path.as_bytes();
    if bytes.len() > 2 && bytes[0] == b'/' && bytes[1].is_ascii_alphabetic() && bytes[2] == b':' {
        path = &path[1..];
    }
    decode(path).unwrap_or_else(|| path.to_owned())
}

/// The path of `uri` as Claude Code prints it: relative to `cwd` when that is shorter and does
/// not climb two folders or more, else absolute; `/` as separator.
pub(super) fn display(uri: &str, cwd: &Path) -> String {
    let path = to_path(uri);
    if let Some(relative) = relative(cwd, Path::new(&path))
        && relative.len() < path.len()
        && !relative.starts_with("../../")
    {
        return relative;
    }
    path.replace('\\', "/")
}

/// `path` from `from`, as Node's `path.relative` gives it; `None` unless both are absolute.
fn relative(from: &Path, path: &Path) -> Option<String> {
    if !from.is_absolute() || !path.is_absolute() {
        return None;
    }
    let parts = |path: &Path| {
        path.components()
            .filter_map(|part| match part {
                Component::Normal(name) => Some(name.to_string_lossy().into_owned()),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let (from, to) = (parts(from), parts(path));
    let shared = from.iter().zip(&to).take_while(|(a, b)| a == b).count();
    let up = std::iter::repeat_n("..".to_owned(), from.len() - shared);
    Some(
        up.chain(to[shared..].iter().cloned())
            .collect::<Vec<_>>()
            .join("/"),
    )
}

fn decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] == b'%' {
            let hex = text.get(at + 1..at + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            at += 3;
        } else {
            out.push(bytes[at]);
            at += 1;
        }
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_goes_to_a_uri_and_back() {
        let path = Path::new("/work/my app/src/é#1.rs");
        let uri = from_path(path);
        assert_eq!(uri, "file:///work/my%20app/src/%C3%A9%231.rs");
        assert_eq!(to_path(&uri), "/work/my app/src/é#1.rs");
        assert_eq!(to_path("file:///C:/x/a.rs"), "C:/x/a.rs");
        assert_eq!(to_path("file:///bad%zz"), "/bad%zz");
    }

    #[test]
    fn a_path_is_shown_relative_unless_it_climbs_two_folders() {
        let cwd = Path::new("/work/app");
        assert_eq!(display("file:///work/app/src/a.rs", cwd), "src/a.rs");
        assert_eq!(display("file:///work/lib/b.rs", cwd), "../lib/b.rs");
        assert_eq!(display("file:///usr/lib/c.rs", cwd), "/usr/lib/c.rs");
        assert_eq!(display("file:///w", cwd), "/w");
    }
}
