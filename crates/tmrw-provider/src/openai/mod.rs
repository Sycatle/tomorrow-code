//! Native OpenAI Responses client: SSE streaming, ChatGPT subscription or API key (ADR 0016).
//!
//! A ChatGPT login talks to the Codex backend (`chatgpt.com/backend-api/codex`), which wants a
//! stateless request (`store: false`, encrypted reasoning carried back by the caller) and takes no
//! `max_output_tokens`. An API key talks to `api.openai.com/v1`.

mod sse;

use crate::accounts::{Account, AccountPlan, Method};
use crate::anthropic::{describe, in_account, network_error};
use crate::auth::{self, AuthStore, OAuthTokens, StoredCredential, TokenFile};
use crate::quota::{Exhausted, Quota};
use crate::secret::Secret;
use crate::shared::{Body, Fragment, Plain, WireFormat, joined};
use crate::sse::SseParser;
use crate::{
    AccountSwitch, CacheMode, Capabilities, ContentBlock, Effort, ErrorKind, Message, Provider,
    ProviderError, Request, Role, StreamEvent, ToolSpec,
};
use futures::StreamExt;
use futures::stream::{self, BoxStream};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde::Deserialize;
use serde_json::{Value, json};
use sse::Decoder;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

/// The Codex CLI's public OAuth client, which the ChatGPT subscription login belongs to.
const CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
/// Refresh only when the access token expires within this long.
const REFRESH_MARGIN_MS: u64 = 60_000;
/// Marks a `Thinking` block that carries an OpenAI reasoning item, whose JSON follows. A block
/// without it (Anthropic's) is not sent to OpenAI.
pub(crate) const REASONING_PREFIX: &str = "openai-reasoning:";
/// The Codex backend refuses an empty `instructions`.
const FALLBACK_INSTRUCTIONS: &str = "You are a coding agent running in a terminal.";

/// Where the login is looked up. With `accounts`, the named accounts of the registry, the selected
/// one first and the failover order after it. Without, in order: tmrw's own auth file (the
/// `openai` entry: a login or an opted-in API key), Codex's `auth.json`, then the fork's
/// `openai` entry. `OPENAI_API_KEY` is deliberately never read: API billing is an explicit choice.
#[derive(Debug, Clone)]
pub struct OpenAiConfig {
    /// `{api_base_url}/responses` serves an API key. `OPENAI_BASE_URL` overrides it.
    pub api_base_url: String,
    /// `{chatgpt_base_url}/responses` serves a ChatGPT login.
    pub chatgpt_base_url: String,
    pub token_url: String,
    pub tmrw_auth: AuthStore,
    pub codex_auth_path: PathBuf,
    pub fork_auth_path: PathBuf,
    pub accounts: Option<AccountPlan>,
    /// `prompt_cache_retention` (`24h`) of an API-key request; unset keeps the API default.
    pub cache_retention: Option<String>,
}

impl Default for OpenAiConfig {
    fn default() -> Self {
        Self {
            api_base_url: std::env::var("OPENAI_BASE_URL")
                .ok()
                .filter(|url| !url.is_empty())
                .map_or_else(
                    || "https://api.openai.com/v1".into(),
                    |url| url.trim_end_matches('/').to_string(),
                ),
            chatgpt_base_url: "https://chatgpt.com/backend-api/codex".into(),
            token_url: "https://auth.openai.com/oauth/token".into(),
            tmrw_auth: AuthStore::openai(AuthStore::default_path()),
            codex_auth_path: auth::codex_auth_path(),
            fork_auth_path: auth::fork_auth_path(),
            accounts: None,
            cache_retention: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct OpenAiProvider {
    inner: Arc<Inner>,
}

#[derive(Debug)]
struct Inner {
    config: OpenAiConfig,
    http: reqwest::Client,
    /// The index in the account chain that served the last request: the next one starts there.
    active: AtomicUsize,
}

enum Credential {
    ChatGpt {
        token: Secret,
        account_id: Option<String>,
    },
    ApiKey(Secret),
}

impl OpenAiProvider {
    pub fn new() -> Self {
        Self::with_config(OpenAiConfig::default())
    }

    pub fn with_config(config: OpenAiConfig) -> Self {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(30))
            .build()
            .expect("the TLS backend initializes");
        Self {
            inner: Arc::new(Inner {
                config,
                http,
                active: AtomicUsize::new(0),
            }),
        }
    }

    /// The body of an API request, for the benches and the tests.
    #[cfg(any(test, feature = "bench"))]
    pub(crate) fn api_body(&self, request: &Request) -> Body {
        self.inner.body(request, false)
    }
}

impl Default for OpenAiProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl Provider for OpenAiProvider {
    fn stream(&self, request: Request) -> BoxStream<'static, Result<StreamEvent, ProviderError>> {
        let inner = self.inner.clone();
        stream::once(async move {
            let mut switches = Vec::new();
            let opened = inner.open(&request, &mut switches).await;
            (switches, opened)
        })
        .flat_map(|(switches, opened)| {
            let rest = match opened {
                Ok(response) => decode(response).boxed(),
                Err(error) => stream::once(async move { Err(error) }).boxed(),
            };
            crate::with_switches(switches, rest)
        })
        .boxed()
    }

    fn capabilities(&self, model: &str) -> Capabilities {
        let reasoning = is_reasoning(model);
        let model = model.to_ascii_lowercase();
        Capabilities {
            cache: CacheMode::Keyed,
            deferred_tools: false,
            server_tools: false,
            effort: reasoning,
            thinking: reasoning,
            images: reads_images(&model),
            max_context: if model.starts_with("gpt-4.1") {
                1_047_576
            } else if reasoning && !model.starts_with('o') {
                272_000
            } else {
                128_000
            },
        }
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
        request: &Request,
        switches: &mut Vec<AccountSwitch>,
    ) -> Result<reqwest::Response, ProviderError> {
        let Some(plan) = &self.config.accounts else {
            let credential = self.credential().await?;
            return self
                .send(request, &credential, None)
                .await
                .map_err(|failure| failure.error);
        };
        self.open_with_accounts(request, plan, switches).await
    }

    /// Tries the accounts of the chain from the one that served last. A request moves to the
    /// next account only when the response says the ChatGPT usage limit was reached; any other
    /// failure, a transient 429 included, is returned as it is.
    async fn open_with_accounts(
        &self,
        request: &Request,
        plan: &AccountPlan,
        switches: &mut Vec<AccountSwitch>,
    ) -> Result<reqwest::Response, ProviderError> {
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
                Ok(response) => {
                    self.active.store(index, Ordering::Relaxed);
                    return Ok(response);
                }
                Err(failure) => failure,
            };
            let Some(hit) = failure.exhausted else {
                return Err(in_account(account, failure.error));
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
                "every account of the ChatGPT subscription is out of quota ({})",
                hits.join("; ")
            ),
        })
    }

    async fn account_credential(&self, account: &Account) -> Result<Credential, ProviderError> {
        match account.method {
            Method::ApiKey => match account.auth_store().load()? {
                Some(StoredCredential::ApiKey(key)) => Ok(Credential::ApiKey(key)),
                _ => Err(auth::auth_error(format!(
                    "the API key is gone: run `tmrw login --provider openai --account {} --api-key`",
                    account.name
                ))),
            },
            Method::Oauth => {
                let file = account.token_file();
                let tokens = file.read()?.ok_or_else(|| {
                    auth::auth_error(format!(
                        "no ChatGPT login in {}: sign in again with Codex, or import another store",
                        account.path.display()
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
        // A foreign file that cannot be read or parsed is skipped, not fatal.
        for file in [
            TokenFile::codex(&config.codex_auth_path),
            TokenFile::entry(&config.fork_auth_path, auth::OPENAI_KEY),
        ] {
            if let Ok(Some(tokens)) = file.read() {
                return self.fresh_access(&file, tokens).await;
            }
        }
        Err(auth::auth_error(
            "no ChatGPT subscription login found (checked tmrw's auth.json, ~/.codex/auth.json and the fork's auth.json): sign in with `codex login`, then run `tmrw auth import --source codex`",
        ))
    }

    /// Refreshes only a token that expires within the margin. The refresh token rotates and is
    /// shared with Codex or the fork, so the exchange runs under the file lock, after re-reading
    /// the file, and its result goes back to the file the login came from.
    async fn fresh_access(
        &self,
        file: &TokenFile,
        tokens: OAuthTokens,
    ) -> Result<Credential, ProviderError> {
        if tokens.expires > auth::now_ms() + REFRESH_MARGIN_MS {
            return Ok(chatgpt(file, tokens.access));
        }
        let _lock = file.lock().await?;
        let current = file
            .read()?
            .ok_or_else(|| auth::auth_error("the ChatGPT login disappeared"))?;
        if current.expires > auth::now_ms() + REFRESH_MARGIN_MS {
            return Ok(chatgpt(file, current.access));
        }
        let (renewed, id_token) = self.refresh(&current).await?;
        file.write_with_id(&renewed, id_token.as_ref())?;
        Ok(chatgpt(file, renewed.access))
    }

    /// The OAuth refresh: a form-encoded POST, which the token endpoint of OpenAI requires.
    async fn refresh(
        &self,
        tokens: &OAuthTokens,
    ) -> Result<(OAuthTokens, Option<Secret>), ProviderError> {
        let body = [
            ("grant_type", "refresh_token"),
            ("refresh_token", tokens.refresh.expose()),
            ("client_id", CLIENT_ID),
        ]
        .map(|(name, value)| format!("{name}={}", form_encode(value)))
        .join("&");
        let response = self
            .http
            .post(&self.config.token_url)
            .header("content-type", "application/x-www-form-urlencoded")
            .header("user-agent", user_agent())
            .body(body)
            .send()
            .await
            .map_err(network_error)?;
        let status = response.status();
        let text = response.text().await.map_err(network_error)?;
        if !status.is_success() {
            // Only the OAuth error code is reported: the body of a token endpoint can echo input.
            let body = serde_json::from_str::<Value>(&text).unwrap_or_default();
            let code = body["error"]["code"]
                .as_str()
                .or(body["error"].as_str())
                .unwrap_or_default();
            return Err(ProviderError {
                kind: if status.as_u16() == 429 {
                    ErrorKind::RateLimited
                } else {
                    ErrorKind::Auth
                },
                message: format!(
                    "OAuth token endpoint returned {status} {code}; sign in again with Codex"
                )
                .replace("  ", " "),
            });
        }
        #[derive(Deserialize)]
        struct Renewed {
            access_token: Secret,
            refresh_token: Option<Secret>,
            id_token: Option<Secret>,
            expires_in: Option<u64>,
        }
        let renewed: Renewed = serde_json::from_str(&text).map_err(|_| {
            auth::auth_error("OAuth token endpoint returned an unreadable response")
        })?;
        Ok((
            OAuthTokens {
                refresh: renewed
                    .refresh_token
                    .unwrap_or_else(|| tokens.refresh.clone()),
                expires: auth::now_ms() + renewed.expires_in.unwrap_or(3600) * 1000,
                access: renewed.access_token,
            },
            renewed.id_token,
        ))
    }

    /// Sends the request. With an account, the quota the response reports is stored for it,
    /// whether the request went through or not.
    async fn send(
        &self,
        request: &Request,
        credential: &Credential,
        account: Option<(&AccountPlan, &Account)>,
    ) -> Result<reqwest::Response, Failure> {
        let subscription = matches!(credential, Credential::ChatGpt { .. });
        let base = match subscription {
            true => &self.config.chatgpt_base_url,
            false => &self.config.api_base_url,
        };
        let response = self
            .body(request, subscription)
            .attach(
                self.http
                    .post(format!("{base}/responses"))
                    .headers(headers(credential, request)),
            )
            .send()
            .await
            .map_err(|error| failed(network_error(error)))?;
        let status = response.status();
        let quota = Quota::from_codex_headers(response.headers(), auth::now_ms());
        if let (Some((plan, account)), Some(quota)) = (account, &quota)
            && let Err(error) = plan
                .registry
                .record_quota(&account.provider, &account.name, quota.clone())
                .await
        {
            tracing::warn!(account = %account.name, "cannot store the quota: {}", error.message);
        }
        if status.is_success() {
            return Ok(response);
        }
        let text = response
            .text()
            .await
            .map_err(|error| failed(network_error(error)))?;
        let body = serde_json::from_str::<Value>(&text).unwrap_or_default();
        let error = match body["error"].is_object() {
            true => ApiError::from_value(&body["error"]),
            false => ApiError {
                message: body["detail"]
                    .as_str()
                    .map_or_else(|| text.chars().take(300).collect(), str::to_owned),
                ..ApiError::default()
            },
        };
        let exhausted = exhausted(status.as_u16(), subscription, quota.as_ref(), &error);
        let mut mapped = map_error(Some(status.as_u16()), &error);
        if exhausted.is_some() {
            mapped.kind = ErrorKind::QuotaExhausted;
        }
        Err(Failure {
            error: mapped,
            exhausted,
        })
    }

    fn body(&self, request: &Request, subscription: bool) -> Body {
        let reasoning = is_reasoning(&request.model);
        let tools: Vec<Value> = request
            .tools
            .iter()
            .filter(|tool| !tool.is_server())
            .filter(|tool| !tool.defer_loading || request.messages.references(&tool.name))
            .map(function_tool)
            .collect();
        let mut body = json!({
            "model": request.model,
            "instructions": match request.system.is_empty() {
                true => FALLBACK_INSTRUCTIONS,
                false => &request.system,
            },
            "stream": true,
            "store": false,
            "parallel_tool_calls": true,
        });
        if !tools.is_empty() {
            body["tools"] = tools.into();
            body["tool_choice"] = "auto".into();
        }
        if reasoning {
            body["reasoning"] = json!({ "summary": "auto" });
            if let Some(effort) = request.effort {
                body["reasoning"]["effort"] = wire_effort(&request.model, effort).into();
            }
            body["include"] = json!(["reasoning.encrypted_content"]);
        }
        if let Some(key) = &request.cache_key {
            body["prompt_cache_key"] = key.as_str().into();
        }
        if !subscription {
            if request.max_tokens > 0 {
                body["max_output_tokens"] = request.max_tokens.into();
            }
            if let Some(retention) = &self.config.cache_retention {
                body["prompt_cache_retention"] = retention.as_str().into();
            }
        }
        let input = request
            .messages
            .prefix(&Plain(Responses), None, request.messages.len());
        Body::new(body, "input", |body| body.runs(&input.runs))
    }
}

fn chatgpt(file: &TokenFile, token: Secret) -> Credential {
    Credential::ChatGpt {
        token,
        account_id: file.account_id(),
    }
}

fn failed(error: ProviderError) -> Failure {
    Failure {
        error,
        exhausted: None,
    }
}

fn user_agent() -> String {
    format!("tmrw/{}", env!("CARGO_PKG_VERSION"))
}

fn headers(credential: &Credential, request: &Request) -> HeaderMap {
    let mut headers = HeaderMap::new();
    let mut set = |name: &'static str, value: &str, sensitive: bool| {
        // A value that is not valid is sent empty and the API answers 401 instead of this
        // client panicking.
        let mut value = HeaderValue::from_str(value).unwrap_or(HeaderValue::from_static(""));
        value.set_sensitive(sensitive);
        headers.insert(HeaderName::from_static(name), value);
    };
    set("content-type", "application/json", false);
    set("accept", "text/event-stream", false);
    set("user-agent", &user_agent(), false);
    match credential {
        Credential::ApiKey(key) => {
            set("authorization", &format!("Bearer {}", key.expose()), true);
        }
        Credential::ChatGpt { token, account_id } => {
            set("authorization", &format!("Bearer {}", token.expose()), true);
            set("openai-beta", "responses=experimental", false);
            set("originator", "tmrw", false);
            if let Some(id) = account_id {
                set("chatgpt-account-id", id, false);
            }
            if let Some(key) = &request.cache_key {
                set("session_id", key, false);
            }
        }
    }
    headers
}

/// The models that reason and take `reasoning` and `include`: gpt-5 and later, Codex, o-series.
fn is_reasoning(model: &str) -> bool {
    let model = model.to_ascii_lowercase();
    model.contains("codex")
        || model.starts_with("gpt-5")
        || model.starts_with("gpt-6")
        || model
            .strip_prefix('o')
            .is_some_and(|rest| rest.starts_with(|ch: char| ch.is_ascii_digit()))
}

/// Whether the model takes images: the families since GPT-4o, and the reasoning models that are
/// not the small text-only ones (`o1-mini`, `o3-mini`, `o1-preview`). `model` is lowercase.
fn reads_images(model: &str) -> bool {
    let text_only = ["o1-mini", "o1-preview", "o3-mini"];
    if text_only.iter().any(|name| model.starts_with(name)) {
        return false;
    }
    [
        "gpt-4o", "gpt-4.1", "gpt-4.5", "gpt-5", "gpt-6", "o1", "o3", "o4",
    ]
    .iter()
    .any(|family| model.starts_with(family))
        || model.contains("codex")
}

/// The effort the model accepts: the asked one, lowered to the highest the model has.
/// gpt-5 and its Codex and mini variants stop at `high`; `xhigh` came with gpt-5.2 and
/// gpt-5.1-codex-max; `max` with gpt-5.6 and gpt-6.
fn wire_effort(model: &str, effort: Effort) -> &'static str {
    let model = model.to_ascii_lowercase();
    let version = model
        .strip_prefix("gpt-")
        .and_then(|rest| rest.split('-').next())
        .and_then(|version| version.parse::<f32>().ok());
    let highest = match version {
        Some(version) if version >= 5.6 => Effort::Max,
        Some(version) if version >= 5.2 => Effort::XHigh,
        _ if model.contains("codex-max") => Effort::XHigh,
        _ => Effort::High,
    };
    effort.min(highest).as_str()
}

fn function_tool(tool: &ToolSpec) -> Value {
    let mut parameters = tool.input_schema.clone();
    if let Some(schema) = parameters.as_object_mut() {
        schema.remove("$schema");
    }
    json!({
        "type": "function",
        "name": tool.name,
        "description": tool.description,
        "parameters": parameters,
        "strict": false,
    })
}

/// The Responses API way of writing a message.
struct Responses;

impl WireFormat for Responses {
    type Variant = ();

    fn variant(&self) {}

    fn translate(&self, message: &Message) -> Fragment {
        input(message).into()
    }
}

/// A message as Responses input items, comma-separated. Text of one turn is grouped in one
/// message item; tool calls and results are items of their own.
fn input(message: &Message) -> String {
    let mut items = Vec::new();
    let (role, kind) = match message.role {
        Role::User => ("user", "input_text"),
        Role::Assistant => ("assistant", "output_text"),
    };
    let mut text: Vec<Value> = Vec::new();
    let flush = |text: &mut Vec<Value>, items: &mut Vec<Value>| {
        if !text.is_empty() {
            items.push(json!({ "type": "message", "role": role, "content": std::mem::take(text) }));
        }
    };
    for block in &message.content {
        match block {
            ContentBlock::Text { text: part } => text.push(json!({ "type": kind, "text": part })),
            ContentBlock::Image { source } => text.push(json!({
                "type": "input_image",
                "image_url": source.data_url(),
            })),
            ContentBlock::Thinking { signature, .. } => {
                if let Some(item) = signature
                    .strip_prefix(REASONING_PREFIX)
                    .and_then(|json| serde_json::from_str::<Value>(json).ok())
                {
                    flush(&mut text, &mut items);
                    items.push(item);
                }
            }
            ContentBlock::ToolUse { id, name, input } => {
                flush(&mut text, &mut items);
                items.push(json!({
                    "type": "function_call",
                    "call_id": id,
                    "name": name,
                    "arguments": input.to_string(),
                }));
            }
            ContentBlock::ToolResult {
                tool_use_id,
                content,
                ..
            } => {
                flush(&mut text, &mut items);
                items.push(json!({
                    "type": "function_call_output",
                    "call_id": tool_use_id,
                    "output": content.text(),
                }));
            }
            // Tools the API ran itself belong to Anthropic's conversation.
            ContentBlock::ServerToolUse { .. } | ContentBlock::WebSearchToolResult { .. } => {}
        }
    }
    flush(&mut text, &mut items);
    joined(items)
}

/// What the API reports about a failure, in any of the shapes it uses: the `error` object of an
/// HTTP body, of `response.failed`, or the top level of a stream `error` event.
#[derive(Debug, Default)]
pub(crate) struct ApiError {
    kind: String,
    code: String,
    message: String,
    /// Unix seconds, when the ChatGPT usage limit opens again.
    resets_at: Option<u64>,
    resets_in_seconds: Option<u64>,
}

impl ApiError {
    pub(crate) fn from_value(value: &Value) -> Self {
        let text = |name: &str| value[name].as_str().unwrap_or_default().to_owned();
        Self {
            kind: text("type"),
            // A numeric code (a status) is not a name.
            code: text("code"),
            message: text("message"),
            resets_at: value["resets_at"].as_u64(),
            resets_in_seconds: value["resets_in_seconds"].as_u64(),
        }
    }

    /// The name of the error: its `code`, else its `type`.
    fn name(&self) -> &str {
        match self.code.is_empty() {
            true => &self.kind,
            false => &self.code,
        }
    }
}

/// A 429 that says the ChatGPT usage limit was reached: the headers when they name a rejected
/// window, else the error body. Only a subscription has such a limit, and the one failover
/// applies to. A per-minute `rate_limit_exceeded` is transient and never matches.
fn exhausted(
    status: u16,
    subscription: bool,
    quota: Option<&Quota>,
    error: &ApiError,
) -> Option<Exhausted> {
    if status != 429 || !subscription {
        return None;
    }
    if let Some(hit) = quota.and_then(Quota::rejection) {
        return Some(hit);
    }
    (error.name() == "usage_limit_reached").then(|| Exhausted {
        window: "unknown".into(),
        reset: error.resets_at.or_else(|| {
            error
                .resets_in_seconds
                .map(|seconds| auth::now_ms() / 1000 + seconds)
        }),
    })
}

pub(crate) fn map_error(status: Option<u16>, error: &ApiError) -> ProviderError {
    let kind = match (status, error.name()) {
        (_, "usage_limit_reached" | "insufficient_quota") => ErrorKind::QuotaExhausted,
        (_, "rate_limit_exceeded" | "too_many_requests") => ErrorKind::RateLimited,
        (Some(401 | 403), _)
        | (_, "invalid_api_key" | "authentication_error" | "usage_not_included") => ErrorKind::Auth,
        (Some(429), _) => ErrorKind::RateLimited,
        (Some(503 | 529), _) | (_, "server_is_overloaded" | "slow_down" | "overloaded_error") => {
            ErrorKind::Overloaded
        }
        (_, "context_length_exceeded" | "invalid_request_error") | (Some(400..=499), _) => {
            ErrorKind::InvalidRequest
        }
        _ => ErrorKind::Server,
    };
    let message = match (error.name(), error.message.is_empty()) {
        ("", _) => error.message.clone(),
        (name, true) => name.to_owned(),
        (_, false) => error.message.clone(),
    };
    ProviderError {
        kind,
        message: match status {
            Some(status) => format!("HTTP {status}: {message}"),
            None => message,
        },
    }
}

/// `application/x-www-form-urlencoded` of one value.
pub(crate) fn form_encode(value: &str) -> String {
    value
        .bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (byte as char).to_string()
            }
            _ => format!("%{byte:02X}"),
        })
        .collect()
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
                        message: "the stream ended before response.completed".into(),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn effort_is_lowered_to_what_the_model_has() {
        assert_eq!(wire_effort("gpt-5", Effort::Max), "high");
        assert_eq!(wire_effort("gpt-5-codex", Effort::XHigh), "high");
        assert_eq!(wire_effort("gpt-5.1-codex-max", Effort::Max), "xhigh");
        assert_eq!(wire_effort("gpt-5.5", Effort::Max), "xhigh");
        assert_eq!(wire_effort("gpt-5.6-terra", Effort::Max), "max");
        assert_eq!(wire_effort("gpt-6-luna", Effort::Low), "low");
        assert_eq!(wire_effort("o3", Effort::XHigh), "high");
    }

    #[test]
    fn only_reasoning_models_reason() {
        for model in [
            "gpt-5.5",
            "gpt-5-codex",
            "codex-mini-latest",
            "o3",
            "o4-mini",
            "gpt-6-luna",
        ] {
            assert!(is_reasoning(model), "{model}");
        }
        for model in ["gpt-4.1", "gpt-4o", "chatgpt-4o-latest"] {
            assert!(!is_reasoning(model), "{model}");
        }
    }

    #[test]
    fn a_form_value_is_percent_encoded() {
        assert_eq!(form_encode("a b+c/d=e.f-g_h~"), "a%20b%2Bc%2Fd%3De.f-g_h~");
    }
}
