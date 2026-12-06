//! Native OpenAI Responses client: SSE streaming, ChatGPT subscription or API key (ADR 0016).
//!
//! A ChatGPT login talks to the Codex backend (`chatgpt.com/backend-api/codex`), which wants a
//! stateless request (`store: false`, encrypted reasoning carried back by the caller) and takes no
//! `max_output_tokens`. An API key talks to `api.openai.com/v1`.
//!
//! Three things the endpoint may refuse ride on a request and are given up on the first refusal,
//! the request going again without them: the server compaction (`context_management`, the
//! `compaction_trigger` item and `/responses/compact`), and the explicit cache
//! (`prompt_cache_options` and the breakpoints on the system, on the end of the previous request
//! and on the end of the conversation),
//! which only the models from gpt-5.6 on take. The reasoning items, the compaction items and the
//! `configuration_update` items (gpt-6 and later) are carried back as the API wrote them.

#[cfg(test)]
mod simulator;
mod sse;

use crate::accounts::{Account, AccountPlan, Method};
use crate::anthropic::{describe, in_account, network_error};
use crate::auth::{self, AuthStore, OAuthTokens, StoredCredential, TokenFile};
use crate::quota::{Exhausted, Quota};
use crate::secret::Secret;
use crate::shared::{
    self, Body, Canonical, Fragment, Plain, Referenced, ToolFormat, Top, WireFormat, joined,
};
use crate::sse::SseParser;
use crate::{
    AccountSwitch, CacheMode, Capabilities, Compacted, Compaction, ContentBlock, Effort, ErrorKind,
    Message, Provider, ProviderError, Request, ResultBlock, Role, StreamEvent, ToolContent,
    ToolSpec, Transcript,
};
use bytes::Bytes;
use futures::StreamExt;
use futures::future::BoxFuture;
use futures::stream::{self, BoxStream};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde::Deserialize;
use serde_json::{Value, json};
use sse::{Decoder, compaction_block};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// The Codex CLI's public OAuth client, which the ChatGPT subscription login belongs to.
const CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
/// Refresh only when the access token expires within this long.
const REFRESH_MARGIN_MS: u64 = 60_000;
/// Marks a `Thinking` block that carries an OpenAI reasoning item, whose JSON follows. A block
/// without it (Anthropic's) is not sent to OpenAI.
pub(crate) const REASONING_PREFIX: &str = "openai-reasoning:";
/// Marks a `Thinking` block that carries an item of the server compaction, whose JSON follows:
/// opaque and encrypted, sent back as the API wrote it.
pub(crate) const COMPACTION_PREFIX: &str = "openai-compaction:";
/// Marks a `Thinking` block that carries a `configuration_update` item, whose JSON follows: the
/// effort and the output format of the session changed without touching the prefix. It lives in
/// the conversation at the place the update was made, so the journal and the replay keep it there.
pub(crate) const CONFIGURATION_PREFIX: &str = "openai-configuration:";
/// The input item that has the server compact the conversation now.
const COMPACTION_TRIGGER: &str = r#"{"type":"compaction_trigger"}"#;
/// The lifetime of an explicit cache write that is not the default one.
const LONG_TTL: &str = "12h";
/// The retention of the models that have no `prompt_cache_options` (deprecated, and the only
/// control they have), used where the explicit cache is asked for and the model cannot take it.
const FALLBACK_RETENTION: &str = "24h";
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
    /// The cache written at the places the client chooses, instead of the prefix the API caches
    /// by itself; unset keeps the implicit cache. Only the models from gpt-5.6 on take it; an
    /// older model gets `prompt_cache_retention` instead (`cache_retention`, else `24h`).
    ///
    /// The API has two independent fields here, `prompt_cache_retention` for the older models
    /// and `prompt_cache_options.ttl` for the newer ones. This client sends only one of them per
    /// request, the one the model has, so that a lifetime is never asked for twice.
    pub explicit_cache: Option<ExplicitCache>,
    /// The way to the machine that holds the refresh token of the delegated accounts; unset,
    /// the holder pushes them ([`crate::Pushed`]).
    pub holder: Option<Arc<dyn crate::TokenHolder>>,
}

/// How long an explicit cache write is kept, and what it costs: the default one (30 minutes,
/// written at 1.25 times the input price) or the long one (12 hours, 2.5 times).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheTtl {
    Standard,
    Long,
}

/// The explicit cache of the Responses API (`prompt_cache_options.mode`): a request carries
/// three breakpoints, each of which writes the cache up to there: the system, the end of the
/// previous request, which the request reads back, and the end of the conversation. The API
/// keeps at most four writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExplicitCache {
    pub ttl: CacheTtl,
}

impl ExplicitCache {
    /// The `prompt_cache_options` of a request; with `prewarm` the call only writes the cache.
    fn options(&self, prewarm: bool) -> Value {
        let mut options = json!({ "mode": "explicit" });
        if self.ttl == CacheTtl::Long {
            options["ttl"] = LONG_TTL.into();
        }
        if prewarm {
            options["prewarm"] = true.into();
        }
        options
    }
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
            explicit_cache: None,
            holder: None,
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
    /// What the endpoint refused so far.
    refused: Refused,
}

/// The optional parts of a request, and whether the endpoint has refused them: once it has, no
/// later request carries them, and the capabilities say so.
#[derive(Debug, Default)]
struct Refused {
    compaction: AtomicBool,
    cache_options: AtomicBool,
}

/// What a request carries beyond what every endpoint of the API takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Extras {
    compaction: bool,
    cache_options: bool,
}

/// What a request is sent to: the stream of the model, or the compaction of the conversation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Endpoint {
    Responses,
    Compact,
}

impl Endpoint {
    fn path(self) -> &'static str {
        match self {
            Self::Responses => "responses",
            Self::Compact => "responses/compact",
        }
    }
}

enum Credential {
    ChatGpt {
        token: Secret,
        account_id: Option<String>,
    },
    ApiKey(Secret),
}

impl OpenAiProvider {
    /// The holder's side of a delegated login of `account`: see `Inner::issue`.
    pub(crate) async fn issue(
        &self,
        account: &Account,
        after: u64,
    ) -> Result<crate::AccessToken, ProviderError> {
        self.inner.issue(account, after).await
    }

    pub fn new() -> Self {
        Self::with_config(OpenAiConfig::default())
    }

    pub fn with_config(config: OpenAiConfig) -> Self {
        let http = crate::network::client()
            .build()
            .expect("the TLS backend initializes");
        Self {
            inner: Arc::new(Inner {
                config,
                http,
                active: AtomicUsize::new(0),
                refused: Refused::default(),
            }),
        }
    }

    /// The body of an API request, for the benches and the tests.
    #[cfg(any(test, feature = "bench"))]
    pub(crate) fn api_body(&self, request: &Request) -> Body {
        let extras = self.inner.extras(request, Endpoint::Responses);
        self.inner.body(request, false, extras)
    }
}

impl Default for OpenAiProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl Provider for OpenAiProvider {
    fn effort_update(&self, model: &str, effort: Effort) -> Option<ContentBlock> {
        effort_update(model, effort)
    }

    fn fast_mode(&self, _model: &str) -> bool {
        true
    }

    fn efforts(&self, model: &str) -> Vec<Effort> {
        if !self.capabilities(model).effort {
            return Vec::new();
        }
        let highest = highest_effort(model);
        [
            Effort::Low,
            Effort::Medium,
            Effort::High,
            Effort::XHigh,
            Effort::Max,
        ]
        .into_iter()
        .filter(|effort| *effort <= highest)
        .collect()
    }

    fn stream(&self, request: Request) -> BoxStream<'static, Result<StreamEvent, ProviderError>> {
        let inner = self.inner.clone();
        stream::once(async move {
            let mut switches = Vec::new();
            let opened = inner
                .open(&request, Endpoint::Responses, &mut switches)
                .await;
            // The compaction the client asked for comes without the update of the settings,
            // which the client puts back after it.
            let restore = match request.compaction == Compaction::Trigger {
                true => Configuration::latest(&request),
                false => None,
            };
            (switches, opened, restore)
        })
        .flat_map(|(switches, opened, restore)| {
            let rest = match opened {
                Ok(response) => decode(response, Decoder::new(restore)).boxed(),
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
            server_tools: searches_web(&model),
            advisor: false,
            effort: reasoning,
            thinking: reasoning,
            images: reads_images(&model),
            tool_result_media: reads_images(&model),
            max_context: if model.starts_with("gpt-4.1") {
                1_047_576
            } else if reasoning && !model.starts_with('o') {
                272_000
            } else {
                128_000
            },
            // The reasoning of the model is what a compaction of the client would lose.
            server_compaction: reasoning && !self.inner.refused.compaction(),
            threshold_compaction: false,
            server_clearing: false,
            system_messages: false,
            min_cached_turn: 0,
            min_cacheable: 0,
            // `max_output_tokens` under 16 is a 400.
            min_output_tokens: 16,
        }
    }

    fn compact(&self, request: Request) -> BoxFuture<'static, Result<Compacted, ProviderError>> {
        let inner = self.inner.clone();
        Box::pin(async move { inner.compact(&request).await })
    }
}

/// What a caller that asked for the compaction itself gets when the endpoint does not do it:
/// without its trigger the request would be an ordinary one, and the model would answer it.
/// The caller summarizes by itself.
fn compaction_refused() -> ProviderError {
    ProviderError {
        kind: ErrorKind::InvalidRequest,
        message: "the endpoint refused the server compaction".into(),
    }
}

impl Refused {
    fn compaction(&self) -> bool {
        self.compaction.load(Ordering::Relaxed)
    }

    fn cache_options(&self) -> bool {
        self.cache_options.load(Ordering::Relaxed)
    }
}

/// A failed request: the error to report, and the exhausted window when the response says the
/// subscription ran out.
struct Failure {
    error: ProviderError,
    exhausted: Option<Exhausted>,
    /// The endpoint turned the request down as malformed: what it carried beyond the plain ones
    /// may be the reason.
    refused: bool,
}

impl Inner {
    /// Moves to another account are pushed to `switches`.
    async fn open(
        &self,
        request: &Request,
        endpoint: Endpoint,
        switches: &mut Vec<AccountSwitch>,
    ) -> Result<reqwest::Response, ProviderError> {
        let Some(plan) = &self.config.accounts else {
            let credential = self.credential().await?;
            return self
                .send(request, endpoint, &credential, None)
                .await
                .map_err(|failure| failure.error);
        };
        self.open_with_accounts(request, endpoint, plan, switches)
            .await
    }

    /// Tries the accounts of the chain from the one that served last. A request moves to the
    /// next account only when the response says the ChatGPT usage limit was reached; any other
    /// failure, a transient 429 included, is returned as it is.
    async fn open_with_accounts(
        &self,
        request: &Request,
        endpoint: Endpoint,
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
            let sent = self
                .send(request, endpoint, &credential, Some((plan, account)))
                .await;
            let failure = match sent {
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
            Method::Oauth if let Some(delegation) = account.delegation() => {
                let holder = self.config.holder.as_deref().unwrap_or(&crate::Pushed);
                let token = crate::delegation::delegated_access(holder, account, None).await?;
                Ok(Credential::ChatGpt {
                    token,
                    account_id: delegation.token.account_id,
                })
            }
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
        let tokens = self.fresh_tokens(file, tokens, 0).await?;
        Ok(chatgpt(file, tokens.access))
    }

    async fn fresh_tokens(
        &self,
        file: &TokenFile,
        tokens: OAuthTokens,
        after: u64,
    ) -> Result<OAuthTokens, ProviderError> {
        if tokens.expires > (auth::now_ms() + REFRESH_MARGIN_MS).max(after) {
            return Ok(tokens);
        }
        let _lock = file.lock().await?;
        let current = file
            .read()?
            .ok_or_else(|| auth::auth_error("the ChatGPT login disappeared"))?;
        if current.expires > (auth::now_ms() + REFRESH_MARGIN_MS).max(after) {
            return Ok(current);
        }
        let (renewed, id_token) = self.refresh(&current).await?;
        file.write_with_id(&renewed, id_token.as_ref())?;
        Ok(renewed)
    }

    /// The holder's side of a delegated ChatGPT login: its access token, renewed here when it
    /// nears its expiry, and the account it belongs to. Never the refresh token.
    pub(crate) async fn issue(
        &self,
        account: &Account,
        after: u64,
    ) -> Result<crate::AccessToken, ProviderError> {
        let file = account.token_file();
        let tokens = file
            .read()?
            .ok_or_else(|| auth::auth_error(format!("account '{}' has no login", account.name)))?;
        let tokens = self.fresh_tokens(&file, tokens, after).await?;
        Ok(crate::AccessToken {
            access: tokens.access,
            expires: tokens.expires,
            account_id: file.account_id(),
        })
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

    /// Sends the request; one the endpoint refuses as malformed goes again without the extras it
    /// refused, except where the extra is the point of it (the compaction). With an account, the
    /// quota the response reports is stored for it, whether the request went through or not.
    async fn send(
        &self,
        request: &Request,
        endpoint: Endpoint,
        credential: &Credential,
        account: Option<(&AccountPlan, &Account)>,
    ) -> Result<reqwest::Response, Failure> {
        let extras = self.extras(request, endpoint);
        if request.compaction == Compaction::Trigger
            && endpoint == Endpoint::Responses
            && !extras.compaction
        {
            return Err(failed(compaction_refused()));
        }
        let failure = match self
            .send_once(request, endpoint, credential, account, extras)
            .await
        {
            Err(failure) if failure.refused && (extras.compaction || extras.cache_options) => {
                failure
            }
            sent => return sent,
        };
        let blamed = self.refuse(extras, &failure.error);
        let compaction_lost = blamed.compaction
            && (endpoint == Endpoint::Compact || request.compaction == Compaction::Trigger);
        if compaction_lost {
            return Err(failed(compaction_refused()));
        }
        let extras = self.extras(request, endpoint);
        self.send_once(request, endpoint, credential, account, extras)
            .await
    }

    async fn send_once(
        &self,
        request: &Request,
        endpoint: Endpoint,
        credential: &Credential,
        account: Option<(&AccountPlan, &Account)>,
        extras: Extras,
    ) -> Result<reqwest::Response, Failure> {
        let subscription = matches!(credential, Credential::ChatGpt { .. });
        let base = match subscription {
            true => &self.config.chatgpt_base_url,
            false => &self.config.api_base_url,
        };
        let body = match endpoint {
            Endpoint::Responses => self.body(request, subscription, extras),
            Endpoint::Compact => self.compact_body(request),
        };
        let response = body
            .attach(
                self.http
                    .post(format!("{base}/{}", endpoint.path()))
                    .headers(headers(credential, request, endpoint)),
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
        let status = status.as_u16();
        Err(Failure {
            error: mapped,
            exhausted,
            // A conversation too long for the model is no fault of the extras.
            refused: (status == 400 && error.name() != "context_length_exceeded")
                || (endpoint == Endpoint::Compact && matches!(status, 404 | 405 | 422)),
        })
    }

    /// What `request` carries beyond the plain ones, minus what the endpoint refused.
    fn extras(&self, request: &Request, endpoint: Endpoint) -> Extras {
        match endpoint {
            Endpoint::Compact => Extras {
                compaction: !self.refused.compaction(),
                cache_options: false,
            },
            Endpoint::Responses => Extras {
                compaction: request.compaction != Compaction::Off && !self.refused.compaction(),
                cache_options: self.config.explicit_cache.is_some()
                    && takes_explicit_cache(&request.model)
                    && !self.refused.cache_options(),
            },
        }
    }

    /// Gives up on what the refusal `error` of a request that carried `carried` blames: what its
    /// message names, else all of it. Returns what was given up.
    fn refuse(&self, carried: Extras, error: &ProviderError) -> Extras {
        let message = error.message.to_ascii_lowercase();
        let names = |words: &[&str]| words.iter().any(|word| message.contains(word));
        let named = Extras {
            compaction: carried.compaction
                && names(&["context_management", "compaction", "compact_threshold"]),
            cache_options: carried.cache_options && names(&["prompt_cache", "breakpoint"]),
        };
        let blamed = match named.compaction || named.cache_options {
            true => named,
            false => carried,
        };
        if blamed.compaction {
            self.refused.compaction.store(true, Ordering::Relaxed);
        }
        if blamed.cache_options {
            self.refused.cache_options.store(true, Ordering::Relaxed);
        }
        blamed
    }

    /// The conversation compacted by `/responses/compact`: what the model keeps of it, as the
    /// items to send back in its place.
    async fn compact(&self, request: &Request) -> Result<Compacted, ProviderError> {
        if self.refused.compaction() {
            return Err(compaction_refused());
        }
        let mut switches = Vec::new();
        let response = self.open(request, Endpoint::Compact, &mut switches).await?;
        let text = response.text().await.map_err(network_error)?;
        let reply: Value = serde_json::from_str(&text).map_err(|error| ProviderError {
            kind: ErrorKind::Server,
            message: format!("the compaction is not JSON: {error}"),
        })?;
        let mut blocks: Vec<ContentBlock> = reply["output"]
            .as_array()
            .into_iter()
            .flatten()
            .map(compaction_block)
            .collect();
        if blocks.is_empty() {
            return Err(ProviderError {
                kind: ErrorKind::Server,
                message: "the compaction came back with no item".into(),
            });
        }
        // The endpoint took the updates out of the conversation: they go back after its window.
        if let Some(update) = Configuration::latest(request) {
            blocks.push(update.block());
        }
        Ok(Compacted {
            blocks,
            usage: sse::usage(&reply["usage"]),
        })
    }

    /// The body of `/responses/compact`: the conversation alone. The instructions are left out,
    /// so that the window it returns keeps the prefix the next request has, and so are the
    /// `configuration_update` items, which the endpoint rejects (they come back in
    /// [`Self::compact`]). It carries no `prompt_cache_options`, whose `ttl` the endpoint only
    /// takes as `30m`: the long lifetime of [`CacheTtl::Long`] never goes there.
    fn compact_body(&self, request: &Request) -> Body {
        let top = json!({ "model": request.model });
        let input = request.messages.prefix(
            &Plain(Responses {
                updates: false,
                blocks: false,
            }),
            None,
            request.messages.len(),
        );
        Body::new(top, "input", |body| body.runs(&input.runs))
    }

    fn body(&self, request: &Request, subscription: bool, extras: Extras) -> Body {
        let reasoning = is_reasoning(&request.model);
        let tools = request.tools.written(&Tools(Referenced::of(request)));
        let explicit = self.config.explicit_cache.filter(|_| extras.cache_options);
        // The system goes in the input, as a message of the developer, where a breakpoint can
        // hold it (`instructions` cannot) or where the model would put `instructions` after the
        // input, out of any cache. A subscription keeps a stand-in: the Codex backend refuses an
        // empty `instructions`.
        let developer = Developer::of(
            &request.system,
            explicit.is_some() || appends_instructions_after_input(&request.model),
        );
        let mut body = json!({
            "model": request.model,
            "stream": true,
            "store": false,
            "parallel_tool_calls": true,
        });
        let instructions = match (&developer, subscription) {
            (Some(_), false) => None,
            (Some(_), true) => Some(FALLBACK_INSTRUCTIONS),
            (None, _) if request.system.is_empty() => Some(FALLBACK_INSTRUCTIONS),
            (None, _) => Some(&*request.system),
        };
        if let Some(instructions) = instructions {
            body["instructions"] = instructions.into();
        }
        if tools.is_some() {
            body["tool_choice"] = "auto".into();
        }
        if reasoning {
            body["reasoning"] = if request.thinking.summaries {
                json!({ "summary": "auto" })
            } else {
                json!({})
            };
            if let Some(effort) = request.effort {
                body["reasoning"]["effort"] = wire_effort(&request.model, effort).into();
            }
            body["include"] = json!(["reasoning.encrypted_content"]);
        }
        // `/fast`: the priority tier, as the fast mode of Codex (decision L12-3).
        if request.fast {
            body["service_tier"] = "priority".into();
        }
        if let Some(key) = &request.cache_key {
            body["prompt_cache_key"] = key.as_str().into();
        }
        if let (Compaction::Threshold(at), true) = (request.compaction, extras.compaction) {
            body["context_management"] = json!([{ "type": "compaction", "compact_threshold": at }]);
        }
        if let Some(cache) = explicit {
            body["prompt_cache_options"] = cache.options(request.prewarm);
        }
        if !subscription {
            if request.max_tokens > 0 {
                body["max_output_tokens"] = request.max_tokens.into();
            }
            // The options and the retention are two fields of the API, and a model that takes
            // the options has no use of the retention: a request carries the one of its model.
            let retention = match (explicit, &self.config.explicit_cache) {
                (Some(_), _) => None,
                (None, Some(_)) if takes_explicit_cache(&request.model) => None,
                (None, Some(_)) => Some(
                    self.config
                        .cache_retention
                        .as_deref()
                        .unwrap_or(FALLBACK_RETENTION),
                ),
                (None, None) => self.config.cache_retention.as_deref(),
            };
            if let Some(retention) = retention {
                body["prompt_cache_retention"] = retention.into();
            }
        }
        // The explicit cache reads at the breakpoints of the incoming request, so each request
        // carries the end of the previous one too: the messages marked go apart, and the ones
        // before the first keep the bytes they already are, as the previous request left them.
        let wire = Responses {
            updates: takes_configuration_updates(&request.model),
            blocks: explicit.is_some(),
        };
        let end = request.messages.len();
        let marks = explicit.and_then(|_| Breakpoints::of(&request.messages, wire));
        let head_end = match &marks {
            None => end,
            Some(marks) => marks.head_end(end),
        };
        let head = request.messages.prefix(&Plain(wire), None, head_end);
        let trigger = request.compaction == Compaction::Trigger && extras.compaction;
        let top = Top::from(body).with("tools", tools.as_ref().clone());
        Body::new(top, "input", |body| {
            if let Some(developer) = &developer {
                body.item([developer.bytes(explicit.is_some())]);
            }
            body.runs(&head.runs);
            if let Some(marks) = marks {
                marks.write(body, &request.messages, wire);
            }
            if trigger {
                body.item([Bytes::from_static(COMPACTION_TRIGGER.as_bytes())]);
            }
        })
    }
}

/// The system of a request as a message of the developer, the first of the input.
struct Developer<'a> {
    system: &'a str,
}

impl<'a> Developer<'a> {
    /// The message for `system`, when it is wanted in the input and there is one.
    fn of(system: &'a str, wanted: bool) -> Option<Self> {
        (wanted && !system.is_empty()).then_some(Self { system })
    }

    /// The message as JSON; with `marked`, a breakpoint ends it, which makes the tools and the
    /// system the first thing the explicit cache reads and writes.
    fn bytes(&self, marked: bool) -> Bytes {
        let mut block = json!({ "type": "input_text", "text": self.system });
        if marked {
            block["prompt_cache_breakpoint"] = breakpoint_mark();
        }
        let item = json!({ "type": "message", "role": "developer", "content": [block] });
        Bytes::from(joined(vec![item]))
    }
}

/// The breakpoints of an explicit-cache request in its conversation, besides the one of the
/// system: the end of the previous request, and the end of this one. The API reads the cache at
/// the first two and the latest 50 breakpoints of the incoming request and writes at up to four,
/// so a request marks the end of the one before it (which that one wrote) to read what it left,
/// and its own end to write what the next one reads.
struct Breakpoints {
    /// The message that ended the previous request, the user message before the last answer of
    /// the model, with its index and its items marked; `None` when it has none to mark.
    previous: Option<(usize, Vec<Value>)>,
    /// The items of the last message, marked.
    last: Vec<Value>,
}

impl Breakpoints {
    /// The breakpoints of `messages`; `None` for a conversation with no message.
    fn of(messages: &Transcript, wire: Responses) -> Option<Self> {
        let end = messages.len();
        let last = messages.last()?;
        Some(Self {
            previous: Self::previous(messages, end, wire),
            last: breakpoint(wire.items(&last.message())),
        })
    }

    fn previous(messages: &Transcript, end: usize, wire: Responses) -> Option<(usize, Vec<Value>)> {
        let (answer, _) = messages
            .rfind(|at, message| at + 1 < end && matches!(message.role(), Role::Assistant))?;
        let at = answer.checked_sub(1)?;
        let message = messages.range(at, answer).into_iter().next()?;
        if !matches!(message.role(), Role::User) {
            return None;
        }
        let mut items = wire.items(&message.message());
        place(&mut items).then_some((at, items))
    }

    /// Where the messages that go as they were end: before the first one marked.
    fn head_end(&self, end: usize) -> usize {
        self.previous.as_ref().map_or(end - 1, |(at, _)| *at)
    }

    /// Adds the marked messages and what lies between them to `body`, after the head.
    ///
    /// The messages between the two cost one translation each, kept by the messages themselves
    /// (the answer of the model, and what it holds): they are not worth an anchor of the prefix
    /// cache, whose start would change with each request.
    fn write(self, body: &mut Body, messages: &Transcript, wire: Responses) {
        if let Some((at, previous)) = self.previous {
            body.item([Bytes::from(joined(previous))]);
            for message in messages.range(at + 1, messages.len() - 1) {
                body.item([message.wire(&wire).plain()]);
            }
        }
        body.item([Bytes::from(joined(self.last))]);
    }
}

/// The breakpoint of the explicit cache: its lifetime is the one of the request.
fn breakpoint_mark() -> Value {
    json!({ "mode": "explicit" })
}

/// `items` with the cache breakpoint on the last content block that takes one: the last
/// `input_*` block of a message, or the result of a tool call, which is read as one block of
/// text. Reasoning items, calls and the messages of the model have none; the search goes back to
/// the item before them.
fn breakpoint(mut items: Vec<Value>) -> Vec<Value> {
    place(&mut items);
    items
}

/// Puts the breakpoint on the last item of `items` that takes one; whether there was one.
fn place(items: &mut [Value]) -> bool {
    items.iter_mut().rev().any(mark)
}

/// Puts the breakpoint on the last block of `item` when the API takes it there.
fn mark(item: &mut Value) -> bool {
    match item["type"].as_str() {
        Some("message") => {
            let block = item["content"]
                .as_array_mut()
                .and_then(|blocks| blocks.last_mut());
            match block {
                Some(block)
                    if block["type"]
                        .as_str()
                        .is_some_and(|kind| kind.starts_with("input_")) =>
                {
                    block["prompt_cache_breakpoint"] = breakpoint_mark();
                    true
                }
                _ => false,
            }
        }
        Some("function_call_output") => {
            as_blocks(item);
            match item["output"]
                .as_array_mut()
                .and_then(|blocks| blocks.last_mut())
            {
                Some(block) => {
                    block["prompt_cache_breakpoint"] = breakpoint_mark();
                    true
                }
                None => false,
            }
        }
        _ => false,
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
        refused: false,
    }
}

fn user_agent() -> String {
    format!("tmrw/{}", env!("CARGO_PKG_VERSION"))
}

fn headers(credential: &Credential, request: &Request, endpoint: Endpoint) -> HeaderMap {
    let mut headers = HeaderMap::new();
    let mut set = |name: &'static str, value: &str, sensitive: bool| {
        // A value that is not valid is sent empty and the API answers 401 instead of this
        // client panicking.
        let mut value = HeaderValue::from_str(value).unwrap_or(HeaderValue::from_static(""));
        value.set_sensitive(sensitive);
        headers.insert(HeaderName::from_static(name), value);
    };
    set("content-type", "application/json", false);
    set(
        "accept",
        match endpoint {
            Endpoint::Responses => "text/event-stream",
            Endpoint::Compact => "application/json",
        },
        false,
    );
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

/// Whether the Responses API runs its `web_search` tool for the model: the families since GPT-4o
/// but the nano ones, and the reasoning models since o3 but `o3-mini`. `model` is lowercase.
fn searches_web(model: &str) -> bool {
    if model.contains("nano") || model.starts_with("o3-mini") {
        return false;
    }
    ["gpt-4o", "gpt-4.1", "gpt-5", "gpt-6", "o3", "o4"]
        .iter()
        .any(|family| model.starts_with(family))
        || model.contains("codex")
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
    effort.min(highest_effort(model)).as_str()
}

/// The highest effort `model` has.
fn highest_effort(model: &str) -> Effort {
    let model = model.to_ascii_lowercase();
    match gpt_version(&model) {
        Some(version) if version >= (5, 6) => Effort::Max,
        Some(version) if version >= (5, 2) => Effort::XHigh,
        _ if model.contains("codex-max") => Effort::XHigh,
        _ => Effort::High,
    }
}

/// The `(major, minor)` of a `gpt-<major>[.<minor>]…` model: `gpt-5.6-terra` is `(5, 6)`,
/// `gpt-6-luna` `(6, 0)`. `None` for the other families.
fn gpt_version(model: &str) -> Option<(u32, u32)> {
    let lower = model.to_ascii_lowercase();
    let version = lower.strip_prefix("gpt-")?.split('-').next()?;
    let (major, minor) = version.split_once('.').unwrap_or((version, "0"));
    Some((major.parse().ok()?, minor.parse().ok()?))
}

/// The models that take `prompt_cache_options` and the explicit breakpoints: gpt-5.6 and later.
/// The earlier ones have the implicit cache and `prompt_cache_retention`.
fn takes_explicit_cache(model: &str) -> bool {
    gpt_version(model).is_some_and(|version| version >= (5, 6))
}

/// The models that append the top-level `instructions` after the `input`, beyond any breakpoint,
/// and bill them uncached on every request: gpt-6.2 and later. The API documents the first
/// developer message of the `input` as the place of instructions that are reused
/// (developers.openai.com/api/docs/guides/prompt-caching).
fn appends_instructions_after_input(model: &str) -> bool {
    gpt_version(model).is_some_and(|version| version >= (6, 2))
}

/// The models that take `configuration_update` items (the effort and the output format changed
/// without touching the prefix): gpt-6 and later.
fn takes_configuration_updates(model: &str) -> bool {
    gpt_version(model).is_some_and(|version| version >= (6, 0))
}

/// The block that has the effort of the session change from here, for a conversation on `model`:
/// it goes into the conversation ahead of the next message of the user, where the API reads it,
/// and the request-level effort stays what it was when the conversation began, which is what
/// keeps the prefix (and its cache) as it is. `None` for a model that has no such item: its
/// effort can only change with the request, and the prefix with it.
pub fn effort_update(model: &str, effort: Effort) -> Option<ContentBlock> {
    takes_configuration_updates(model).then(|| {
        Configuration {
            effort: Some(wire_effort(model, effort).to_owned()),
            format: None,
        }
        .block()
    })
}

/// The settings of a conversation a `configuration_update` item sets, and that stay in effect
/// until a later one replaces them: the reasoning effort and the output format.
#[derive(Debug, Clone, Default, PartialEq)]
struct Configuration {
    effort: Option<String>,
    /// `text.format`, kept as the API wrote it.
    format: Option<Value>,
}

impl Configuration {
    /// What a `configuration_update` item sets; the fields it leaves out are not set.
    fn of(item: &Value) -> Self {
        Self {
            effort: item["reasoning"]["effort"].as_str().map(str::to_owned),
            format: Some(item["text"]["format"].clone()).filter(|format| !format.is_null()),
        }
    }

    /// `self` as it is once `later` came after it: each field is the last one set.
    fn then(self, later: Self) -> Self {
        Self {
            effort: later.effort.or(self.effort),
            format: later.format.or(self.format),
        }
    }

    /// The settings the conversation of `request` ends up with, when its model takes the update
    /// items and the conversation holds some.
    fn latest(request: &Request) -> Option<Self> {
        if !takes_configuration_updates(&request.model) {
            return None;
        }
        let mut latest = None::<Self>;
        for message in request.messages.iter() {
            for block in &message.message().content {
                let ContentBlock::Thinking { signature, .. } = block else {
                    continue;
                };
                let Some(item) = signature
                    .strip_prefix(CONFIGURATION_PREFIX)
                    .and_then(|json| serde_json::from_str::<Value>(json).ok())
                else {
                    continue;
                };
                latest = Some(latest.unwrap_or_default().then(Self::of(&item)));
            }
        }
        latest
    }

    fn item(&self) -> Value {
        let mut item = json!({ "type": "configuration_update" });
        if let Some(effort) = &self.effort {
            item["reasoning"] = json!({ "effort": effort });
        }
        if let Some(format) = &self.format {
            item["text"] = json!({ "format": format });
        }
        item
    }

    /// The block of the conversation that holds the update.
    fn block(&self) -> ContentBlock {
        ContentBlock::Thinking {
            thinking: String::new(),
            signature: format!("{CONFIGURATION_PREFIX}{}", self.item()),
        }
    }
}

/// The tools as the Responses API takes them: functions, the deferred ones only once referenced,
/// and the API's own `web_search` for `WebSearch`.
#[derive(Clone, PartialEq)]
struct Tools(Referenced);

impl ToolFormat for Tools {
    type Wire = Option<Canonical>;

    fn write(&self, specs: &[ToolSpec]) -> Option<Canonical> {
        shared::array(
            self.0
                .sent(specs)
                .filter_map(|tool| match tool.is_server() {
                    true => server_tool(tool),
                    false => Some(function_tool(tool)),
                })
                .collect(),
        )
    }
}

/// The Responses form of a tool the API runs itself: Anthropic's `web_search` becomes OpenAI's.
/// The Responses API only takes domains to keep, not domains to leave out: with blocked domains
/// the tool is not sent, as nothing would keep them out of the results.
fn server_tool(tool: &ToolSpec) -> Option<Value> {
    let definition = &tool.input_schema;
    let search = definition["name"] == "web_search"
        || definition["type"]
            .as_str()
            .is_some_and(|kind| kind.starts_with("web_search"));
    let blocked = definition["blocked_domains"]
        .as_array()
        .is_some_and(|domains| !domains.is_empty());
    if !search || blocked {
        return None;
    }
    let mut wire = json!({ "type": "web_search" });
    if let Some(allowed) = definition["allowed_domains"]
        .as_array()
        .filter(|domains| !domains.is_empty())
    {
        wire["filters"] = json!({ "allowed_domains": allowed });
    }
    Some(wire)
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
#[derive(Clone, Copy)]
struct Responses {
    /// The `configuration_update` items go out: the model takes them (gpt-6 and later), and the
    /// request is not the one of `/responses/compact`, which rejects them.
    updates: bool,
    /// The output of a tool call goes as blocks, the form a breakpoint can end: the explicit cache
    /// marks a result without changing a byte of it, so the one it marked in a request is the same
    /// in the next, where it is no longer marked.
    blocks: bool,
}

impl Responses {
    /// What `message` writes: its items, the outputs of tool calls as blocks when `blocks`.
    fn items(&self, message: &Message) -> Vec<Value> {
        let mut items = items(message, self.updates);
        if self.blocks {
            items.iter_mut().for_each(as_blocks);
        }
        items
    }
}

impl WireFormat for Responses {
    type Variant = (bool, bool);

    fn variant(&self) -> (bool, bool) {
        (self.updates, self.blocks)
    }

    fn translate(&self, message: &Message) -> Fragment {
        joined(self.items(message)).into()
    }
}

/// The output of a tool call written as a list of blocks, which a breakpoint can end, in place
/// of the text it is by default.
fn as_blocks(item: &mut Value) {
    if item["type"] == "function_call_output"
        && let Some(text) = item["output"].as_str()
    {
        item["output"] = json!([{ "type": "input_text", "text": text }]);
    }
}

/// The item a `Thinking` block carries: a reasoning item, an item of the compaction or a
/// `configuration_update`, which go back as the API wrote them. A signature of another provider
/// carries none, and an update goes only where `updates` allows it.
fn carried_item(signature: &str, updates: bool) -> Option<Value> {
    let parse = |json: &str| serde_json::from_str::<Value>(json).ok();
    if let Some(json) = signature.strip_prefix(REASONING_PREFIX) {
        return parse(json);
    }
    if let Some(json) = signature.strip_prefix(COMPACTION_PREFIX) {
        // The API documents these three fields as input; the others (`created_by`) it only
        // writes.
        let item = parse(json)?;
        let mut kept =
            json!({ "type": "compaction", "encrypted_content": item["encrypted_content"] });
        if let Some(id) = item.get("id").filter(|id| id.is_string()) {
            kept["id"] = id.clone();
        }
        return Some(kept);
    }
    signature
        .strip_prefix(CONFIGURATION_PREFIX)
        .filter(|_| updates)
        .and_then(parse)
}

/// The `output` of a `function_call_output`: the text, or, when the tool read an image or a PDF,
/// the list of parts the API takes there.
fn output(content: &ToolContent) -> Value {
    let ToolContent::Blocks(blocks) = content else {
        return content.text().into();
    };
    if !content.has_media() {
        return content.text().into();
    }
    blocks
        .iter()
        .map(|block| match block {
            ResultBlock::Image { source } => {
                json!({ "type": "input_image", "image_url": source.data_url() })
            }
            ResultBlock::Document { source } => json!({
                "type": "input_file",
                "filename": "document.pdf",
                "file_data": source.data_url(),
            }),
            other => json!({ "type": "input_text", "text": other.text() }),
        })
        .collect()
}

/// A message as Responses input items. Text of one turn is grouped in one message item; tool
/// calls and results are items of their own. The `configuration_update` items go out only with
/// `updates`.
fn items(message: &Message, updates: bool) -> Vec<Value> {
    let mut items = Vec::new();
    let (role, kind) = match message.role {
        Role::User => ("user", "input_text"),
        Role::Assistant => ("assistant", "output_text"),
        // The system messages of the middle of a conversation are Anthropic's.
        Role::System => return items,
    };
    let mut text: Vec<Value> = Vec::new();
    let flush = |text: &mut Vec<Value>, items: &mut Vec<Value>| {
        if !text.is_empty() {
            items.push(json!({ "type": "message", "role": role, "content": std::mem::take(text) }));
        }
    };
    for block in &message.content {
        match block {
            ContentBlock::Text { text: part, .. } => {
                text.push(json!({ "type": kind, "text": part }))
            }
            ContentBlock::Image { source } => text.push(json!({
                "type": "input_image",
                "image_url": source.data_url(),
            })),
            ContentBlock::Thinking { signature, .. } => {
                if let Some(item) = carried_item(signature, updates) {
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
                    // The API refuses a call with no arguments: `{}` stands for them.
                    "arguments": match input {
                        serde_json::Value::Null => "{}".into(),
                        input => input.to_string(),
                    },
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
                    "output": output(content),
                }));
            }
            // Tools the API ran itself and its summary belong to Anthropic's conversation.
            ContentBlock::ServerToolUse { .. }
            | ContentBlock::WebSearchToolResult { .. }
            | ContentBlock::AdvisorToolResult { .. }
            | ContentBlock::Compaction { .. }
            | ContentBlock::MessageOptions { .. }
            | ContentBlock::ToolAddition { .. }
            | ContentBlock::ToolRemoval { .. } => {}
        }
    }
    flush(&mut text, &mut items);
    items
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
    decoder: Decoder,
) -> impl futures::Stream<Item = Result<StreamEvent, ProviderError>> {
    let state = Decoding {
        body: response
            .bytes_stream()
            .map(|chunk| chunk.map(|bytes| bytes.to_vec()))
            .boxed(),
        parser: SseParser::default(),
        decoder,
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
    fn the_efforts_offered_stop_at_the_highest_the_model_has() {
        let provider = OpenAiProvider::with_config(OpenAiConfig::default());
        let up_to = |model: &str| provider.efforts(model).last().copied();

        assert_eq!(up_to("gpt-5"), Some(Effort::High));
        assert_eq!(up_to("gpt-5.5"), Some(Effort::XHigh));
        assert_eq!(up_to("gpt-6-luna"), Some(Effort::Max));
        assert_eq!(provider.efforts("gpt-6-luna")[0], Effort::Low);
        assert!(provider.efforts("gpt-4.1").is_empty());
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

    fn provider(explicit_cache: Option<ExplicitCache>) -> OpenAiProvider {
        OpenAiProvider::with_config(OpenAiConfig {
            explicit_cache,
            cache_retention: Some("24h".into()),
            ..OpenAiConfig::default()
        })
    }

    fn asking(compaction: Compaction) -> Request {
        let say = |role, text: &str| -> crate::SharedMessage {
            Message {
                role,
                content: vec![ContentBlock::text(text)],
            }
            .into()
        };
        Request {
            model: "gpt-5.5".into(),
            system: "Be brief.".into(),
            messages: vec![
                say(Role::User, "one"),
                say(Role::Assistant, "two"),
                say(Role::User, "three"),
            ]
            .into(),
            compaction,
            ..Request::default()
        }
    }

    fn sent(provider: &OpenAiProvider, request: &Request) -> Value {
        serde_json::from_str(&provider.api_body(request).text()).expect("the body is JSON")
    }

    #[test]
    fn a_request_without_extras_carries_none() {
        let body = sent(&provider(None), &asking(Compaction::Off));

        for name in ["context_management", "prompt_cache_options"] {
            assert!(body.get(name).is_none(), "{name}");
        }
        assert_eq!(body["input"].as_array().map(Vec::len), Some(3));
        assert!(body.to_string().find("prompt_cache_breakpoint").is_none());
        assert_eq!(body["prompt_cache_retention"], "24h");
    }

    #[test]
    fn a_threshold_has_the_server_compact_by_itself() {
        let body = sent(&provider(None), &asking(Compaction::Threshold(200_000)));

        assert_eq!(
            body["context_management"],
            json!([{ "type": "compaction", "compact_threshold": 200_000 }])
        );
        assert_eq!(body["input"].as_array().map(Vec::len), Some(3));
    }

    #[test]
    fn a_trigger_ends_the_input_and_names_no_threshold() {
        let body = sent(&provider(None), &asking(Compaction::Trigger));

        let input = body["input"].as_array().unwrap();
        assert_eq!(input.len(), 4);
        assert_eq!(input[3], json!({ "type": "compaction_trigger" }));
        assert!(body.get("context_management").is_none());
    }

    /// `request` on a model that has the explicit cache.
    fn explicit(request: Request) -> Request {
        Request {
            model: "gpt-5.6-terra".into(),
            ..request
        }
    }

    #[test]
    fn the_explicit_cache_marks_the_system_the_previous_end_and_the_end_of_the_conversation() {
        let cache = ExplicitCache {
            ttl: CacheTtl::Standard,
        };
        let request = explicit(asking(Compaction::Off));
        let plain = sent(&provider(None), &request);
        let body = sent(&provider(Some(cache)), &request);

        assert_eq!(body["prompt_cache_options"], json!({ "mode": "explicit" }));
        // The system leads the input as a developer message that a breakpoint can end; the
        // conversation follows, marked after the first message (the end of the previous request)
        // and after the last one.
        let input = body["input"].as_array().unwrap();
        assert_eq!(input.len(), 4);
        assert!(body.get("instructions").is_none());
        assert_eq!(input[0]["role"], "developer");
        assert_eq!(input[0]["content"][0]["text"], "Be brief.");
        let mark = json!({ "mode": "explicit" });
        for at in [0, 1, 3] {
            assert_eq!(input[at]["content"][0]["prompt_cache_breakpoint"], mark);
            assert!(input[at].get("prompt_cache_breakpoint").is_none());
        }
        assert!(
            input[2]["content"][0]
                .get("prompt_cache_breakpoint")
                .is_none()
        );
        for (at, was) in [(1, 0), (2, 1), (3, 2)] {
            let mut item = input[at].clone();
            if let Some(block) = item["content"][0].as_object_mut() {
                block.remove("prompt_cache_breakpoint");
            }
            assert_eq!(item, plain["input"][was], "only the breakpoint is added");
        }
        assert_eq!(plain["instructions"], "Be brief.");
        assert!(
            body.get("prompt_cache_retention").is_none(),
            "a model with the options has no use of the retention"
        );
    }

    #[test]
    fn a_subscription_keeps_a_stand_in_for_the_instructions_the_codex_backend_wants() {
        let cache = ExplicitCache {
            ttl: CacheTtl::Standard,
        };
        let request = explicit(asking(Compaction::Off));

        let provider = provider(Some(cache));
        let extras = provider.inner.extras(&request, Endpoint::Responses);

        let body: Value =
            serde_json::from_str(&provider.inner.body(&request, true, extras).text()).unwrap();

        assert_eq!(body["instructions"], FALLBACK_INSTRUCTIONS);
        assert_eq!(body["input"][0]["content"][0]["text"], "Be brief.");
    }

    #[test]
    fn the_models_that_append_the_instructions_get_them_in_the_input() {
        for (model, in_input) in [
            ("gpt-5.6-terra", false),
            ("gpt-6.1-sol", false),
            ("gpt-6.2-sol", true),
            ("gpt-6.3-sol", true),
            ("gpt-7-sol", true),
            ("gpt-5.5", false),
            ("o3", false),
        ] {
            assert_eq!(appends_instructions_after_input(model), in_input, "{model}");
        }
        let request = Request {
            model: "gpt-6.2-sol".into(),
            ..asking(Compaction::Off)
        };

        let body = sent(&provider(None), &request);

        assert!(body.get("instructions").is_none());
        let input = body["input"].as_array().unwrap();
        assert_eq!(input.len(), 4);
        assert_eq!(input[0]["role"], "developer");
        assert!(
            !body.to_string().contains("prompt_cache_breakpoint"),
            "no explicit cache, no breakpoint"
        );
        let empty = Request {
            system: "".into(),
            ..request
        };
        let body = sent(&provider(None), &empty);
        assert_eq!(body["instructions"], FALLBACK_INSTRUCTIONS);
        assert_eq!(body["input"].as_array().map(Vec::len), Some(3));
    }

    #[test]
    fn a_first_request_has_no_previous_end_to_mark() {
        let cache = ExplicitCache {
            ttl: CacheTtl::Standard,
        };
        let mut request = explicit(asking(Compaction::Off));
        request.messages = vec![request.messages.last().unwrap().clone()].into();

        let body = sent(&provider(Some(cache)), &request);

        let input = body["input"].as_array().unwrap();
        assert_eq!(input.len(), 2);
        assert_eq!(
            body.to_string().matches("prompt_cache_breakpoint").count(),
            2
        );
    }

    #[test]
    fn a_tool_result_carries_the_breakpoint_in_its_own_blocks() {
        let cache = ExplicitCache {
            ttl: CacheTtl::Standard,
        };
        let mut request = explicit(asking(Compaction::Off));
        let result: crate::SharedMessage = Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: "call_1".into(),
                content: "done".into(),
                is_error: false,
            }],
        }
        .into();
        request.messages = vec![result].into();

        let body = sent(&provider(Some(cache)), &request);

        let output = &body["input"][1]["output"];
        assert_eq!(
            output,
            &json!([{
                "type": "input_text",
                "text": "done",
                "prompt_cache_breakpoint": { "mode": "explicit" }
            }])
        );
    }

    #[test]
    fn a_model_without_the_options_keeps_the_retention() {
        let cache = ExplicitCache {
            ttl: CacheTtl::Standard,
        };
        let request = asking(Compaction::Off);

        let body = sent(&provider(Some(cache)), &request);

        assert!(body.get("prompt_cache_options").is_none());
        assert!(!body.to_string().contains("prompt_cache_breakpoint"));
        assert_eq!(body["prompt_cache_retention"], "24h");
        let unset = OpenAiProvider::with_config(OpenAiConfig {
            explicit_cache: Some(cache),
            ..OpenAiConfig::default()
        });
        assert_eq!(sent(&unset, &request)["prompt_cache_retention"], "24h");
    }

    #[test]
    fn the_models_that_take_the_options_and_the_updates() {
        for (model, explicit, updates) in [
            ("gpt-5.5", false, false),
            ("gpt-5.6-terra", true, false),
            ("gpt-5.10", true, false),
            ("gpt-6-luna", true, true),
            ("gpt-4.1", false, false),
            ("o3", false, false),
        ] {
            assert_eq!(takes_explicit_cache(model), explicit, "{model}");
            assert_eq!(takes_configuration_updates(model), updates, "{model}");
        }
    }

    #[test]
    fn the_long_ttl_and_the_prewarm_ride_on_the_options() {
        let cache = ExplicitCache {
            ttl: CacheTtl::Long,
        };
        let request = Request {
            prewarm: true,
            ..explicit(asking(Compaction::Off))
        };

        let body = sent(&provider(Some(cache)), &request);

        assert_eq!(
            body["prompt_cache_options"],
            json!({ "mode": "explicit", "ttl": "12h", "prewarm": true })
        );
    }

    #[test]
    fn the_trigger_comes_after_the_breakpoint() {
        let cache = ExplicitCache {
            ttl: CacheTtl::Standard,
        };

        let body = sent(
            &provider(Some(cache)),
            &explicit(asking(Compaction::Trigger)),
        );

        let input = body["input"].as_array().unwrap();
        assert_eq!(
            input[3]["content"][0]["prompt_cache_breakpoint"],
            json!({ "mode": "explicit" })
        );
        assert_eq!(input[4], json!({ "type": "compaction_trigger" }));
    }

    #[test]
    fn what_the_endpoint_refused_is_not_sent_again() {
        let cache = ExplicitCache {
            ttl: CacheTtl::Standard,
        };
        let provider = provider(Some(cache));
        let request = explicit(asking(Compaction::Threshold(1_000)));
        let carried = provider.inner.extras(&request, Endpoint::Responses);
        assert_eq!(
            carried,
            Extras {
                compaction: true,
                cache_options: true
            }
        );
        let error = |message: &str| ProviderError {
            kind: ErrorKind::InvalidRequest,
            message: message.into(),
        };

        let blamed = provider
            .inner
            .refuse(carried, &error("Unknown parameter: context_management"));

        assert_eq!(
            blamed,
            Extras {
                compaction: true,
                cache_options: false
            }
        );
        let body = sent(&provider, &request);
        assert!(body.get("context_management").is_none());
        assert!(body.get("prompt_cache_options").is_some());
        assert!(!provider.capabilities("gpt-5.5").server_compaction);

        let blamed = provider.inner.refuse(
            provider.inner.extras(&request, Endpoint::Responses),
            &error("bad request"),
        );
        assert!(
            blamed.cache_options,
            "no word names it: all that was carried"
        );
        assert!(
            sent(&provider, &request)
                .get("prompt_cache_options")
                .is_none()
        );
    }

    #[test]
    fn only_a_reasoning_model_compacts_on_the_server() {
        let provider = provider(None);

        assert!(provider.capabilities("gpt-5.5").server_compaction);
        assert!(!provider.capabilities("gpt-4.1").server_compaction);
        assert_eq!(provider.capabilities("gpt-5.5").min_cached_turn, 0);
    }

    #[test]
    fn the_body_of_the_compaction_never_changes_the_configuration() {
        let provider = provider(None);
        let request = asking(Compaction::Off);

        let body: Value =
            serde_json::from_str(&provider.inner.compact_body(&request).text()).unwrap();

        assert_eq!(
            body.as_object().unwrap().keys().collect::<Vec<_>>(),
            ["input", "model"]
        );
        assert!(!body.to_string().contains("configuration_update"));
        assert_eq!(body["input"].as_array().map(Vec::len), Some(3));
    }

    #[test]
    fn a_compaction_item_goes_back_as_the_api_wrote_it() {
        let item = json!({ "type": "compaction", "id": "cmp_1", "encrypted_content": "opaque" });
        let written = json!({
            "type": "compaction", "id": "cmp_1", "encrypted_content": "opaque",
            "created_by": "server"
        });
        let block = compaction_block(&written);

        assert!(block.is_compaction());
        let kept = items(
            &Message {
                role: Role::User,
                content: vec![block],
            },
            false,
        );
        assert_eq!(kept, [item]);
        let other = ContentBlock::Thinking {
            thinking: String::new(),
            signature: format!("{REASONING_PREFIX}{{}}"),
        };
        assert!(!other.is_compaction());
    }
}
