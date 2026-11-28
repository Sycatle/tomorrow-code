//! Native Anthropic Messages client: SSE streaming, OAuth subscription auth, API-key fallback.

use crate::auth::{self, AuthStore, OAuthEndpoints, OAuthTokens, StoredCredential, TokenFile};
use crate::secret::Secret;
use crate::sse::{Decoder, SseParser, WireError};
use crate::{
    ContentBlock, ErrorKind, Message, Provider, ProviderError, Request, Role, StreamEvent,
    ToolSpec, Usage,
};
use futures::StreamExt;
use futures::stream::{self, BoxStream};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, VecDeque};
use std::error::Error;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// Claude Code version the subscription endpoint expects to see.
const CLI_VERSION: &str = "2.1.280";
pub(crate) const USER_AGENT: &str = "claude-cli/2.1.280 (external, sdk-cli)";
/// Subscription requests must open the system prompt with this exact identity block.
const IDENTITY: &str = "You are Claude Code, Anthropic's official CLI for Claude.";
const OAUTH_BETAS: &str = "claude-code-20250219,oauth-2025-04-20,interleaved-thinking-2025-05-14";
const BILLING_SALT: &str = "59cf53e54c78";
/// Lifetime of the 1 h breakpoints (tools, system) and of the 5 min one (conversation tail),
/// ADR 0007.
const PREFIX_TTL: Duration = Duration::from_secs(3600);
const TURN_TTL: Duration = Duration::from_secs(300);
/// A conversation not heard of for this long is forgotten by the miss tracker.
const TRACKER_RETENTION: Duration = Duration::from_secs(24 * 3600);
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
            // Claude Code's variable: a gateway, or a local server in tests.
            base_url: std::env::var("ANTHROPIC_BASE_URL")
                .ok()
                .filter(|url| !url.is_empty())
                .map_or_else(
                    || "https://api.anthropic.com".into(),
                    |url| url.trim_end_matches('/').to_string(),
                ),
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
    cache: CacheTracker,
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
            inner: Arc::new(Inner {
                config,
                http,
                cache: CacheTracker::default(),
            }),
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
        stream::once(async move {
            let opened = inner.open(&request).await;
            opened.map(|(response, turn)| (response, turn, inner))
        })
        .flat_map(|opened| match opened {
            Ok((response, turn, inner)) => decode(response, turn, inner).boxed(),
            Err(error) => stream::once(async move { Err(error) }).boxed(),
        })
        .boxed()
    }
}

impl Inner {
    async fn open(&self, request: &Request) -> Result<(reqwest::Response, Turn), ProviderError> {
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
    ) -> Result<(reqwest::Response, Turn), ProviderError> {
        let prepared = prepare(request, matches!(credential, Credential::OAuth(_)));
        let response = self
            .http
            .post(format!("{}/v1/messages", self.config.base_url))
            .headers(headers(credential))
            .body(prepared.body)
            .send()
            .await
            .map_err(network_error)?;
        let status = response.status();
        if status.is_success() {
            return Ok((response, prepared.turn));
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

/// The serialized request and what the cache diagnostics need to know about it.
struct Prepared {
    body: String,
    turn: Turn,
}

/// Builds the request body. Every object is serialized with sorted keys, so the same request
/// always yields the same bytes; array order (tools, messages) is the caller's and is kept.
///
/// Cache breakpoints, at most three of the four allowed, longest TTL first (ADR 0007): the last
/// tool and the end of the system region at 1 h, the last usable block of the conversation at
/// 5 min. With OAuth the caller's system prompt travels in the first user message, so the system
/// breakpoint sits on that moved block, which also covers the tools and the two `system` blocks.
fn prepare(request: &Request, oauth: bool) -> Prepared {
    let mut messages = request.messages.clone();
    let first_user = messages.iter().position(|m| m.role == Role::User);
    let mut body = json!({
        "model": request.model,
        "max_tokens": request.max_tokens,
        "stream": true,
    });
    let turn_key = Sha256::digest(
        json!([request.model, first_user.map(|index| &messages[index])]).to_string(),
    )
    .into();
    let mut moved_system = false;
    if oauth {
        let billing = billing_header(&messages);
        // The subscription endpoint rejects third-party text in `system` next to the Claude Code
        // identity, so the caller's system prompt travels at the head of the first user message.
        // Adjacent text blocks reach the model glued together: without the blank line, a prompt
        // ending in a path runs into the user's first word.
        if !request.system.is_empty()
            && let Some(index) = first_user
        {
            messages[index].content.insert(
                0,
                ContentBlock::Text {
                    text: format!("{}\n\n", request.system),
                },
            );
            moved_system = true;
        }
        body["system"] = json!([
            { "type": "text", "text": billing },
            { "type": "text", "text": IDENTITY },
        ]);
    } else if !request.system.is_empty() {
        body["system"] = json!([{ "type": "text", "text": request.system }]);
    }
    body["messages"] = json!(messages);
    if !request.tools.is_empty() {
        body["tools"] = request.tools.iter().map(ToolSpec::wire).collect();
    }

    // A deferred tool cannot carry `cache_control`: the breakpoint sits on the last tool that is not.
    if let Some(last) = body["tools"].as_array_mut().and_then(|tools| {
        tools
            .iter_mut()
            .rfind(|tool| tool.get("defer_loading").is_none())
    }) {
        last["cache_control"] = cache_control(PREFIX_TTL);
    }
    if moved_system && let Some(index) = first_user {
        body["messages"][index]["content"][0]["cache_control"] = cache_control(PREFIX_TTL);
    } else if let Some(last) = body["system"]
        .as_array_mut()
        .and_then(|system| system.last_mut())
    {
        last["cache_control"] = cache_control(PREFIX_TTL);
    }
    let tail = body["messages"]
        .as_array_mut()
        .into_iter()
        .flatten()
        .rev()
        .flat_map(|message| {
            message["content"]
                .as_array_mut()
                .into_iter()
                .flatten()
                .rev()
        })
        .find(|block| is_cacheable(block));
    // The tail block may already be the system breakpoint (a lone moved block): the 1 h point stays.
    if let Some(block) = tail
        && block.get("cache_control").is_none()
    {
        block["cache_control"] = cache_control(TURN_TTL);
    }

    // Everything up to the system breakpoint, which is what the 1 h points cache.
    let moved = moved_system
        .then(|| body["messages"][first_user.unwrap_or_default()]["content"][0].clone());
    let prefix =
        Sha256::digest(canonical(json!([body["tools"], body["system"], moved])).to_string()).into();
    Prepared {
        body: canonical(body).to_string(),
        turn: Turn {
            key: turn_key,
            prefix,
        },
    }
}

fn cache_control(ttl: Duration) -> Value {
    json!({ "type": "ephemeral", "ttl": if ttl == PREFIX_TTL { "1h" } else { "5m" } })
}

/// Thinking blocks cannot carry `cache_control`, and neither can empty text.
fn is_cacheable(block: &Value) -> bool {
    match block["type"].as_str() {
        Some("text") => block["text"].as_str().is_some_and(|text| !text.is_empty()),
        Some("tool_use" | "tool_result") => true,
        _ => false,
    }
}

fn canonical(value: Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut entries: Vec<_> = map.into_iter().collect();
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            Value::Object(
                entries
                    .into_iter()
                    .map(|(key, value)| (key, canonical(value)))
                    .collect(),
            )
        }
        Value::Array(items) => Value::Array(items.into_iter().map(canonical).collect()),
        other => other,
    }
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

/// Identity of one call for the cache diagnostics: which conversation it belongs to (model and
/// first user message) and a hash of its cached prefix (tools, system).
struct Turn {
    key: [u8; 32],
    prefix: [u8; 32],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MissCause {
    /// Nothing was cached for this conversation yet.
    FirstTurn,
    /// The tools or the system differ from the previous turn's.
    PrefixChanged,
    /// The previous turn is older than the 1 h lifetime of the prefix.
    TtlExpired,
    /// Same prefix, within the TTL, yet nothing was read: too short to be cached, or evicted.
    Unexplained,
}

impl MissCause {
    fn as_str(self) -> &'static str {
        match self {
            Self::FirstTurn => "first_turn",
            Self::PrefixChanged => "prefix_changed",
            Self::TtlExpired => "ttl_expired",
            Self::Unexplained => "unexplained",
        }
    }
}

#[derive(Debug)]
struct LastTurn {
    at: Instant,
    prefix: [u8; 32],
}

#[derive(Debug, Default)]
struct CacheTracker {
    last: Mutex<HashMap<[u8; 32], LastTurn>>,
}

impl CacheTracker {
    /// Records a finished turn. Returns the cause and the idle time since the previous turn when
    /// the API read nothing from the cache although a prefix was expected (or this is the first turn).
    fn observe(
        &self,
        turn: &Turn,
        usage: &Usage,
        now: Instant,
    ) -> Option<(MissCause, Option<Duration>)> {
        let mut last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
        last.retain(|_, last| now.saturating_duration_since(last.at) < TRACKER_RETENTION);
        let previous = last.insert(
            turn.key,
            LastTurn {
                at: now,
                prefix: turn.prefix,
            },
        );
        if usage.cache_read_input_tokens > 0 {
            return None;
        }
        let Some(previous) = previous else {
            return Some((MissCause::FirstTurn, None));
        };
        let idle = now.saturating_duration_since(previous.at);
        let cause = if previous.prefix != turn.prefix {
            MissCause::PrefixChanged
        } else if idle > PREFIX_TTL {
            MissCause::TtlExpired
        } else {
            MissCause::Unexplained
        };
        Some((cause, Some(idle)))
    }
}

struct Decoding {
    body: BoxStream<'static, Result<Vec<u8>, reqwest::Error>>,
    parser: SseParser,
    decoder: Decoder,
    queue: VecDeque<Result<StreamEvent, ProviderError>>,
    finished: bool,
    turn: Turn,
    inner: Arc<Inner>,
}

fn decode(
    response: reqwest::Response,
    turn: Turn,
    inner: Arc<Inner>,
) -> impl futures::Stream<Item = Result<StreamEvent, ProviderError>> {
    let state = Decoding {
        turn,
        inner,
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
                Ok(events) => {
                    for event in &events {
                        if let StreamEvent::MessageDone { usage, .. } = event {
                            self.log_cache(usage);
                        }
                    }
                    self.queue.extend(events.into_iter().map(Ok));
                }
                Err(error) => {
                    self.queue.push_back(Err(error));
                    self.finished = true;
                    return;
                }
            }
        }
    }
}

impl Decoding {
    fn log_cache(&self, usage: &Usage) {
        let miss = self.inner.cache.observe(&self.turn, usage, Instant::now());
        let (read, created) = (
            usage.cache_read_input_tokens,
            usage.cache_creation_input_tokens,
        );
        match miss {
            None => tracing::debug!(
                target: "tmrw_provider::cache",
                cache_read_input_tokens = read,
                cache_creation_input_tokens = created,
                "prompt cache hit"
            ),
            Some((MissCause::FirstTurn, _)) => tracing::info!(
                target: "tmrw_provider::cache",
                cause = MissCause::FirstTurn.as_str(),
                cache_creation_input_tokens = created,
                input_tokens = usage.input_tokens,
                "prompt cache miss"
            ),
            Some((cause, idle)) => tracing::warn!(
                target: "tmrw_provider::cache",
                cause = cause.as_str(),
                idle_secs = idle.map(|idle| idle.as_secs()),
                cache_creation_input_tokens = created,
                input_tokens = usage.input_tokens,
                "prompt cache miss"
            ),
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

#[cfg(test)]
mod tests {
    use super::*;

    fn usage(read: u64, created: u64) -> Usage {
        Usage {
            cache_read_input_tokens: read,
            cache_creation_input_tokens: created,
            ..Usage::default()
        }
    }

    fn turn(prefix: u8) -> Turn {
        Turn {
            key: [1; 32],
            prefix: [prefix; 32],
        }
    }

    #[test]
    fn miss_causes_follow_the_previous_turn() {
        let tracker = CacheTracker::default();
        let start = Instant::now();
        let minutes = |n: u64| start + Duration::from_secs(n * 60);

        let first = tracker.observe(&turn(1), &usage(0, 900), start);
        let hit = tracker.observe(&turn(1), &usage(900, 40), minutes(1));
        let changed = tracker.observe(&turn(2), &usage(0, 900), minutes(2));
        let unexplained = tracker.observe(&turn(2), &usage(0, 0), minutes(3));
        let expired = tracker.observe(&turn(2), &usage(0, 900), minutes(3 + 61));

        assert_eq!(first, Some((MissCause::FirstTurn, None)));
        assert_eq!(hit, None);
        assert_eq!(changed.map(|miss| miss.0), Some(MissCause::PrefixChanged));
        assert_eq!(unexplained.map(|miss| miss.0), Some(MissCause::Unexplained));
        assert_eq!(
            expired,
            Some((MissCause::TtlExpired, Some(Duration::from_secs(61 * 60))))
        );
    }

    #[test]
    fn conversations_are_tracked_apart() {
        let tracker = CacheTracker::default();
        let now = Instant::now();
        let other = Turn {
            key: [9; 32],
            prefix: [7; 32],
        };

        tracker.observe(&turn(1), &usage(0, 900), now);
        let miss = tracker.observe(&other, &usage(0, 900), now);

        assert_eq!(miss, Some((MissCause::FirstTurn, None)));
    }
}
