//! `type: "http"`: the event's JSON is POSTed to a URL, and the response body answers as the
//! stdout of a command does.

use std::sync::OnceLock;

use futures::future::BoxFuture;

use crate::handler::{Call, Handler, Launch, Response};

/// What is read of a response body: more than any answer the protocol reads.
const KEPT_BYTES: usize = 1 << 20;

#[derive(Debug)]
pub(crate) struct HttpHook {
    url: String,
    headers: Vec<(String, String)>,
    /// `allowedEnvVars`: the variables its header values may read.
    allowed_env: Vec<String>,
}

impl HttpHook {
    /// Asks the sandbox's gate about the hook's host and port, as its proxy does for a command.
    async fn allowed(gate: &dyn tmrw_sandbox::Gate, url: &str) -> Result<(), String> {
        let parsed = reqwest::Url::parse(url).map_err(|error| format!("{url}: {error}"))?;
        let host = parsed.host_str().unwrap_or_default();
        let port = parsed.port_or_known_default().unwrap_or(80);
        match gate.check(host, port).await {
            tmrw_sandbox::Verdict::Allow => Ok(()),
            tmrw_sandbox::Verdict::Deny(reason) => Err(format!(
                "the sandbox does not allow {host}:{port}: {reason}"
            )),
        }
    }

    pub(crate) fn new(
        url: String,
        headers: Vec<(String, String)>,
        allowed_env: Vec<String>,
    ) -> Self {
        Self {
            url,
            headers,
            allowed_env,
        }
    }

    /// `$NAME` and `${NAME}` of `value`, where `NAME` is upper case, replaced by the variable
    /// when both the hook and the settings allow it and it is no credential of tmrw's, by
    /// nothing otherwise. Line breaks and NULs go: a value cannot add a header.
    fn interpolate(&self, value: &str, launch: &Launch) -> String {
        let allowed = |name: &str| {
            self.allowed_env.iter().any(|allowed| allowed == name)
                && launch
                    .http_env
                    .as_ref()
                    .is_none_or(|list| list.iter().any(|allowed| allowed == name))
        };
        let mut out = String::new();
        let mut rest = value;
        while let Some(at) = rest.find('$') {
            out.push_str(&rest[..at]);
            let after = &rest[at + 1..];
            let (name, used) = match after.strip_prefix('{') {
                Some(braced) => match braced.find('}') {
                    Some(end) if is_name(&braced[..end]) => (&braced[..end], end + 2),
                    _ => ("", 0),
                },
                None => {
                    let end = after
                        .find(|c: char| !(c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_'))
                        .unwrap_or(after.len());
                    (&after[..end], end)
                }
            };
            if !is_name(name) {
                out.push('$');
                rest = after;
                continue;
            }
            if !allowed(name) {
                tracing::warn!(
                    "Hooks: env var ${name} not in allowedEnvVars, skipping interpolation"
                );
            } else if CREDENTIALS.contains(&name) {
                tracing::warn!(
                    "Hooks: env var ${name} is a credential and is not interpolated into an HTTP \
                     hook header"
                );
            } else {
                out.push_str(&std::env::var(name).unwrap_or_default());
            }
            rest = &after[used..];
        }
        out.push_str(rest);
        out.replace(['\r', '\n', '\0'], "")
    }
}

/// The credentials tmrw reads itself, which no hook header gets.
const CREDENTIALS: [&str; 11] = [
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "OPENAI_API_KEY",
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "DEEPSEEK_API_KEY",
    "MISTRAL_API_KEY",
    "OPENROUTER_API_KEY",
    "GROQ_API_KEY",
    "XAI_API_KEY",
];

/// The headers a hook may not set: the request frames its body itself.
const FRAMING: [&str; 2] = ["content-length", "transfer-encoding"];

/// A variable name as Claude Code reads one: upper case letters, digits and `_`, not starting
/// with a digit.
fn is_name(name: &str) -> bool {
    name.chars()
        .next()
        .is_some_and(|c| c.is_ascii_uppercase() || c == '_')
        && name
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}

/// One client for every HTTP hook of the process.
fn client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    // A redirect is no 2xx: following it would send the event and the headers past
    // `allowedHttpHookUrls`.
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap_or_default()
    })
}

/// Whether `url` matches `pattern`, where `*` stands for any run of characters.
fn matches(pattern: &str, url: &str) -> bool {
    let mut parts = pattern.split('*');
    let first = parts.next().unwrap_or_default();
    let Some(mut rest) = url.strip_prefix(first) else {
        return false;
    };
    let parts = parts.collect::<Vec<_>>();
    let Some((last, middle)) = parts.split_last() else {
        return rest.is_empty();
    };
    for part in middle {
        match rest.find(part) {
            Some(at) => rest = &rest[at + part.len()..],
            None => return false,
        }
    }
    rest.ends_with(last)
}

impl Handler for HttpHook {
    fn label(&self) -> &str {
        &self.url
    }

    fn key(&self) -> String {
        format!("http\0{}", self.url)
    }

    /// `allowedHttpHookUrls`, when set, keeps the hook from a URL it does not list.
    fn runs(&self, _event: crate::event::HookEvent, launch: &Launch) -> bool {
        launch
            .http_urls
            .as_ref()
            .is_none_or(|patterns| patterns.iter().any(|pattern| matches(pattern, &self.url)))
    }

    fn run<'a>(&'a self, call: Call<'a>, launch: &'a Launch) -> BoxFuture<'a, Response> {
        let input = call.input;
        Box::pin(async move {
            if let Some(gate) = &launch.network {
                if let Err(reason) = Self::allowed(gate.as_ref(), &self.url).await {
                    return Response::Failed(reason);
                }
            }
            let mut request = client()
                .post(&self.url)
                .header("content-type", "application/json")
                .body(input.to_owned());
            for (name, value) in &self.headers {
                if FRAMING.contains(&name.trim().to_ascii_lowercase().as_str()) {
                    tracing::warn!("Hooks: HTTP hook header {} ignored", name.trim());
                    continue;
                }
                request = request.header(name, self.interpolate(value, launch));
            }
            let mut response = match request.send().await {
                Ok(response) => response,
                Err(error) => return Response::Failed(format!("{}: {error}", self.url)),
            };
            let status = response.status();
            if !status.is_success() {
                return Response::Failed(format!("{} answered HTTP {status}", self.url));
            }
            let mut body = Vec::new();
            loop {
                match response.chunk().await {
                    Ok(Some(chunk)) => {
                        let room = KEPT_BYTES.saturating_sub(body.len());
                        body.extend_from_slice(&chunk[..chunk.len().min(room)]);
                    }
                    Ok(None) => break,
                    Err(error) => return Response::Failed(format!("{}: {error}", self.url)),
                }
            }
            let body = String::from_utf8_lossy(&body).into_owned();
            let object = body.trim().starts_with('{')
                && serde_json::from_str::<serde_json::Value>(&body).is_ok_and(|v| v.is_object());
            match body.trim().is_empty() || object {
                true => Response::Exited {
                    code: Some(0),
                    stdout: body,
                    stderr: String::new(),
                },
                false => Response::Failed(format!(
                    "{} answered a body that is not a JSON object",
                    self.url
                )),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn launch(http_env: Option<Vec<String>>) -> Launch {
        Launch {
            cwd: std::env::temp_dir(),
            env: Vec::new(),
            http_urls: None,
            http_env,
            judge: None,
            mcp: None,
            network: None,
        }
    }

    #[test]
    fn headers_read_only_upper_case_variables_both_lists_allow_and_no_credential() {
        let path = std::env::var("PATH").unwrap();
        let hook = HttpHook::new(
            "u".into(),
            Vec::new(),
            vec!["PATH".into(), "HOME".into(), "ANTHROPIC_API_KEY".into()],
        );
        assert_eq!(
            hook.interpolate("a $PATH ${PATH} $USER $ $1 $foo", &launch(None)),
            format!("a {path} {path}  $ $1 $foo")
        );
        assert_eq!(
            hook.interpolate("k=$ANTHROPIC_API_KEY", &launch(None)),
            "k="
        );
        let narrowed = launch(Some(vec!["HOME".into()]));
        assert_eq!(hook.interpolate("Bearer $PATH", &narrowed), "Bearer ");
        assert_eq!(
            hook.interpolate("a\r\nX-Evil: 1", &launch(None)),
            "aX-Evil: 1"
        );
    }

    #[test]
    fn url_patterns_take_a_star_for_any_run() {
        assert!(matches(
            "https://hooks.example.com/*",
            "https://hooks.example.com/a/b"
        ));
        assert!(matches(
            "https://*.example.com/x",
            "https://a.example.com/x"
        ));
        assert!(!matches(
            "https://hooks.example.com/*",
            "https://evil.com/hooks.example.com/"
        ));
        assert!(matches(
            "http://localhost:8080/hook",
            "http://localhost:8080/hook"
        ));
        assert!(!matches(
            "http://localhost:8080/hook",
            "http://localhost:8080/hook2"
        ));
    }
}
