//! Native Anthropic Messages client: SSE streaming, OAuth subscription auth, API-key fallback.

use crate::accounts::{Account, AccountPlan, Method};
use crate::auth::{self, AuthStore, OAuthEndpoints, OAuthTokens, StoredCredential, TokenFile};
use crate::claude::ClaudeModel;
use crate::quota::{self, Exhausted, Quota};
use crate::secret::Secret;
use crate::shared::{Assembly, Body, Items, SharedMessage, canonical};
use crate::sse::{Decoder, SseParser, WireError};
use crate::{
    AccountSwitch, Capabilities, ErrorKind, Provider, ProviderError, Request, Role, StreamEvent,
    ToolSpec, Transcript, Usage,
};
use bytes::Bytes;
use futures::StreamExt;
use futures::stream::{self, BoxStream};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, VecDeque};
use std::error::Error;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// Claude Code version the subscription endpoint expects to see.
const CLI_VERSION: &str = "2.1.280";
pub(crate) const USER_AGENT: &str = "claude-cli/2.1.280 (external, sdk-cli)";
/// Subscription requests must open the system prompt with this exact identity block.
const IDENTITY: &str = "You are Claude Code, Anthropic's official CLI for Claude.";
const OAUTH_BETAS: &str = "claude-code-20250219,oauth-2025-04-20,interleaved-thinking-2025-05-14";
/// Adds `thinking.block_binding` to the request and `input_transformations` to the response.
const BINDING_BETA: &str = "thinking-binding-controls-2026-08-01";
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

/// Where the Claude subscription login is looked up. With `accounts`, the named accounts of the
/// registry, the selected one first and the failover order after it. Without, in order: tmrw's own
/// auth file (a login or an opted-in API key), the fork's `auth.json`, then Claude Code's
/// `.credentials.json`. `ANTHROPIC_API_KEY` is deliberately never read.
#[derive(Debug, Clone)]
pub struct AnthropicConfig {
    pub base_url: String,
    pub oauth: OAuthEndpoints,
    pub tmrw_auth: AuthStore,
    pub fork_auth_path: PathBuf,
    pub claude_credentials_path: PathBuf,
    pub accounts: Option<AccountPlan>,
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
            accounts: None,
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
    /// The index in the account chain that served the last request: the next one starts there,
    /// so an exhausted account is not asked again on every turn (and the cache stays warm).
    active: AtomicUsize,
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
                active: AtomicUsize::new(0),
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
    /// Only the context window is declared: 1M tokens, with no header, for the models that have
    /// it by default (ADR 0018), 200 000 for the others and the names nothing is known of.
    fn capabilities(&self, model: &str) -> Capabilities {
        Capabilities {
            max_context: ClaudeModel::parse(model).map_or(200_000, |model| model.window()),
            ..Capabilities::default()
        }
    }

    fn stream(&self, request: Request) -> BoxStream<'static, Result<StreamEvent, ProviderError>> {
        let inner = self.inner.clone();
        let request = Arc::new(request);
        stream::once(async move {
            let mut switches = Vec::new();
            let opened = inner.open(&request, &mut switches).await;
            (
                switches,
                opened.map(|(response, turn)| (response, turn, inner)),
            )
        })
        .flat_map(|(switches, opened)| {
            let rest = match opened {
                Ok((response, turn, inner)) => decode(response, turn, inner).boxed(),
                Err(error) => stream::once(async move { Err(error) }).boxed(),
            };
            crate::with_switches(switches, rest)
        })
        .boxed()
    }
}

/// A failed request: the error to report, and the exhausted window when the response says the
/// subscription ran out.
struct Failure {
    error: ProviderError,
    exhausted: Option<Exhausted>,
}

impl Inner {
    /// Moves to another account are pushed to `switches`.
    async fn open(
        &self,
        request: &Arc<Request>,
        switches: &mut Vec<AccountSwitch>,
    ) -> Result<(reqwest::Response, Turn), ProviderError> {
        let Some(plan) = &self.config.accounts else {
            let credential = self.credential().await?;
            return self
                .send(request, &credential, None)
                .await
                .map_err(|failure| refused(failure.error, &credential));
        };
        self.open_with_accounts(request, plan, switches).await
    }

    /// Tries the accounts of the chain from the one that served last. A request moves to the
    /// next account only when the response says a subscription window is exhausted; any other
    /// failure, a transient 429 included, is returned as it is. The chain holds an API-key
    /// account only when the user opted into it.
    async fn open_with_accounts(
        &self,
        request: &Arc<Request>,
        plan: &AccountPlan,
        switches: &mut Vec<AccountSwitch>,
    ) -> Result<(reqwest::Response, Turn), ProviderError> {
        let chain = &plan.chain;
        let start = self.active.load(Ordering::Relaxed) % chain.len();
        let mut hits = Vec::new();
        for step in 0..chain.len() {
            let index = (start + step) % chain.len();
            let account = &chain[index];
            let credential = self
                .account_credential(account)
                .await
                .map_err(|error| in_account(account, error))?;
            let failure = match self.send(request, &credential, Some((plan, account))).await {
                Ok(opened) => {
                    self.active.store(index, Ordering::Relaxed);
                    return Ok(opened);
                }
                Err(failure) => failure,
            };
            let Some(hit) = failure.exhausted else {
                return Err(in_account(account, refused(failure.error, &credential)));
            };
            let reason = describe(&hit);
            if step + 1 < chain.len() {
                let next = &chain[(index + 1) % chain.len()];
                switches.push(AccountSwitch {
                    provider: account.provider.clone(),
                    from: account.name.clone(),
                    to: next.name.clone(),
                    reason: reason.clone(),
                });
            }
            hits.push(format!("{}: {reason}", account.name));
        }
        Err(ProviderError {
            kind: ErrorKind::QuotaExhausted,
            message: format!(
                "every account of the Claude subscription is out of quota ({})",
                hits.join("; ")
            ),
        })
    }

    async fn account_credential(&self, account: &Account) -> Result<Credential, ProviderError> {
        match account.method {
            Method::ApiKey => match AuthStore::new(&account.path).load()? {
                Some(StoredCredential::ApiKey(key)) => Ok(Credential::ApiKey(key)),
                _ => Err(auth::auth_error(format!(
                    "the API key is gone: run `tmrw login --account {} --api-key`",
                    account.name
                ))),
            },
            Method::Oauth => {
                let file = account.token_file();
                let tokens = file.read()?.ok_or_else(|| {
                    auth::auth_error(format!(
                        "no Claude login in {}: run `tmrw login --account {}`",
                        account.path.display(),
                        account.name
                    ))
                })?;
                self.fresh_access(&file, tokens).await
            }
        }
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

    /// Sends the request. With an account, the quota the response reports is stored for it,
    /// whether the request went through or not.
    async fn send(
        &self,
        request: &Arc<Request>,
        credential: &Credential,
        account: Option<(&AccountPlan, &Account)>,
    ) -> Result<(reqwest::Response, Turn), Failure> {
        let oauth = matches!(credential, Credential::OAuth(_));
        // Assembling the body walks the history, and parses the messages that carry a breakpoint:
        // off the async workers.
        let prepared = {
            let request = request.clone();
            tokio::task::spawn_blocking(move || prepare(&request, oauth))
                .await
                .map_err(|error| {
                    failed(ProviderError {
                        kind: ErrorKind::Network,
                        message: format!("the request could not be prepared: {error}"),
                    })
                })?
        };
        let response = prepared
            .body
            .attach(
                self.http
                    .post(format!("{}/v1/messages", self.config.base_url))
                    .headers(headers(credential, prepared.binds_thinking)),
            )
            .send()
            .await
            .map_err(|error| failed(network_error(error)))?;
        let status = response.status();
        let quota = Quota::from_headers(response.headers(), auth::now_ms());
        if let (Some((plan, account)), Some(quota)) = (account, &quota)
            && let Err(error) = plan
                .registry
                .record_quota(&account.provider, &account.name, quota.clone())
                .await
        {
            tracing::warn!(account = %account.name, "cannot store the quota: {}", error.message);
        }
        if status.is_success() {
            return Ok((response, prepared.turn));
        }
        let text = response
            .text()
            .await
            .map_err(|error| failed(network_error(error)))?;
        let error = serde_json::from_str::<Value>(&text)
            .ok()
            .and_then(|body| serde_json::from_value::<WireError>(body["error"].clone()).ok())
            .unwrap_or_else(|| WireError {
                kind: String::new(),
                message: text.chars().take(300).collect(),
            });
        let exhausted = quota::exhausted(status.as_u16(), oauth, quota.as_ref(), &error);
        let mut mapped = map_api_error(Some(status.as_u16()), &error);
        if exhausted.is_some() {
            mapped.kind = ErrorKind::QuotaExhausted;
        }
        Err(Failure {
            error: mapped,
            exhausted,
        })
    }
}

fn failed(error: ProviderError) -> Failure {
    Failure {
        error,
        exhausted: None,
    }
}

/// The subscription refusal that points at the API-key opt-in; any other error as it is.
fn refused(error: ProviderError, credential: &Credential) -> ProviderError {
    if error.kind != ErrorKind::UnauthorizedClient || !matches!(credential, Credential::OAuth(_)) {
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
}

pub(crate) fn in_account(account: &Account, error: ProviderError) -> ProviderError {
    ProviderError {
        kind: error.kind,
        message: format!("account '{}': {}", account.name, error.message),
    }
}

/// `five_hour window exhausted, resets in 2h14`.
pub(crate) fn describe(hit: &Exhausted) -> String {
    match hit.reset {
        Some(reset) => format!(
            "{} window exhausted, resets {}",
            hit.window,
            quota::reset_in(reset, auth::now_ms())
        ),
        None => format!("{} window exhausted", hit.window),
    }
}

/// The request headers; `binds_thinking` adds the beta that `thinking.block_binding` needs to the
/// others the credential sends.
fn headers(credential: &Credential, binds_thinking: bool) -> HeaderMap {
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
            set("anthropic-dangerous-direct-browser-access", "true", false);
            set("x-app", "cli", false);
            set("user-agent", USER_AGENT, false);
        }
    }
    let betas = match (credential, binds_thinking) {
        (Credential::OAuth(_), true) => Some(format!("{OAUTH_BETAS},{BINDING_BETA}")),
        (Credential::OAuth(_), false) => Some(OAUTH_BETAS.to_owned()),
        (Credential::ApiKey(_), true) => Some(BINDING_BETA.to_owned()),
        (Credential::ApiKey(_), false) => None,
    };
    if let Some(betas) = betas {
        set("anthropic-beta", &betas, false);
    }
    headers
}

/// The request body, in pieces, and what the cache diagnostics need to know about it.
pub(crate) struct Prepared {
    pub(crate) body: Body,
    turn: Turn,
    /// The body carries `thinking.block_binding`, so the request needs [`BINDING_BETA`].
    pub(crate) binds_thinking: bool,
}

/// What the API does with a thinking block it was sent back after the prefix it was signed on
/// changed (ADR 0018): it drops the block, the request succeeds and the response lists it.
///
/// Set only on the models that check the prefix, and only when thinking is on: with `disabled` or
/// `between_tools` the setting is a 400 on every model, and `block_binding` is accepted under
/// `adaptive` alone. A request that says nothing of `thinking` gets adaptive thinking on those
/// models, so it is given the object. Returns whether the setting was added.
fn bind_thinking(body: &mut Value, model: &str) -> bool {
    if !ClaudeModel::parse(model).is_some_and(|model| model.preserves_thinking()) {
        return false;
    }
    let thinking = &mut body["thinking"];
    if thinking.is_null() {
        *thinking = json!({ "type": "adaptive" });
    }
    if thinking["type"] != "adaptive" {
        return false;
    }
    thinking["block_binding"] = json!({ "prefix_mismatch_behavior": "drop_block" });
    true
}

/// Builds the request body. Every object is serialized with sorted keys, so the same request
/// always yields the same bytes; array order (tools, messages) is the caller's and is kept.
///
/// Cache breakpoints, at most the four allowed, longest TTL first (ADR 0007, 0015): the last
/// tool and the end of the system region at 1 h, the frozen context of the session at 1 h when
/// the request has one ([`Request::frozen_head`]), the last usable block of the conversation at
/// 5 min. With OAuth the caller's system prompt travels in the first user message, so the system
/// breakpoint sits on that moved block, which also covers the tools and the two `system` blocks.
///
/// The messages go out as the bytes they were serialized to when added. Only the ones that carry a
/// breakpoint are rebuilt: the first user message when the system prompt moves into it or it
/// holds the frozen context, and the one that ends the conversation.
///
/// Residual per-request costs, which do not grow with the history, besides the messages added
/// since the previous request:
/// - the first user message (hashed, and rebuilt when it carries the system prompt or the frozen
///   context);
/// - the messages from the last one that can carry a breakpoint to the end (the last one, unless
///   it holds only thinking);
/// - when the conversation opens with an assistant message, the messages before the first user
///   one.
pub(crate) fn prepare(request: &Request, oauth: bool) -> Prepared {
    let messages = &request.messages;
    let first_user = messages.first_user();
    let mut body = json!({
        "model": request.model,
        "max_tokens": request.max_tokens,
        "stream": true,
    });
    // The API checks the prefix the signed reasoning blocks were written on. A divergence nothing
    // here foresaw (an old session resumed, an account changed) costs the block, not a 400
    // (ADR 0018); the response counts it.
    let binds_thinking = bind_thinking(&mut body, &request.model);
    let mut rebuilt = Rebuilt::default();
    let moved_at = write_system(&mut body, request, oauth, first_user, &mut rebuilt);
    write_tools(&mut body, request);
    mark_prefix_breakpoints(&mut body, moved_at.is_some());
    let frozen_at = freeze_head(request, first_user, moved_at.is_some(), &mut rebuilt);
    // The first message is rebuilt when it carries the moved system prompt or the frozen context.
    let head_at = moved_at.or(frozen_at);
    let tail = Tail::choose(messages, head_at);
    tail.rebuild(messages, &mut rebuilt);
    let turn = Turn {
        key: turn_key(&request.model, first_user.map(|(_, message)| message)),
        prefix: prefix_digest(&body, &rebuilt, head_at),
    };
    Prepared {
        body: assemble(body, messages, head_at, &tail, rebuilt),
        turn,
        binds_thinking,
    }
}

/// The 1 h breakpoint on the frozen context, the first block of the first message (the second
/// when the system prompt moved in front of it), which is rebuilt to carry it. Returns the index
/// of that message, `None` when the request has no frozen context.
fn freeze_head(
    request: &Request,
    first_user: Option<(usize, &SharedMessage)>,
    system_moved: bool,
    rebuilt: &mut Rebuilt,
) -> Option<usize> {
    let (index, first) = first_user.filter(|(index, _)| request.frozen_head && *index == 0)?;
    if !rebuilt.contains(index) {
        rebuilt.insert(index, first.json().clone());
    }
    if let Some(block) = rebuilt
        .get_mut(index)
        .and_then(|first| first.get_mut("content"))
        .and_then(|content| content.get_mut(usize::from(system_moved)))
        && is_cacheable(block)
    {
        block["cache_control"] = cache_control(PREFIX_TTL);
    }
    Some(index)
}

/// The messages sent otherwise than as their bytes, as JSON objects, by index.
#[derive(Default)]
struct Rebuilt(Vec<(usize, Value)>);

impl Rebuilt {
    fn insert(&mut self, index: usize, value: Value) {
        self.0.push((index, value));
    }

    fn contains(&self, index: usize) -> bool {
        self.get(index).is_some()
    }

    fn get(&self, index: usize) -> Option<&Value> {
        self.0
            .iter()
            .find(|(rebuilt, _)| *rebuilt == index)
            .map(|(_, value)| value)
    }

    fn get_mut(&mut self, index: usize) -> Option<&mut Value> {
        self.0
            .iter_mut()
            .find(|(rebuilt, _)| *rebuilt == index)
            .map(|(_, value)| value)
    }

    /// The message at `index`, which was rebuilt.
    fn take(&mut self, index: usize) -> Value {
        let at = self.0.iter().position(|(rebuilt, _)| *rebuilt == index);
        self.0.swap_remove(at.expect("a message that is rebuilt")).1
    }
}

/// Writes `system`. With OAuth the caller's system prompt moves to the head of the first user
/// message, which is rebuilt with it: the index of that message is returned when it moved.
fn write_system(
    body: &mut Value,
    request: &Request,
    oauth: bool,
    first_user: Option<(usize, &SharedMessage)>,
    rebuilt: &mut Rebuilt,
) -> Option<usize> {
    if !oauth {
        if !request.system.is_empty() {
            body["system"] = json!([{ "type": "text", "text": request.system }]);
        }
        return None;
    }
    let first = first_user.map(|(index, message)| (index, message.json()));
    let billing = billing_header(first.and_then(|(_, json)| first_text(json)).unwrap_or(""));
    body["system"] = json!([
        { "type": "text", "text": billing },
        { "type": "text", "text": IDENTITY },
    ]);
    // The subscription endpoint rejects third-party text in `system` next to the Claude Code
    // identity, so the caller's system prompt travels at the head of the first user message.
    // Adjacent text blocks reach the model glued together: without the blank line, a prompt
    // ending in a path runs into the user's first word.
    if request.system.is_empty() {
        return None;
    }
    let (index, json) = first?;
    let mut value = json.clone();
    value["content"].as_array_mut()?.insert(
        0,
        json!({ "type": "text", "text": format!("{}\n\n", request.system) }),
    );
    value["content"][0]["cache_control"] = cache_control(PREFIX_TTL);
    rebuilt.insert(index, value);
    Some(index)
}

fn write_tools(body: &mut Value, request: &Request) {
    if !request.tools.is_empty() {
        body["tools"] = request.tools.iter().map(ToolSpec::wire).collect();
    }
}

/// The 1 h breakpoints: the last tool, and the end of `system` unless the system prompt moved
/// into the first message, which then carries it.
fn mark_prefix_breakpoints(body: &mut Value, system_moved: bool) {
    // A deferred tool cannot carry `cache_control`: the breakpoint sits on the last tool that is not.
    if let Some(last) = body["tools"].as_array_mut().and_then(|tools| {
        tools
            .iter_mut()
            .rfind(|tool| tool.get("defer_loading").is_none())
    }) {
        last["cache_control"] = cache_control(PREFIX_TTL);
    }
    if !system_moved
        && let Some(last) = body["system"]
            .as_array_mut()
            .and_then(|system| system.last_mut())
    {
        last["cache_control"] = cache_control(PREFIX_TTL);
    }
}

/// The end of the conversation: the messages from the last one that can carry a breakpoint,
/// which are rebuilt, and the 5 min breakpoint on that one.
struct Tail {
    last: Option<usize>,
    /// The index of the first message of the tail: the count of the conversation when none can
    /// carry a breakpoint.
    from: usize,
}

impl Tail {
    /// The last message that can carry a breakpoint, from the end: almost always the last
    /// message. A first message that is rebuilt (`moved_at`: the system prompt moved into it, or
    /// it holds the frozen context) can, whatever it was before.
    fn choose(messages: &Transcript, moved_at: Option<usize>) -> Self {
        let last = messages
            .rfind(|index, message| message.has_cacheable_block() || Some(index) == moved_at)
            .map(|(index, _)| index);
        Self {
            last,
            from: last.unwrap_or(messages.len()),
        }
    }

    /// Rebuilds the messages of the tail as JSON, the one that ends the history with its
    /// breakpoint.
    fn rebuild(&self, messages: &Transcript, rebuilt: &mut Rebuilt) {
        let count = messages.len();
        for (index, message) in (self.from..count).zip(messages.range(self.from, count)) {
            if !rebuilt.contains(index) {
                rebuilt.insert(index, json!(message.message()));
            }
        }
        if let Some(last) = self.last
            && let Some(value) = rebuilt.get_mut(last)
            && let Some(block) = value["content"]
                .as_array_mut()
                .into_iter()
                .flatten()
                .rev()
                .find(|block| is_cacheable(block))
        {
            // The tail block may already be the system breakpoint (a lone moved block): the 1 h
            // point stays.
            if block.get("cache_control").is_none() {
                block["cache_control"] = cache_control(TURN_TTL);
            }
        }
    }
}

/// Which conversation a call belongs to: a hash of the model and the first user message.
fn turn_key(model: &str, first_user: Option<&SharedMessage>) -> [u8; 32] {
    let mut key = Sha256::new();
    key.update(model);
    key.update([0]);
    key.update(first_user.map_or("", SharedMessage::content_json));
    key.finalize().into()
}

/// A hash of everything up to the last 1 h breakpoint, which is what the 1 h points cache: the
/// blocks of the first message up to that one when it was rebuilt for them (`head_at`).
fn prefix_digest(body: &Value, rebuilt: &Rebuilt, head_at: Option<usize>) -> [u8; 32] {
    let head = head_at
        .and_then(|index| rebuilt.get(index))
        .and_then(|first| first["content"].as_array())
        .map(|blocks| {
            let long = |block: &Value| block["cache_control"]["ttl"] == "1h";
            let end = blocks.iter().rposition(long).map_or(0, |last| last + 1);
            &blocks[..end]
        });
    Sha256::digest(canonical(json!([body["tools"], body["system"], head])).to_string()).into()
}

/// The body with the history as its `messages`: the bytes of the ones the previous request sent,
/// after the first one when that one is rebuilt, and the rebuilt ones.
fn assemble(
    body: Value,
    messages: &Transcript,
    moved_at: Option<usize>,
    tail: &Tail,
    mut rebuilt: Rebuilt,
) -> Body {
    let (from, count) = (tail.from, messages.len());
    let history = messages.prefix(&Messages, moved_at, from);
    Body::new(body, "messages", |body| {
        let mut rebuilt_item =
            |index: usize| Bytes::from(canonical(rebuilt.take(index)).to_string());
        if let Some(first) = moved_at {
            for message in messages.range(0, first) {
                body.item(Messages::item(message));
            }
            if first < from {
                body.item([rebuilt_item(first)]);
            }
        }
        body.runs(&history.runs);
        for index in from..count {
            body.item([rebuilt_item(index)]);
        }
    })
}

/// The messages as the Messages API takes them, which is how they are kept: their bytes.
struct Messages;

impl Messages {
    /// The pieces of the element of `message`, its blocks as they were serialized.
    fn item(message: &SharedMessage) -> [Bytes; 3] {
        [
            Bytes::from_static(br#"{"content":"#),
            message.content_bytes(),
            Bytes::from_static(match message.role() {
                Role::User => br#","role":"user"}"#,
                Role::Assistant => br#","role":"assistant"}"#,
            }),
        ]
    }
}

impl Assembly for Messages {
    type Variant = ();
    type Carry = ();

    fn variant(&self) {}

    fn add(&self, message: &SharedMessage, (): &mut (), items: &mut Items) {
        items.item(Self::item(message));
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

/// The first text block of a message as JSON.
fn first_text(message: &Value) -> Option<&str> {
    message["content"].as_array()?.iter().find_map(|block| {
        (block["type"] == "text")
            .then(|| block["text"].as_str())
            .flatten()
    })
}

/// The attribution header Claude Code puts in `system[0]`: a hash of the first user text.
fn billing_header(text: &str) -> String {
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
    /// The API reports thinking blocks that failed the prefix check, dropped or let through: what
    /// follows the first of them was not read from the cache, whatever the diagnostics below say.
    PrefixMismatch,
    /// Same prefix, within the TTL, yet nothing was read: too short to be cached, or evicted.
    Unexplained,
}

impl MissCause {
    fn as_str(self) -> &'static str {
        match self {
            Self::FirstTurn => "first_turn",
            Self::PrefixChanged => "prefix_changed",
            Self::TtlExpired => "ttl_expired",
            Self::PrefixMismatch => "prefix_mismatch",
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
    /// the API read nothing from the cache although a prefix was expected (or this is the first
    /// turn), or reported `prefix_mismatches` thinking blocks that failed the prefix check.
    fn observe(
        &self,
        turn: &Turn,
        usage: &Usage,
        prefix_mismatches: usize,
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
        let idle = previous
            .as_ref()
            .map(|previous| now.saturating_duration_since(previous.at));
        if prefix_mismatches > 0 {
            return Some((MissCause::PrefixMismatch, idle));
        }
        if usage.cache_read_input_tokens > 0 {
            return None;
        }
        let (Some(previous), Some(idle)) = (previous, idle) else {
            return Some((MissCause::FirstTurn, None));
        };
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
                            self.log_cache(usage, self.decoder.prefix_mismatches());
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
    fn log_cache(&self, usage: &Usage, prefix_mismatches: usize) {
        let miss = self
            .inner
            .cache
            .observe(&self.turn, usage, prefix_mismatches, Instant::now());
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
            Some((MissCause::PrefixMismatch, idle)) => tracing::warn!(
                target: "tmrw_provider::cache",
                cause = MissCause::PrefixMismatch.as_str(),
                blocks = prefix_mismatches,
                idle_secs = idle.map(|idle| idle.as_secs()),
                cache_read_input_tokens = read,
                cache_creation_input_tokens = created,
                input_tokens = usage.input_tokens,
                "thinking blocks failed the prefix check"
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

        let first = tracker.observe(&turn(1), &usage(0, 900), 0, start);
        let hit = tracker.observe(&turn(1), &usage(900, 40), 0, minutes(1));
        let changed = tracker.observe(&turn(2), &usage(0, 900), 0, minutes(2));
        let unexplained = tracker.observe(&turn(2), &usage(0, 0), 0, minutes(3));
        let expired = tracker.observe(&turn(2), &usage(0, 900), 0, minutes(3 + 61));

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

        tracker.observe(&turn(1), &usage(0, 900), 0, now);
        let miss = tracker.observe(&other, &usage(0, 900), 0, now);

        assert_eq!(miss, Some((MissCause::FirstTurn, None)));
    }

    #[test]
    fn a_block_that_failed_the_prefix_check_is_a_miss_whatever_the_cache_read() {
        let tracker = CacheTracker::default();
        let start = Instant::now();
        let minutes = |n: u64| start + Duration::from_secs(n * 60);

        tracker.observe(&turn(1), &usage(0, 900), 0, start);
        let read = tracker.observe(&turn(1), &usage(900, 40), 2, minutes(1));
        let missed = tracker.observe(&turn(1), &usage(0, 900), 1, minutes(2));
        let hit = tracker.observe(&turn(1), &usage(900, 40), 0, minutes(3));

        let cause = |miss: Option<(MissCause, Option<Duration>)>| miss.map(|miss| miss.0);
        assert_eq!(cause(read), Some(MissCause::PrefixMismatch));
        assert_eq!(cause(missed), Some(MissCause::PrefixMismatch));
        assert_eq!(hit, None);
    }

    fn binding(model: &str, thinking: Option<Value>) -> (Value, bool) {
        let mut body = json!({ "model": model });
        if let Some(thinking) = thinking {
            body["thinking"] = thinking;
        }
        let bound = bind_thinking(&mut body, model);
        (body, bound)
    }

    #[test]
    fn the_binding_goes_in_the_thinking_object_of_the_models_that_check_the_prefix() {
        let wanted = json!({
            "type": "adaptive",
            "block_binding": { "prefix_mismatch_behavior": "drop_block" },
        });
        for model in [
            "claude-fable-5-2",
            "claude-mythos-5-2",
            "claude-fable-5-1",
            "claude-mythos-5-1",
            "claude-opus-5-5",
            "claude-sonnet-5-5",
            "claude-haiku-5-5",
        ] {
            let (body, bound) = binding(model, None);
            assert!(bound, "{model}");
            assert_eq!(body["thinking"], wanted, "{model}");
            assert!(body.get("prefix_mismatch_behavior").is_none(), "{model}");
            let (adaptive, bound) = binding(model, Some(json!({ "type": "adaptive" })));
            assert!(bound && adaptive["thinking"] == wanted, "{model}");
        }
    }

    #[test]
    fn the_binding_is_not_sent_without_active_thinking_or_to_the_other_models() {
        for thinking in [
            json!({ "type": "disabled" }),
            json!({ "type": "between_tools" }),
        ] {
            let (body, bound) = binding("claude-sonnet-5-5", Some(thinking.clone()));
            assert!(!bound);
            assert_eq!(body["thinking"], thinking);
        }
        for model in [
            "claude-opus-5",
            "claude-opus-4-8",
            "claude-sonnet-4-5",
            "claude-opus-latest",
            "claude-fable",
            "gpt-5.5",
        ] {
            let (body, bound) = binding(model, None);
            assert!(!bound, "{model}");
            assert!(body.get("thinking").is_none(), "{model}");
        }
    }

    #[test]
    fn the_binding_beta_joins_the_others_the_credential_sends() {
        let beta = |credential: &Credential, binds: bool| {
            headers(credential, binds)
                .get("anthropic-beta")
                .map(|value| value.to_str().unwrap().to_owned())
        };
        let oauth = Credential::OAuth(Secret::new("token"));
        let key = Credential::ApiKey(Secret::new("key"));

        assert_eq!(beta(&oauth, false).as_deref(), Some(OAUTH_BETAS));
        assert_eq!(
            beta(&oauth, true),
            Some(format!(
                "{OAUTH_BETAS},thinking-binding-controls-2026-08-01"
            ))
        );
        assert_eq!(beta(&key, false), None);
        assert_eq!(
            beta(&key, true).as_deref(),
            Some("thinking-binding-controls-2026-08-01")
        );
    }
}
