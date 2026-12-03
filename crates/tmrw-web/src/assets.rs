//! The front, embedded in the binary compressed in brotli and served from static memory: hashed
//! files for a year, the shell by `ETag`, `index.html` for every unknown path. A client without
//! `br` gets the file decompressed; nothing is compressed on the fly.

use std::io::Read as _;

use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};

/// One built file.
pub(crate) struct Asset {
    /// Relative to the root of the front, without a leading `/`.
    path: &'static str,
    mime: &'static str,
    /// Quoted, as the header carries it.
    etag: &'static str,
    /// Its name carries the hash of its content.
    immutable: bool,
    brotli: &'static [u8],
}

impl Asset {
    #[allow(
        dead_code,
        reason = "called by the table of the built front, empty without it"
    )]
    const fn new(
        path: &'static str,
        mime: &'static str,
        etag: &'static str,
        immutable: bool,
        brotli: &'static [u8],
    ) -> Self {
        Self {
            path,
            mime,
            etag,
            immutable,
            brotli,
        }
    }

    fn respond(&self, request: &HeaderMap) -> Response {
        let fresh = request
            .get(header::IF_NONE_MATCH)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|tags| tags.split(',').any(|tag| tag.trim() == self.etag));
        let cache = if self.immutable {
            "public, max-age=31536000, immutable"
        } else {
            "no-cache"
        };
        let mut headers = HeaderMap::new();
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
        headers.insert(header::ETAG, HeaderValue::from_static(self.etag));
        headers.insert(header::VARY, HeaderValue::from_static("accept-encoding"));
        if fresh {
            return (StatusCode::NOT_MODIFIED, headers).into_response();
        }
        headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(self.mime));
        if accepts_brotli(request) {
            headers.insert(header::CONTENT_ENCODING, HeaderValue::from_static("br"));
            return (headers, self.brotli).into_response();
        }
        let mut raw = Vec::new();
        match brotli_decompressor::Decompressor::new(self.brotli, 4096).read_to_end(&mut raw) {
            Ok(_) => (headers, raw).into_response(),
            Err(error) => {
                tracing::error!(path = self.path, %error, "embedded file does not decompress");
                StatusCode::INTERNAL_SERVER_ERROR.into_response()
            }
        }
    }
}

/// `br` in `Accept-Encoding`, not refused by `q=0`.
fn accepts_brotli(request: &HeaderMap) -> bool {
    request
        .get_all(header::ACCEPT_ENCODING)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|coding| {
            let mut parts = coding.split(';').map(str::trim);
            parts.next() == Some("br")
                && !parts.any(|param| {
                    param
                        .strip_prefix("q=")
                        .and_then(|q| q.trim().parse::<f32>().ok())
                        == Some(0.0)
                })
        })
}

/// The files of the built front, sorted by path; empty when the binary was built without it.
pub(crate) struct Front {
    files: &'static [Asset],
}

static EMBEDDED: &[Asset] = include!(concat!(env!("OUT_DIR"), "/front.rs"));

/// What every page says when the front is not in the binary.
const UNBUILT: &str = "<!doctype html>\n<html lang=\"en\"><head><meta charset=\"utf-8\">\
<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"><title>tmrw</title>\
<style>body{font:16px/1.5 system-ui,sans-serif;max-width:40rem;margin:4rem auto;padding:0 1rem}\
code,pre{font-family:ui-monospace,monospace}pre{padding:1rem;border-radius:.5rem;background:#8881}</style>\
</head><body><h1>The web client is not built in</h1>\
<p>This tmrw was built without its front. Build it with Node and pnpm, then build tmrw with the \
<code>web</code> feature:</p>\
<pre>pnpm -C web/app install\npnpm -C web/app build\ncargo build --release -p tmrw --features web</pre>\
<p>The API under <code>/api</code> answers anyway.</p></body></html>\n";

impl Front {
    pub(crate) fn embedded() -> Self {
        Self { files: EMBEDDED }
    }

    /// The file at `path`, else the shell, which routes on the client.
    pub(crate) fn respond(&self, path: &str, request: &HeaderMap) -> Response {
        let path = path.trim_start_matches('/');
        let found = self.find(path).or_else(|| self.find("index.html"));
        match found {
            Some(asset) => asset.respond(request),
            None => (
                [
                    (header::CONTENT_TYPE, "text/html; charset=utf-8"),
                    (header::CACHE_CONTROL, "no-store"),
                ],
                UNBUILT,
            )
                .into_response(),
        }
    }

    fn find(&self, path: &str) -> Option<&'static Asset> {
        let path = if path.is_empty() { "index.html" } else { path };
        let files: &'static [Asset] = self.files;
        files
            .binary_search_by(|asset| asset.path.cmp(path))
            .ok()
            .map(|index| &files[index])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn brotli_is_accepted_unless_refused() {
        let with = |value: &'static str| {
            let mut headers = HeaderMap::new();
            headers.insert(header::ACCEPT_ENCODING, HeaderValue::from_static(value));
            accepts_brotli(&headers)
        };
        assert!(with("gzip, deflate, br, zstd"));
        assert!(with("br;q=0.5"));
        assert!(!with("br;q=0"));
        assert!(!with("gzip"));
        assert!(!accepts_brotli(&HeaderMap::new()));
    }
}
