//! Native Anthropic Messages client: SSE streaming, OAuth subscription auth, API-key fallback.

use crate::auth::{self, AuthStore, OAuthEndpoints, OAuthTokens, StoredCredential, TokenFile};
use crate::secret::Secret;
use crate::sse::{Decoder, SseParser, WireError};
use crate::{
    ContentBlock, ErrorKind, Message, Provider, ProviderError, Request, Role, StreamEvent,
};
use futures::StreamExt;
use futures::stream::{self, BoxStream};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::VecDeque;
use std::error::Error;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

/// Claude Code version the subscription endpoint expects to see.
const CLI_VERSION: &str = "2.1.280";
pub(crate) const USER_AGENT: &str = "claude-cli/2.1.280 (external, sdk-cli)";
/// Subscription requests must open the system prompt with this exact identity block.
const IDENTITY: &str = "You are Claude Code, Anthropic's official CLI for Claude.";
const OAUTH_BETAS: &str = "claude-code-20250219,oauth-2025-04-20,interleaved-thinking-2025-05-14";
const BILLING_SALT: &str = "59cf53e54c78";
/// Refresh only when the token expires within this long before the access token expires.
const REFRESH_MARGIN_MS: u64 = 60_000;
/// Substrings of a 401/403 message that mean "this client may not use the subscription", as
/// opposed to a bad credential.
const UNAUTHORIZED_CLIENT_MARKERS: [&str; 4] = [
    "unauthorized_client",
    "unauthorized client",
    "only authorized for use with claude code",
    "oauth authentication is currently not supported",
];

/// Where the Claude subscription login is looked up, in order: tmrw's own auth file (a login or
/// an opted-in API key), the fork's `auth.json`, then Claude Code's `.credentials.json`.
/// `ANTHROPIC_API_KEY` is deliberately never read.
#[derive(Debug, Clone)]
pub struct AnthropicConfig {
    pub base_url: String,
    pub oauth: OAuthEndpoints,
    pub tmrw_auth: AuthStore,
    pub fork_auth_path: PathBuf,
    pub claude_credentials_path: PathBuf,
}

impl Default for AnthropicConfig {
    fn default() -> Self {
        Self {
            base_url: "https://api.anthropic.com".into(),
            oauth: OAuthEndpoints::default(),
            tmrw_auth: AuthStore::new(AuthStore::default_path()),
            fork_auth_path: auth::fork_auth_path(),
            claude_credentials_path: auth::claude_credentials_path(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct AnthropicProvider {
    inner: Arc<Inner>,
}

#[derive(Debug)]
struct Inner {
    config: AnthropicConfig,
    http: reqwest::Client,
}

enum Credential {
    OAuth(Secret),
    ApiKey(Secret),
}

impl AnthropicProvider {
    pub fn new() -> Self {
        Self::with_config(AnthropicConfig::default())
    }

    pub fn with_config(config: AnthropicConfig) -> Self {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(30))
            .build()
            .expect("the TLS backend initializes");
        Self {
            inner: Arc::new(Inner { config, http }),
        }
    }
}

impl Default for AnthropicProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl Provider for AnthropicProvider {
    fn stream(&self, request: Request) -> BoxStream<'static, Result<StreamEvent, ProviderError>> {
        let inner = self.inner.clone();
        stream::once(async move { inner.open(&request).await })
            .flat_map(|opened| match opened {
                Ok(response) => decode(response).boxed(),
                Err(error) => stream::once(async move { Err(error) }).boxed(),
            })
            .boxed()
    }
}

impl Inner {
    async fn open(&self, request: &Request) -> Result<reqwest::Response, ProviderError> {
        let credential = self.credential().await?;
        self.send(request, &credential).await.map_err(|error| {
            if error.kind != ErrorKind::UnauthorizedClient || !matches!(credential, Credential::OAuth(_))
            {
                return error;
            }
            // No silent switch to API billing: the user decides.
            ProviderError {
                kind: error.kind,
                message: format!(
                    "Anthropic refused the Claude subscription for this client ({}). Run `tmrw login` to sign in again, or opt into API-key billing with `tmrw login --api-key`.",
                    error.message
                ),
            }
        })
    }

    async fn credential(&self) -> Result<Credential, ProviderError> {
        let config = &self.config;
        match config.tmrw_auth.load()? {
            Some(StoredCredential::ApiKey(key)) => return Ok(Credential::ApiKey(key)),
            Some(StoredCredential::OAuth(tokens)) => {
                return self.fresh_access(config.tmrw_auth.file(), tokens).await;
            }
            None => {}
        }
        // A foreign file that cannot be read or parsed is skipped, not fatal: the next source may
        // still hold a working login.
        for file in [
            TokenFile::fork(&config.fork_auth_path),
            TokenFile::claude_code(&config.claude_credentials_path),
        ] {
            if let Ok(Some(tokens)) = file.read() {
                return self.fresh_access(&file, tokens).await;
            }
        }
        Err(auth::auth_error(
            "no Claude subscription login found (checked tmrw's auth.json, the fork's auth.json and ~/.claude/.credentials.json): run `tmrw login`",
        ))
    }

    /// Refreshes only a token that expires within the margin. The refresh token is shared with
    /// the fork or Claude Code and rotates, so the exchange runs under the file lock, after
    /// re-reading the file, and its result goes back to the file the login came from.
    async fn fresh_access(
        &self,
        file: &TokenFile,
        tokens: OAuthTokens,
    ) -> Result<Credential, ProviderError> {
        if tokens.expires > auth::now_ms() + REFRESH_MARGIN_MS {
            return Ok(Credential::OAuth(tokens.access));
        }
        let _lock = file.lock().await?;
        let current = file
            .read()?
            .ok_or_else(|| auth::auth_error("the Claude login disappeared; run `tmrw login`"))?;
        if current.expires > auth::now_ms() + REFRESH_MARGIN_MS {
            return Ok(Credential::OAuth(current.access));
        }
        let renewed = auth::refresh(&self.http, &self.config.oauth, &current).await?;
        file.write(&renewed)?;
        Ok(Credential::OAuth(renewed.access))
    }

    async fn send(
        &self,
        request: &Request,
        credential: &Credential,
    ) -> Result<reqwest::Response, ProviderError> {
        let oauth = matches!(credential, Credential::OAuth(_));
        let response = self
            .http
            .post(format!("{}/v1/messages", self.config.base_url))
            .headers(headers(credential))
            .body(body(request, oauth).to_string())
            .send()
            .await
            .map_err(network_error)?;
        let status = response.status();
        if status.is_success() {
            return Ok(response);
        }
        let text = response.text().await.map_err(network_error)?;
        let error = serde_json::from_str::<Value>(&text)
            .ok()
            .and_then(|body| serde_json::from_value::<WireError>(body["error"].clone()).ok())
            .unwrap_or_else(|| WireError {
                kind: String::new(),
                message: text.chars().take(300).collect(),
            });
        Err(map_api_error(Some(status.as_u16()), &error))
    }
}

fn headers(credential: &Credential) -> HeaderMap {
    let mut headers = HeaderMap::new();
    let mut set = |name: &'static str, value: &str, sensitive: bool| {
        // Values are ASCII tokens and keys; one that is not valid is sent empty and the API
        // answers 401 instead of this client panicking.
        let mut value = HeaderValue::from_str(value).unwrap_or(HeaderValue::from_static(""));
        value.set_sensitive(sensitive);
        headers.insert(HeaderName::from_static(name), value);
    };
    set("content-type", "application/json", false);
    set("anthropic-version", "2023-06-01", false);
    match credential {
        Credential::ApiKey(key) => {
            set("x-api-key", key.expose(), true);
            set(
                "user-agent",
                concat!("tmrw/", env!("CARGO_PKG_VERSION")),
                false,
            );
        }
        Credential::OAuth(token) => {
            set("authorization", &format!("Bearer {}", token.expose()), true);
            set("anthropic-beta", OAUTH_BETAS, false);
            set("anthropic-dangerous-direct-browser-access", "true", false);
            set("x-app", "cli", false);
            set("user-agent", USER_AGENT, false);
        }
    }
    headers
}

fn body(request: &Request, oauth: bool) -> Value {
    let mut messages = request.messages.clone();
    let mut body = json!({
        "model": request.model,
        "max_tokens": request.max_tokens,
        "stream": true,
    });
    if oauth {
        let billing = billing_header(&messages);
        // The subscription endpoint rejects third-party text in `system` next to the Claude Code
        // identity, so the caller's system prompt travels at the head of the first user message.
        // Adjacent text blocks reach the model glued together: without the blank line, a prompt
        // ending in a path runs into the user's first word.
        if !request.system.is_empty()
            && let Some(first) = messages.iter_mut().find(|m| m.role == Role::User)
        {
            first.content.insert(
                0,
                ContentBlock::Text {
                    text: format!("{}\n\n", request.system),
                },
            );
        }
        body["system"] = json!([
            { "type": "text", "text": billing },
            { "type": "text", "text": IDENTITY },
        ]);
    } else if !request.system.is_empty() {
        body["system"] = json!(request.system);
    }
    body["messages"] = json!(messages);
    if !request.tools.is_empty() {
        body["tools"] = json!(request.tools);
    }
    body
}

/// The attribution header Claude Code puts in `system[0]`: a hash of the first user text.
fn billing_header(messages: &[Message]) -> String {
    let text = messages
        .iter()
        .find(|m| m.role == Role::User)
        .and_then(|m| {
            m.content.iter().find_map(|block| match block {
                ContentBlock::Text { text } => Some(text.as_str()),
                _ => None,
            })
        })
        .unwrap_or("");
    let hex = |digest: &[u8], len: usize| {
        digest
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()[..len]
            .to_owned()
    };
    let chars: Vec<char> = text.chars().collect();
    let sampled: String = [4, 7, 20]
        .iter()
        .map(|&i| chars.get(i).copied().unwrap_or('0'))
        .collect();
    let suffix = hex(
        &Sha256::digest(format!("{BILLING_SALT}{sampled}{CLI_VERSION}")),
        3,
    );
    let cch = hex(&Sha256::digest(text), 5);
    format!(
        "x-anthropic-billing-header: cc_version={CLI_VERSION}.{suffix}; cc_entrypoint=sdk-cli; cch={cch};"
    )
}

struct Decoding {
    body: BoxStream<'static, Result<Vec<u8>, reqwest::Error>>,
    parser: SseParser,
    decoder: Decoder,
    queue: VecDeque<Result<StreamEvent, ProviderError>>,
    finished: bool,
}

fn decode(
    response: reqwest::Response,
) -> impl futures::Stream<Item = Result<StreamEvent, ProviderError>> {
    let state = Decoding {
        body: response
            .bytes_stream()
            .map(|chunk| chunk.map(|bytes| bytes.to_vec()))
            .boxed(),
        parser: SseParser::default(),
        decoder: Decoder::default(),
        queue: VecDeque::new(),
        finished: false,
    };
    stream::unfold(state, |mut state| async move {
        loop {
            if let Some(item) = state.queue.pop_front() {
                return Some((item, state));
            }
            if state.finished {
                return None;
            }
            let body_ended = match state.body.next().await {
                Some(Ok(chunk)) => {
                    let payloads = state.parser.push(&chunk);
                    state.feed(payloads);
                    false
                }
                Some(Err(error)) => {
                    state.queue.push_back(Err(network_error(error)));
                    state.finished = true;
                    continue;
                }
                None => {
                    let payloads = state.parser.finish();
                    state.feed(payloads);
                    true
                }
            };
            if state.decoder.done {
                state.finished = true;
            } else if body_ended {
                state.finished = true;
                if state.queue.iter().all(Result::is_ok) {
                    state.queue.push_back(Err(ProviderError {
                        kind: ErrorKind::Network,
                        message: "the stream ended before message_stop".into(),
                    }));
                }
            }
        }
    })
}

impl Decoding {
    /// Decodes SSE payloads into the queue; the first decoding error ends the stream.
    fn feed(&mut self, payloads: Vec<String>) {
        for payload in payloads {
            match self.decoder.feed(&payload) {
                Ok(events) => self.queue.extend(events.into_iter().map(Ok)),
                Err(error) => {
                    self.queue.push_back(Err(error));
                    self.finished = true;
                    return;
                }
            }
        }
    }
}

pub(crate) fn map_api_error(status: Option<u16>, error: &WireError) -> ProviderError {
    let tag = format!("{} {}", error.kind, error.message).to_lowercase();
    let kind = match (status, error.kind.as_str()) {
        (Some(401 | 403), _) | (_, "authentication_error" | "permission_error") => {
            if UNAUTHORIZED_CLIENT_MARKERS
                .iter()
                .any(|marker| tag.contains(marker))
            {
                ErrorKind::UnauthorizedClient
            } else {
                ErrorKind::Auth
            }
        }
        (Some(429), _) | (_, "rate_limit_error") => ErrorKind::RateLimited,
        (Some(529), _) | (_, "overloaded_error") => ErrorKind::Overloaded,
        (Some(400..=499), _) | (_, "invalid_request_error" | "not_found_error") => {
            ErrorKind::InvalidRequest
        }
        _ => ErrorKind::Server,
    };
    ProviderError {
        kind,
        message: match status {
            Some(status) => format!("HTTP {status}: {}", error.message),
            None => error.message.clone(),
        },
    }
}

pub(crate) fn network_error(error: reqwest::Error) -> ProviderError {
    let error = error.without_url();
    let mut message = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        message.push_str(": ");
        message.push_str(&cause.to_string());
        source = cause.source();
    }
    ProviderError {
        kind: ErrorKind::Network,
        message,
    }
}
