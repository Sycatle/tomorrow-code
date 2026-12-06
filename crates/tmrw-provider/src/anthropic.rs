//! Native Anthropic Messages client: SSE streaming, OAuth subscription auth, API-key fallback.

use crate::accounts::{Account, AccountPlan, Method};
use crate::auth::{self, AuthStore, OAuthEndpoints, OAuthTokens, StoredCredential, TokenFile};
use crate::cache::{CacheMiss, CacheTracker, MissCause, PREFIX_TTL, Segments, TURN_TTL, Turn};
use crate::claude::ClaudeModel;
use crate::context_management::{self, AppliedEdit, SystemPolicy};
use crate::delegation::{self, TokenHolder};
use crate::key_helper::ApiKeyHelper;
use crate::quota::{self, Exhausted, Quota};
use crate::secret::Secret;
use crate::shared::{
    self, Anchor, Assembly, Body, Canonical, Items, SharedMessage, ToolFormat, Top, canonical,
};
use crate::sse::{Decoder, SseParser, WireError};
use crate::{
    AccountSwitch, Capabilities, Compaction, Effort, ErrorKind, Feature, Provider, ProviderError,
    Request, Role, StreamEvent, SystemNotice, ToolSpec, Transcript, Usage,
};
use bytes::Bytes;
use futures::StreamExt;
use futures::stream::{self, BoxStream};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{HashSet, VecDeque};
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
/// Adds `speed: fast` to the request: the fast mode of Claude Code (`/fast`).
const FAST_BETA: &str = "fast-mode-2026-02-01";
const BILLING_SALT: &str = "59cf53e54c78";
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
/// `.credentials.json`. An `apiKeyHelper` set without accounts comes before them all.
/// `ANTHROPIC_API_KEY` is deliberately never read.
#[derive(Debug, Clone)]
pub struct AnthropicConfig {
    pub base_url: String,
    pub oauth: OAuthEndpoints,
    pub tmrw_auth: AuthStore,
    pub fork_auth_path: PathBuf,
    pub claude_credentials_path: PathBuf,
    pub accounts: Option<AccountPlan>,
    /// The `apiKeyHelper` of the settings: without named accounts, its key comes before any
    /// login.
    pub api_key_helper: Option<ApiKeyHelper>,
    /// `ANTHROPIC_AUTH_TOKEN`: the token of a gateway, sent as `Authorization: Bearer`, before
    /// any login or helper.
    pub auth_token: Option<Secret>,
    /// `ANTHROPIC_CUSTOM_HEADERS`, sent with every request.
    pub custom_headers: Vec<(String, String)>,
    /// The way to the machine that holds the refresh token of the delegated accounts.
    pub holder: Option<Arc<dyn TokenHolder>>,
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
            api_key_helper: None,
            auth_token: std::env::var("ANTHROPIC_AUTH_TOKEN")
                .ok()
                .filter(|token| !token.is_empty())
                .map(Secret::new),
            custom_headers: crate::network::custom_headers(),
            holder: None,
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
    /// The betas each account was refused (ADR 0018): the account is not sent them again. The
    /// key is the name of the account, empty for a login that is not one of the registry.
    refused: Mutex<HashSet<(String, Feature)>>,
}

enum Credential {
    OAuth(Secret),
    ApiKey(Secret),
    /// The key `apiKeyHelper` printed: sent as an API key, forgotten when the API refuses it.
    HelperKey(Secret),
    /// `ANTHROPIC_AUTH_TOKEN`: a gateway's token, sent as a bearer without the betas of a login.
    Gateway(Secret),
}

impl AnthropicProvider {
    pub fn new() -> Self {
        Self::with_config(AnthropicConfig::default())
    }

    pub fn with_config(config: AnthropicConfig) -> Self {
        let http = crate::network::client()
            .build()
            .expect("the TLS backend initializes");
        Self {
            inner: Arc::new(Inner {
                config,
                http,
                cache: CacheTracker::default(),
                active: AtomicUsize::new(0),
                refused: Mutex::new(HashSet::new()),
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
    /// The context window: 1M tokens, with no header, for the models that have it by default
    /// (ADR 0018), 200 000 for the others and the names nothing is known of. Every Claude model
    /// reads images. The API clears its own context and compacts it at a threshold, as long as
    /// no account of this process was refused the betas.
    fn capabilities(&self, model: &str) -> Capabilities {
        Capabilities {
            // The tools go with `defer_loading` and `ToolSearch` answers with `tool_reference`
            // blocks alone: the API refuses them mixed with text.
            deferred_tools: true,
            images: true,
            tool_result_media: true,
            effort: efforts_of(model).next().is_some(),
            max_context: ClaudeModel::parse(model).map_or(200_000, |model| model.window()),
            threshold_compaction: !self.inner.refused_everywhere(Feature::Compaction),
            server_clearing: !self.inner.refused_everywhere(Feature::Clearing),
            system_messages: SystemNotice::supported(model),
            advisor: ClaudeModel::parse(model).is_some()
                && !self.inner.refused_everywhere(Feature::Advisor),
            ..Capabilities::default()
        }
    }

    fn fast_mode(&self, model: &str) -> bool {
        ClaudeModel::parse(model).is_some_and(|model| model.has_fast_mode())
    }

    /// The levels of `output_config.effort` the model accepts, from its name (ADR 0018).
    fn efforts(&self, model: &str) -> Vec<Effort> {
        efforts_of(model).collect()
    }

    /// The effort as a system message, for the models that take one and as long as no account
    /// of this process was refused it.
    fn effort_notice(&self, model: &str, effort: Effort) -> Option<SystemNotice> {
        ClaudeModel::parse(model)
            .filter(|model| model.per_message_effort())
            .filter(|_| !self.inner.refused_everywhere(Feature::EffortMessages))
            .and_then(|_| wire_effort(model, effort))
            .map(SystemNotice::effort)
    }

    fn stream(&self, request: Request) -> BoxStream<'static, Result<StreamEvent, ProviderError>> {
        let inner = self.inner.clone();
        let request = Arc::new(request);
        stream::once(async move {
            let mut switches = Vec::new();
            let opened = inner.open(&request, &mut switches).await;
            (
                switches,
                opened.map(|(response, turn, declined, quota)| {
                    (response, turn, declined, quota, inner)
                }),
            )
        })
        .flat_map(|(switches, opened)| {
            let rest = match opened {
                Ok((response, turn, declined, quota, inner)) => stream::iter(
                    declined
                        .into_iter()
                        .map(|feature| Ok(StreamEvent::Declined { feature }))
                        .chain(quota.map(|quota| Ok(StreamEvent::Quota(Box::new(quota))))),
                )
                .chain(decode(response, turn, inner))
                .boxed(),
                Err(error) => stream::once(async move { Err(error) }).boxed(),
            };
            crate::with_switches(switches, rest)
        })
        .boxed()
    }
}

/// A request that was served: the response, what the cache diagnostics need of the request, and
/// the betas the account was refused, so that the request went without them.
type Opened = (reqwest::Response, Turn, Vec<Feature>, Option<Quota>);

/// Why one account of the chain did not serve the request.
enum Attempt {
    NoCredential(ProviderError),
    Failed(Failure),
}

/// A failed request: the error to report, and the exhausted window when the response says the
/// subscription ran out.
struct Failure {
    error: ProviderError,
    exhausted: Option<Exhausted>,
    /// The beta the response refused, when it is one the request can go without.
    declined: Option<Feature>,
}

impl Inner {
    /// Moves to another account are pushed to `switches`.
    async fn open(
        &self,
        request: &Arc<Request>,
        switches: &mut Vec<AccountSwitch>,
    ) -> Result<Opened, ProviderError> {
        let Some(plan) = &self.config.accounts else {
            let credential = self.credential().await?;
            return self
                .send(request, &credential, None)
                .await
                .map_err(|failure| {
                    // A key the API refuses is not used again: the helper runs for the next one.
                    if let (Some(helper), Credential::HelperKey(_), ErrorKind::Auth) =
                        (&self.config.api_key_helper, &credential, failure.error.kind)
                    {
                        helper.forget();
                    }
                    refused(failure.error, &credential)
                });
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
    ) -> Result<Opened, ProviderError> {
        let chain = &plan.chain;
        let start = self.active.load(Ordering::Relaxed) % chain.len();
        let mut hits = Vec::new();
        let mut resets: Vec<u64> = Vec::new();
        let mut out_of_reach = None;
        for step in 0..chain.len() {
            let index = (start + step) % chain.len();
            let account = &chain[index];
            let delegated = account.delegation().is_some();
            let failure = match self.try_account(request, plan, account, delegated).await {
                Ok(opened) => {
                    self.active.store(index, Ordering::Relaxed);
                    return Ok(opened);
                }
                Err(failure) => failure,
            };
            // A delegated account whose holder is out of reach steps aside, as an exhausted one.
            let reason = match (failure, delegated) {
                (Attempt::Failed(failure), _) => match failure.exhausted {
                    Some(hit) => {
                        resets.extend(hit.reset);
                        describe(&hit)
                    }
                    None => return Err(in_account(account, failure.error)),
                },
                (Attempt::NoCredential(error), true) => {
                    let reason = error.message.clone();
                    out_of_reach = Some(in_account(account, error));
                    reason
                }
                (Attempt::NoCredential(error), false) => return Err(in_account(account, error)),
            };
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
        if let Some(error) = out_of_reach.filter(|_| hits.len() == 1) {
            return Err(error);
        }
        let soonest = resets.iter().copied().min();
        let error = ProviderError {
            kind: ErrorKind::QuotaExhausted,
            message: format!(
                "every account of the Claude subscription is out of quota ({})",
                hits.join("; ")
            ),
        };
        Err(match soonest {
            Some(reset) if resets.len() == hits.len() => error.with_reset_at(reset),
            _ => error,
        })
    }

    /// One account of the chain. A delegated account the API refuses asks its holder for a fresh
    /// token, once.
    async fn try_account(
        &self,
        request: &Arc<Request>,
        plan: &AccountPlan,
        account: &Account,
        delegated: bool,
    ) -> Result<Opened, Attempt> {
        let credential = self
            .account_credential(account)
            .await
            .map_err(Attempt::NoCredential)?;
        let failure = match self.send(request, &credential, Some((plan, account))).await {
            Ok(opened) => return Ok(opened),
            Err(failure) => failure,
        };
        let refused_token = match &credential {
            Credential::OAuth(token) if delegated && failure.error.kind == ErrorKind::Auth => token,
            _ => {
                return Err(Attempt::Failed(Failure {
                    error: refused(failure.error, &credential),
                    ..failure
                }));
            }
        };
        let fresh = self
            .delegated(account, Some(refused_token))
            .await
            .map_err(Attempt::NoCredential)?;
        self.send(request, &fresh, Some((plan, account)))
            .await
            .map_err(|failure| {
                Attempt::Failed(Failure {
                    error: refused(failure.error, &fresh),
                    ..failure
                })
            })
    }

    /// The access token of a delegated account, from its file or from its holder.
    async fn delegated(
        &self,
        account: &Account,
        refused: Option<&Secret>,
    ) -> Result<Credential, ProviderError> {
        let holder = self.config.holder.as_deref().ok_or_else(|| {
            auth::auth_error(
                "this account is delegated and this process cannot reach the machine that holds it",
            )
        })?;
        delegation::delegated_access(holder, account, refused)
            .await
            .map(Credential::OAuth)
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
            Method::Oauth if account.delegation().is_some() => self.delegated(account, None).await,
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

    /// The login found first, else the key of `apiKeyHelper` (a login comes first,
    /// docs/internal/decisions.md).
    async fn credential(&self) -> Result<Credential, ProviderError> {
        if let Some(token) = &self.config.auth_token {
            return Ok(Credential::Gateway(token.clone()));
        }
        if let Some(credential) = self.login().await? {
            return Ok(credential);
        }
        if let Some(helper) = &self.config.api_key_helper {
            return Ok(Credential::HelperKey(helper.key().await?));
        }
        Err(auth::auth_error(
            "no Claude subscription login found (checked tmrw's auth.json, the fork's auth.json and ~/.claude/.credentials.json): run `tmrw login`",
        ))
    }

    /// tmrw's own login, the fork's, then Claude Code's.
    async fn login(&self) -> Result<Option<Credential>, ProviderError> {
        let config = &self.config;
        match config.tmrw_auth.load()? {
            Some(StoredCredential::ApiKey(key)) => return Ok(Some(Credential::ApiKey(key))),
            Some(StoredCredential::OAuth(tokens)) => {
                return self
                    .fresh_access(config.tmrw_auth.file(), tokens)
                    .await
                    .map(Some);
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
                return self.fresh_access(&file, tokens).await.map(Some);
            }
        }
        Ok(None)
    }

    /// The access token of `file`, renewed when it expires within the margin ([`auth::renew`]).
    async fn fresh_access(
        &self,
        file: &TokenFile,
        tokens: OAuthTokens,
    ) -> Result<Credential, ProviderError> {
        auth::renew(&self.http, &self.config.oauth, file, tokens, 0)
            .await
            .map(|tokens| Credential::OAuth(tokens.access))
    }

    /// The betas `account` was refused.
    fn refused_by(&self, account: &str) -> Vec<Feature> {
        let refused = self.refused.lock().unwrap_or_else(PoisonError::into_inner);
        Feature::ALL
            .into_iter()
            .filter(|feature| refused.contains(&(account.to_owned(), *feature)))
            .collect()
    }

    /// Whether every account the requests may go to was refused `feature`.
    fn refused_everywhere(&self, feature: Feature) -> bool {
        let refused = self.refused.lock().unwrap_or_else(PoisonError::into_inner);
        match &self.config.accounts {
            Some(plan) => plan
                .chain
                .iter()
                .all(|account| refused.contains(&(account.name.clone(), feature))),
            None => refused.contains(&(String::new(), feature)),
        }
    }

    /// Sends the request. With an account, the quota the response reports is stored for it,
    /// whether the request went through or not.
    ///
    /// A 400 that refuses a beta the request asked for is remembered for the account, and the
    /// request is sent again without it, at most once per beta: a refusal is no error (ADR 0018).
    /// The betas the account was refused, before or now, are returned with the response.
    async fn send(
        &self,
        request: &Arc<Request>,
        credential: &Credential,
        account: Option<(&AccountPlan, &Account)>,
    ) -> Result<Opened, Failure> {
        let name = account.map_or("", |(_, account)| account.name.as_str());
        let mut refused = self.refused_by(name);
        let mut request = request.clone();
        let mut declined: Vec<Feature> = wanted(&request)
            .into_iter()
            .filter(|feature| refused.contains(feature))
            .collect();
        loop {
            match self
                .send_once(&request, credential, account, &refused)
                .await
            {
                Ok((response, turn, quota)) => return Ok((response, turn, declined, quota)),
                Err(Failure { error, .. })
                    if undecryptable_search(&error.message)
                        && let Some(stripped) = without_web_searches(&request) =>
                {
                    tracing::warn!(
                        target: "tmrw_provider::context",
                        "the API cannot read an earlier web search: sent again without them"
                    );
                    request = Arc::new(stripped);
                }
                Err(Failure {
                    declined: Some(feature),
                    ..
                }) => {
                    self.refused
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .insert((name.to_owned(), feature));
                    tracing::warn!(
                        target: "tmrw_provider::context",
                        account = name,
                        feature = feature.name(),
                        "the API refused a beta: sent again without it"
                    );
                    refused.push(feature);
                    declined.push(feature);
                }
                Err(failure) => return Err(failure),
            }
        }
    }

    /// `ANTHROPIC_CUSTOM_HEADERS`; a name or a value that is no header is left out.
    fn custom_headers(&self) -> HeaderMap {
        self.config
            .custom_headers
            .iter()
            .filter_map(|(name, value)| {
                Some((
                    HeaderName::from_bytes(name.as_bytes()).ok()?,
                    HeaderValue::from_str(value).ok()?,
                ))
            })
            .collect()
    }

    /// One attempt, without the betas of `refused`.
    async fn send_once(
        &self,
        request: &Arc<Request>,
        credential: &Credential,
        account: Option<(&AccountPlan, &Account)>,
        refused: &[Feature],
    ) -> Result<(reqwest::Response, Turn, Option<Quota>), Failure> {
        let oauth = matches!(credential, Credential::OAuth(_));
        // Assembling the body walks the history, and parses the messages that carry a breakpoint:
        // off the async workers.
        let prepared = {
            let request = request.clone();
            let refused = refused.to_vec();
            tokio::task::spawn_blocking(move || prepare(&request, oauth, &refused))
                .await
                .map_err(|error| {
                    failed(ProviderError {
                        kind: ErrorKind::Network,
                        message: format!("the request could not be prepared: {error}"),
                    })
                })?
        };
        let betas = prepared.betas();
        let features = prepared.features;
        let response = prepared
            .body
            .attach(
                self.http
                    .post(format!("{}/v1/messages", self.config.base_url))
                    .headers(headers(credential, &betas))
                    .headers(self.custom_headers()),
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
            return Ok((response, prepared.turn, quota));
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
        let declined = match status.as_u16() {
            400 => declined_beta(&features, &error.message),
            _ => None,
        };
        Err(Failure {
            error: mapped,
            exhausted,
            declined,
        })
    }
}

/// The API refused the request because it cannot decrypt the `encrypted_content` of an earlier
/// web search result (another key, another account or an expired result).
fn undecryptable_search(message: &str) -> bool {
    let message = message.to_ascii_lowercase();
    message.contains("encrypted_content")
        || (message.contains("web_search") && message.contains("decrypt"))
}

/// `request` without the web searches of its history, the calls and their results, or `None`
/// when it holds none (Claude Code's `[web-search-strip]`).
fn without_web_searches(request: &Request) -> Option<Request> {
    let searched = |block: &crate::ContentBlock| match block {
        crate::ContentBlock::ServerToolUse { name, .. } => name == "web_search",
        crate::ContentBlock::WebSearchToolResult { .. } => true,
        _ => false,
    };
    let messages = request.messages.messages();
    if !messages
        .iter()
        .any(|message| message.message().content.iter().any(searched))
    {
        return None;
    }
    let kept: Transcript = messages
        .iter()
        .filter_map(|message| {
            let recorded = crate::shared::Recorded::new(message.message());
            recorded.without(searched).map(|kept| kept.into_shared())
        })
        .collect();
    Some(Request {
        messages: kept,
        ..request.clone()
    })
}

fn failed(error: ProviderError) -> Failure {
    Failure {
        error,
        exhausted: None,
        declined: None,
    }
}

/// The betas the request asks for, as the request says.
fn wanted(request: &Request) -> Vec<Feature> {
    let mut wanted = Vec::new();
    if !request.clearing.is_empty() {
        wanted.push(Feature::Clearing);
    }
    if matches!(request.compaction, Compaction::Threshold(_)) {
        wanted.push(Feature::Compaction);
    }
    if request.tools.iter().any(is_advisor) {
        wanted.push(Feature::Advisor);
    }
    wanted.extend(request.messages.notices().features());
    wanted
}

/// Whether the tool is the `advisor` server tool.
fn is_advisor(tool: &ToolSpec) -> bool {
    tool.is_server() && tool.input_schema["type"] == crate::context_management::ADVISOR_TOOL
}

/// The levels of effort the model named accepts, lowest first: none for a name that says nothing
/// of the generation.
fn efforts_of(model: &str) -> impl DoubleEndedIterator<Item = Effort> + use<> {
    ClaudeModel::parse(model)
        .into_iter()
        .flat_map(|model| model.efforts())
}

/// The level of `model` closest to `asked` without going over it: `xhigh` asked of a model that
/// stops at `high` is `high`, and `max` asked of one that has `max` only is `max`. `None` when
/// the model takes no effort.
fn wire_effort(model: &str, asked: Effort) -> Option<Effort> {
    efforts_of(model).rfind(|level| *level <= asked)
}

/// The beta of `features`, the ones the request carried, that a 400 with `message` refuses: the
/// one whose header value or edit it names, or the first when it only speaks of the header or of
/// `context_management`. `None` for an error that is no refusal of a beta.
///
/// The text of the refusal is the API's (`Unexpected value(s) `compact-2026-01-12` for the
/// `anthropic-beta` header`); a request is sent again without one beta at a time until it goes
/// through or no beta is left.
fn declined_beta(features: &[Feature], message: &str) -> Option<Feature> {
    let message = message.to_ascii_lowercase();
    features
        .iter()
        .copied()
        .find(|feature| {
            feature
                .markers()
                .iter()
                .any(|marker| message.contains(marker))
        })
        .or_else(|| {
            ["anthropic-beta", "context_management", "context management"]
                .iter()
                .any(|marker| message.contains(marker))
                .then(|| features.first().copied())
                .flatten()
        })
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

/// The request headers; `extra` are the betas the body needs, which join the ones the credential
/// sends.
fn headers(credential: &Credential, extra: &[&str]) -> HeaderMap {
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
        Credential::ApiKey(key) | Credential::HelperKey(key) => {
            set("x-api-key", key.expose(), true);
            set(
                "user-agent",
                concat!("tmrw/", env!("CARGO_PKG_VERSION")),
                false,
            );
        }
        Credential::Gateway(token) => {
            set("authorization", &format!("Bearer {}", token.expose()), true);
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
    let mut betas = match credential {
        Credential::OAuth(_) => vec![OAUTH_BETAS],
        Credential::ApiKey(_) | Credential::HelperKey(_) | Credential::Gateway(_) => Vec::new(),
    };
    betas.extend_from_slice(extra);
    if !betas.is_empty() {
        set("anthropic-beta", &betas.join(","), false);
    }
    headers
}

/// The request body, in pieces, and what the cache diagnostics need to know about it.
pub(crate) struct Prepared {
    pub(crate) body: Body,
    turn: Turn,
    /// The body carries `thinking.block_binding`, so the request needs [`BINDING_BETA`].
    pub(crate) binds_thinking: bool,
    /// The body carries `speed: fast`, so the request needs [`FAST_BETA`].
    fast: bool,
    /// The betas of the context management the body carries.
    features: Vec<Feature>,
}

impl Prepared {
    /// The values of `anthropic-beta` the body needs, besides the credential's.
    fn betas(&self) -> Vec<&'static str> {
        let mut betas = Vec::new();
        if self.binds_thinking {
            betas.push(BINDING_BETA);
        }
        if self.fast {
            betas.push(FAST_BETA);
        }
        betas.extend(self.features.iter().map(|feature| feature.beta()));
        betas
    }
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
/// Cache breakpoints, at most the four allowed, longest TTL first (ADR 0007, 0015, 0018):
/// 1. the end of the system region, which covers the tools before it, at 1 h (the last tool, when
///    the request has no system);
/// 2. the frozen context of the session at 1 h, when the request has one
///    ([`Request::frozen_head`]);
/// 3. the end of the previous turn: the last usable block of the message three from the end, which
///    is where the previous request ended. It reads the entry that request wrote even when more
///    than the lookback of the API was added since. Right after a compaction at the threshold
///    (its summary is in a message after that one), the compaction block itself, as the API
///    drops what comes before it, and advises a breakpoint on it:
///    <https://platform.claude.com/docs/en/build-with-claude/compaction-threshold#prompt-caching>;
/// 4. the last usable block of the conversation.
///
/// The last two live 5 min, or 1 h when [`Request::long_turn`] says the entry pays. With OAuth the
/// caller's system prompt travels in the first user message, so the system breakpoint sits on that
/// moved block, which also covers the tools and the two `system` blocks.
///
/// `context_management` (the edits the API makes of its own context, and its compaction at a
/// threshold) is a field of the body and nothing else: the messages go out as they are, so the
/// bytes of the prefix do not change when an edit comes or goes. `refused` are the betas the
/// account was refused, which the body leaves out.
///
/// The messages go out as the bytes they were serialized to when added. Only the first user
/// message is rebuilt, when the system prompt moves into it or it holds the frozen context. The
/// ones that end the previous turn and the conversation are cut where their breakpoint goes and
/// the member is written between the two parts: their blocks are only scanned, each parsed once
/// for the life of the message, and nothing of them is copied.
///
/// Residual per-request costs, which do not grow with the history, besides the messages added
/// since the previous request:
/// - the first user message (hashed, and rebuilt when it carries the system prompt or the frozen
///   context);
/// - the messages from the end of the previous turn to the end (the three last ones, unless one
///   holds only thinking), as a few chunks each, the point of the breakpoint found once per
///   message;
/// - when the conversation opens with an assistant message, the messages before the first user
///   one.
pub(crate) fn prepare(request: &Request, oauth: bool, refused: &[Feature]) -> Prepared {
    let messages = &request.messages;
    let policy = SystemPolicy::of(&request.model, refused);
    let first_user = messages.first_user();
    let mut body = json!({
        "model": request.model,
        "max_tokens": request.max_tokens,
        "stream": true,
    });
    // The effort of a message the request cannot send goes with the request itself: the first
    // call after a change of effort works at the new one.
    let asked = match policy.keeps(Feature::EffortMessages) {
        true => request.effort,
        false => messages.effort().or(request.effort),
    };
    if let Some(effort) = asked.and_then(|asked| wire_effort(&request.model, asked)) {
        body["output_config"] = json!({ "effort": effort });
    }
    // The API checks the prefix the signed reasoning blocks were written on. A divergence nothing
    // here foresaw (an old session resumed, an account changed) costs the block, not a 400
    // (ADR 0018); the response counts it.
    let claude = ClaudeModel::parse(&request.model);
    // `alwaysThinkingEnabled: false`: no reasoning, and no binding, which `disabled` refuses.
    // `MAX_THINKING_TOKENS` bounds it on the models that take a budget; the adaptive ones decide.
    if request.thinking.off {
        body["thinking"] = json!({ "type": "disabled" });
    } else if let Some(budget) = request
        .thinking
        .budget
        .filter(|_| !claude.is_some_and(|model| model.preserves_thinking()))
    {
        let budget = budget.clamp(1024, request.max_tokens.saturating_sub(1).max(1024));
        body["thinking"] = json!({ "type": "enabled", "budget_tokens": budget });
    }
    let fast = request.fast && claude.is_some_and(|model| model.has_fast_mode());
    if fast {
        body["speed"] = "fast".into();
    }
    let binds_thinking = bind_thinking(&mut body, &request.model);
    let mut features = write_context_management(&mut body, request, refused);
    features.extend(policy.carried(messages.notices()));
    let mut rebuilt = Rebuilt::default();
    let moved_at = write_system(&mut body, request, oauth, first_user, &mut rebuilt);
    let has_system = body["system"]
        .as_array()
        .is_some_and(|system| !system.is_empty());
    let tools = request.tools.written(&Tools {
        marked: !has_system,
        advisor: !refused.contains(&Feature::Advisor),
    });
    if request.tools.iter().any(is_advisor) && !refused.contains(&Feature::Advisor) {
        features.push(Feature::Advisor);
    }
    mark_system_breakpoint(&mut body, moved_at.is_some());
    let frozen_at = freeze_head(request, first_user, moved_at.is_some(), &mut rebuilt);
    // The first message is rebuilt when it carries the moved system prompt or the frozen context.
    let head_at = moved_at.or(frozen_at);
    let turn_ttl = match request.long_turn {
        true => PREFIX_TTL,
        false => TURN_TTL,
    };
    let tail = Tail::choose(messages, head_at, turn_ttl);
    tail.mark(&mut rebuilt);
    let turn = Turn {
        key: turn_key(&request.model, first_user.map(|(_, message)| message)),
        segments: segments(&body, &tools, &rebuilt, head_at),
        messages: messages.clone(),
        ttl: longest_ttl(&body, &tools, &rebuilt, head_at, turn_ttl),
    };
    Prepared {
        body: assemble(
            Top::from(body).with("tools", tools.array.clone()),
            messages,
            &Messages { policy },
            head_at,
            &tail,
            rebuilt,
        ),
        turn,
        binds_thinking,
        fast,
        features,
    }
}

/// Writes `context_management`: the edits the session armed ([`Request::clearing`]) and the
/// compaction at the threshold the request asks for, less what the account was refused. The
/// reasoning is only kept or cleared where the request has it on. Returns the betas the body
/// needs for them.
///
/// <https://platform.claude.com/docs/en/build-with-claude/context-editing>
fn write_context_management(
    body: &mut Value,
    request: &Request,
    refused: &[Feature],
) -> Vec<Feature> {
    let mut features = Vec::new();
    let mut edits = Vec::new();
    if !refused.contains(&Feature::Clearing) {
        let thinking_on = matches!(
            body["thinking"]["type"].as_str(),
            Some("adaptive" | "enabled")
        );
        let cleared = request.clearing.edits(thinking_on);
        if !cleared.is_empty() {
            features.push(Feature::Clearing);
            edits.extend(cleared);
        }
    }
    if let Compaction::Threshold(at) = request.compaction
        && !refused.contains(&Feature::Compaction)
    {
        features.push(Feature::Compaction);
        edits.push(context_management::compaction_edit(at));
    }
    if !edits.is_empty() {
        body["context_management"] = json!({ "edits": edits });
    }
    features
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

    /// The message at `index`, when it was rebuilt.
    fn take(&mut self, index: usize) -> Option<Value> {
        let at = self.0.iter().position(|(rebuilt, _)| *rebuilt == index)?;
        Some(self.0.swap_remove(at).1)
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

/// The tools as the Messages API takes them, every one of them, deferred ones included. `marked`:
/// the request has no system, and the 1 h breakpoint on the end of the shared prefix sits on its
/// last tool.
#[derive(Clone, PartialEq)]
struct Tools {
    marked: bool,
    /// The `advisor` tool goes out: the account was not refused its beta.
    advisor: bool,
}

/// What a request reads of its tools, written once for the specs.
struct WrittenTools {
    /// The `tools` array, `None` when the request has no tool.
    array: Option<Canonical>,
    /// The hash of the tools that are not deferred, which the 1 h points cache ([`segments`]).
    digest: [u8; 32],
    /// Whether a 1 h breakpoint sits on a tool.
    long: bool,
}

impl ToolFormat for Tools {
    type Wire = WrittenTools;

    fn write(&self, specs: &[ToolSpec]) -> WrittenTools {
        let mut tools: Vec<Value> = specs
            .iter()
            .filter(|tool| self.advisor || !is_advisor(tool))
            .map(ToolSpec::wire)
            .collect();
        // A deferred tool cannot carry `cache_control`: the breakpoint sits on the last tool that
        // is not.
        if self.marked
            && let Some(last) = tools
                .iter_mut()
                .rfind(|tool| tool.get("defer_loading").is_none())
        {
            last["cache_control"] = cache_control(PREFIX_TTL);
        }
        // The API keeps the deferred tools out of the cached prefix, so a change of theirs is no
        // miss. A request with no tool hashes as one without the key.
        let cached = (!tools.is_empty()).then(|| {
            tools
                .iter()
                .filter(|tool| tool.get("defer_loading").is_none())
                .collect::<Vec<_>>()
        });
        WrittenTools {
            digest: digest(json!(cached)),
            long: tools.iter().any(is_long),
            array: shared::array(tools),
        }
    }
}

/// The 1 h breakpoint on the end of the shared prefix: the end of `system`, which the tools come
/// before, unless the system prompt moved into the first message, which then carries it. A request
/// with no system has it on its last tool ([`Tools`]).
fn mark_system_breakpoint(body: &mut Value, system_moved: bool) {
    if !system_moved
        && let Some(last) = body["system"]
            .as_array_mut()
            .and_then(|system| system.last_mut())
    {
        last["cache_control"] = cache_control(PREFIX_TTL);
    }
}

/// The end of the conversation: the messages from the one that ends the previous turn, which are
/// sent apart from the history the previous request kept, and the breakpoints on that one and on
/// the last, which live `ttl`.
struct Tail {
    last: Option<usize>,
    /// The message that ends the previous turn, which the request before this one ended on, or
    /// the one that holds the summary of a compaction that came since.
    previous: Option<(usize, Anchor)>,
    /// The index of the first message of the tail: the count of the conversation when none can
    /// carry a breakpoint.
    from: usize,
    ttl: Duration,
}

impl Tail {
    /// The last message that can carry a breakpoint, from the end: almost always the last
    /// message. A first message that is rebuilt (`moved_at`: the system prompt moved into it, or
    /// it holds the frozen context) can, whatever it was before.
    fn choose(messages: &Transcript, moved_at: Option<usize>, ttl: Duration) -> Self {
        let carries = |index: usize, message: &SharedMessage| {
            message.has_cacheable_block() || Some(index) == moved_at
        };
        let last = messages
            .rfind(|index, message| carries(index, message))
            .map(|(index, _)| index);
        // The agent loop adds an assistant message and a user one to what the last request ended
        // on, so that is the message three from the end, or the last one before it that can.
        let previous = last
            .zip(messages.len().checked_sub(3))
            .and_then(|(last, end)| {
                let floor = moved_at.unwrap_or(0);
                messages
                    .rfind(|index, message| {
                        index <= end && index < last && index >= floor && carries(index, message)
                    })
                    .map(|(index, _)| index)
            });
        // The API drops what comes before the summary of a compaction, which the turn before it
        // is: right after one, the point goes to the end of the summary, which the next turns
        // read, and not to what is not read any more.
        let summary = previous.zip(last).and_then(|(previous, last)| {
            messages
                .range(previous + 1, last)
                .iter()
                .rposition(|message| message.has_summary())
                .map(|at| previous + 1 + at)
        });
        let previous = match summary {
            Some(at) => Some((at, Anchor::Summary)),
            None => previous.map(|at| (at, Anchor::LastBlock)),
        };
        Self {
            last,
            previous,
            from: previous
                .map(|(at, _)| at)
                .or(last)
                .unwrap_or(messages.len()),
            ttl,
        }
    }

    /// Where a breakpoint is written in the message at `index`, when it carries one.
    fn anchor(&self, index: usize) -> Option<Anchor> {
        if self.last == Some(index) {
            return Some(Anchor::LastBlock);
        }
        self.previous
            .filter(|(previous, _)| *previous == index)
            .map(|(_, anchor)| anchor)
    }

    /// Writes the breakpoints on the messages of the tail that were rebuilt as JSON (the first
    /// message, when it is the previous turn or the last one). The others are sent as their bytes
    /// with the breakpoint written in them ([`Messages::marked`]).
    fn mark(&self, rebuilt: &mut Rebuilt) {
        for index in self.previous.map(|(at, _)| at).into_iter().chain(self.last) {
            if let Some(value) = rebuilt.get_mut(index)
                && let Some(block) = value["content"]
                    .as_array_mut()
                    .into_iter()
                    .flatten()
                    .rev()
                    .find(|block| is_cacheable(block))
            {
                // The block may already be a breakpoint (a lone moved block, the frozen
                // context): the 1 h point stays.
                if block.get("cache_control").is_none() {
                    block["cache_control"] = cache_control(self.ttl);
                }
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

/// The blocks of the first message that the 1 h breakpoints cover, when it was rebuilt for them
/// (`head_at`).
fn long_head(rebuilt: &Rebuilt, head_at: Option<usize>) -> Option<&[Value]> {
    head_at
        .and_then(|index| rebuilt.get(index))
        .and_then(|first| first["content"].as_array())
        .map(|blocks| {
            let end = blocks.iter().rposition(is_long).map_or(0, |last| last + 1);
            &blocks[..end]
        })
}

fn is_long(block: &Value) -> bool {
    block["cache_control"]["ttl"] == "1h"
}

fn digest(value: Value) -> [u8; 32] {
    Sha256::digest(canonical(value).to_string()).into()
}

/// A hash of each segment up to the last 1 h breakpoint, which is what the 1 h points cache: the
/// tools that are not deferred ([`WrittenTools::digest`]), then the system with the blocks of the
/// first message up to that breakpoint when it was rebuilt for them (`head_at`).
fn segments(
    body: &Value,
    tools: &WrittenTools,
    rebuilt: &Rebuilt,
    head_at: Option<usize>,
) -> Segments {
    Segments {
        tools: tools.digest,
        system: digest(json!([body["system"], long_head(rebuilt, head_at)])),
        effort: digest(body["output_config"]["effort"].clone()),
        tool_choice: digest(body["tool_choice"].clone()),
    }
}

/// The lifetime of the longest entry the request writes: the hour when a breakpoint sits on its
/// tools, its system or its frozen context, that of the conversation tail (`turn_ttl`) otherwise.
fn longest_ttl(
    body: &Value,
    tools: &WrittenTools,
    rebuilt: &Rebuilt,
    head_at: Option<usize>,
    turn_ttl: Duration,
) -> Duration {
    let in_tools = tools.long;
    let in_system = body["system"]
        .as_array()
        .is_some_and(|system| system.iter().any(is_long));
    let in_head = long_head(rebuilt, head_at).is_some_and(|head| !head.is_empty());
    if in_tools || in_system || in_head {
        PREFIX_TTL
    } else {
        turn_ttl
    }
}

/// The body with the history as its `messages`: the bytes of the ones the previous request sent,
/// after the first one when that one is rebuilt, the rebuilt one, and the tail as the bytes of its
/// messages, with the breakpoints written in them.
fn assemble(
    body: Top,
    messages: &Transcript,
    assembly: &Messages,
    moved_at: Option<usize>,
    tail: &Tail,
    mut rebuilt: Rebuilt,
) -> Body {
    let (from, count) = (tail.from, messages.len());
    let history = messages.prefix(assembly, moved_at, from);
    Body::new(body, "messages", |body| {
        let mut rebuilt_item = |index: usize| {
            rebuilt
                .take(index)
                .map(|value| Bytes::from(canonical(value).to_string()))
        };
        if let Some(first) = moved_at {
            for message in messages.range(0, first) {
                if let Some(item) = assembly.item(message) {
                    body.item(item);
                }
            }
            if first < from {
                body.item([rebuilt_item(first).expect("the moved first message is rebuilt")]);
            }
        }
        body.runs(&history.runs);
        for (index, message) in (from..count).zip(messages.range(from, count)) {
            let marked = tail
                .anchor(index)
                .and_then(|anchor| Messages::marked(message, anchor, tail.ttl));
            if let Some(item) = rebuilt_item(index) {
                body.item([item]);
            } else if let Some(item) = marked {
                body.item(item);
            } else if let Some(item) = assembly.item(message) {
                body.item(item);
            }
        }
    })
}

/// The messages as the Messages API takes them, which is how they are kept: their bytes. The
/// system messages are written as the request takes them (`policy`), or not at all.
struct Messages {
    policy: SystemPolicy,
}

impl Messages {
    /// The pieces of the element of `message` with a breakpoint of `ttl` written in the block
    /// `anchor` names: its bytes, cut where the breakpoint goes. `cache_control` is the first key
    /// of a block, as the keys are sorted.
    /// `None` for a system message, which no breakpoint is ever written in.
    fn marked(message: &SharedMessage, anchor: Anchor, ttl: Duration) -> Option<[Bytes; 5]> {
        let role = Self::role(message.role())?;
        let [before, member, after] = message.content_with(anchor, cache_control_member(ttl));
        Some([
            Bytes::from_static(br#"{"content":"#),
            before,
            member,
            after,
            Bytes::from_static(role),
        ])
    }

    /// The end of the element of a message of `role`, with its role. A system message has its
    /// options as fields before its content, and is written whole.
    fn role(role: Role) -> Option<&'static [u8]> {
        match role {
            Role::User => Some(br#","role":"user"}"#),
            Role::Assistant => Some(br#","role":"assistant"}"#),
            Role::System => None,
        }
    }

    /// The pieces of the element of `message`, its blocks as they were serialized.
    fn item(&self, message: &SharedMessage) -> Option<[Bytes; 3]> {
        let Some(role) = Self::role(message.role()) else {
            // Its options are fields of the message and not blocks: written once, in full.
            return self.policy.wire(message).map(|wire| {
                [
                    Bytes::from(canonical(wire).to_string()),
                    Bytes::new(),
                    Bytes::new(),
                ]
            });
        };
        Some([
            Bytes::from_static(br#"{"content":"#),
            message.content_bytes(),
            Bytes::from_static(role),
        ])
    }
}

impl Assembly for Messages {
    type Variant = SystemPolicy;
    type Carry = ();

    fn variant(&self) -> SystemPolicy {
        self.policy
    }

    fn add(&self, message: &SharedMessage, (): &mut (), items: &mut Items) {
        if let Some(item) = self.item(message) {
            items.item(item);
        }
    }
}

fn cache_control(ttl: Duration) -> Value {
    json!({ "type": "ephemeral", "ttl": if ttl >= PREFIX_TTL { "1h" } else { "5m" } })
}

/// [`cache_control`] as the member written first in a block whose keys are sorted, with its comma.
fn cache_control_member(ttl: Duration) -> &'static [u8] {
    match ttl >= PREFIX_TTL {
        true => br#""cache_control":{"ttl":"1h","type":"ephemeral"},"#,
        false => br#""cache_control":{"ttl":"5m","type":"ephemeral"},"#,
    }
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
                    for event in events {
                        // The miss comes before the message it belongs to.
                        if let StreamEvent::MessageDone { usage, .. } = &event {
                            self.log_edits();
                            if let Some(miss) =
                                self.log_cache(usage, self.decoder.prefix_mismatches())
                            {
                                self.queue.push_back(Ok(StreamEvent::CacheMiss(miss)));
                            }
                        }
                        self.queue.push_back(Ok(event));
                    }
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
    /// Says what the API cleared of the context it read, when it did.
    fn log_edits(&self) {
        let edits = self.decoder.applied_edits();
        if edits.is_empty() {
            return;
        }
        tracing::info!(
            target: "tmrw_provider::context",
            edits = edits.len(),
            cleared_input_tokens = edits.iter().map(AppliedEdit::cleared_tokens).sum::<u64>(),
            "the API edited its context"
        );
    }

    /// Records the call in the tracker, logs what the cache did and returns the miss, if any.
    fn log_cache(&self, usage: &Usage, prefix_mismatches: usize) -> Option<CacheMiss> {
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
            Some(CacheMiss {
                cause: MissCause::FirstTurn,
                ..
            }) => tracing::info!(
                target: "tmrw_provider::cache",
                cause = MissCause::FirstTurn.name(),
                cache_creation_input_tokens = created,
                input_tokens = usage.input_tokens,
                "prompt cache miss"
            ),
            Some(CacheMiss {
                cause: MissCause::PrefixMismatch,
                idle_secs,
            }) => tracing::warn!(
                target: "tmrw_provider::cache",
                cause = MissCause::PrefixMismatch.name(),
                blocks = prefix_mismatches,
                idle_secs,
                cache_read_input_tokens = read,
                cache_creation_input_tokens = created,
                input_tokens = usage.input_tokens,
                "thinking blocks failed the prefix check"
            ),
            Some(CacheMiss { cause, idle_secs }) => tracing::warn!(
                target: "tmrw_provider::cache",
                cause = cause.name(),
                idle_secs,
                cache_creation_input_tokens = created,
                input_tokens = usage.input_tokens,
                "prompt cache miss"
            ),
        }
        miss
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

    #[test]
    fn the_written_cache_control_member_is_the_canonical_cache_control() {
        for ttl in [Duration::from_secs(300), PREFIX_TTL] {
            let written = format!(r#""cache_control":{},"#, canonical(cache_control(ttl)));
            assert_eq!(written.as_bytes(), cache_control_member(ttl));
        }
    }

    fn binding(model: &str, thinking: Option<Value>) -> (Value, bool) {
        let mut body = json!({ "model": model });
        if let Some(thinking) = thinking {
            body["thinking"] = thinking;
        }
        let bound = bind_thinking(&mut body, model);
        (body, bound)
    }

    fn spec(name: &str, defer_loading: bool) -> ToolSpec {
        ToolSpec {
            name: name.into(),
            description: String::new(),
            input_schema: json!({ "type": "object" }),
            defer_loading,
        }
    }

    #[test]
    fn deferred_tools_are_not_part_of_the_hashed_tools() {
        let written = |deferred: &[&str], marked: bool| {
            let mut specs = vec![spec("Read", false)];
            specs.extend(deferred.iter().map(|name| spec(name, true)));
            Tools {
                marked,
                advisor: true,
            }
            .write(&specs)
        };
        for marked in [false, true] {
            let none = written(&[], marked);
            let some = written(&["mcp__a__one", "mcp__a__two"], marked);
            assert_eq!(none.digest, some.digest);
        }
        assert_ne!(written(&[], true).digest, written(&[], false).digest);
    }

    #[test]
    fn the_lifetime_of_a_request_is_its_longest_breakpoint() {
        let rebuilt = Rebuilt::default();
        let specs = [spec("Read", false)];
        let (long, short) = (
            Tools {
                marked: true,
                advisor: true,
            }
            .write(&specs),
            Tools {
                marked: false,
                advisor: true,
            }
            .write(&specs),
        );
        let system = json!({ "system": [{ "type": "text" }] });

        assert_eq!(
            longest_ttl(&json!({}), &long, &rebuilt, None, TURN_TTL),
            PREFIX_TTL
        );
        assert_eq!(
            longest_ttl(&system, &short, &rebuilt, None, TURN_TTL),
            TURN_TTL
        );
        assert_eq!(
            longest_ttl(&system, &short, &rebuilt, None, PREFIX_TTL),
            PREFIX_TTL
        );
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
    fn the_betas_of_the_body_join_the_others_the_credential_sends() {
        let beta = |credential: &Credential, extra: &[&str]| {
            headers(credential, extra)
                .get("anthropic-beta")
                .map(|value| value.to_str().unwrap().to_owned())
        };
        let oauth = Credential::OAuth(Secret::new("token"));
        let key = Credential::ApiKey(Secret::new("key"));
        let both = [BINDING_BETA, "compact-2026-01-12"];

        assert_eq!(beta(&oauth, &[]).as_deref(), Some(OAUTH_BETAS));
        assert_eq!(
            beta(&oauth, &both),
            Some(format!(
                "{OAUTH_BETAS},thinking-binding-controls-2026-08-01,compact-2026-01-12"
            ))
        );
        assert_eq!(beta(&key, &[]), None);
        assert_eq!(
            beta(&key, &both).as_deref(),
            Some("thinking-binding-controls-2026-08-01,compact-2026-01-12")
        );
    }

    mod context {
        use super::*;
        use crate::{
            ContentBlock, EFFORT_MESSAGES_BETA, Message, ServerClearing, ThinkingKeep, ToolContent,
            ToolUseClearing,
        };

        fn message(role: Role, content: Vec<ContentBlock>) -> SharedMessage {
            SharedMessage::new(&Message { role, content })
        }

        /// A user prompt, then `turns` of a tool use and its result.
        fn working(turns: usize) -> Vec<SharedMessage> {
            let mut messages = vec![message(
                Role::User,
                vec![ContentBlock::text("fix the build")],
            )];
            for turn in 0..turns {
                messages.push(message(
                    Role::Assistant,
                    vec![ContentBlock::ToolUse {
                        id: format!("toolu_{turn}"),
                        name: "Read".into(),
                        input: json!({ "file_path": format!("/src/{turn}.rs") }),
                    }],
                ));
                messages.push(message(
                    Role::User,
                    vec![ContentBlock::ToolResult {
                        tool_use_id: format!("toolu_{turn}"),
                        content: ToolContent::Text(format!("contents of {turn}")),
                        is_error: false,
                    }],
                ));
            }
            messages
        }

        fn request(model: &str, messages: Vec<SharedMessage>) -> Request {
            Request {
                model: model.into(),
                system: "You are tmrw.".into(),
                messages: messages.into(),
                tools: vec![ToolSpec {
                    name: "Read".into(),
                    description: "Reads".into(),
                    input_schema: json!({ "type": "object" }),
                    defer_loading: false,
                }]
                .into(),
                max_tokens: 1024,
                ..Request::default()
            }
        }

        fn body(request: &Request, oauth: bool, refused: &[Feature]) -> Value {
            serde_json::from_str(&prepare(request, oauth, refused).body.text()).unwrap()
        }

        /// Where the breakpoints are, in the order of the request, with their lifetime.
        fn breakpoints(body: &Value) -> Vec<(String, String)> {
            let mut found = Vec::new();
            let mut visit = |path: String, block: &Value| {
                if let Some(ttl) = block["cache_control"]["ttl"].as_str() {
                    found.push((path, ttl.to_owned()));
                }
            };
            for (at, tool) in body["tools"].as_array().into_iter().flatten().enumerate() {
                visit(format!("tools.{at}"), tool);
            }
            for (at, block) in body["system"].as_array().into_iter().flatten().enumerate() {
                visit(format!("system.{at}"), block);
            }
            for (m, message) in body["messages"]
                .as_array()
                .into_iter()
                .flatten()
                .enumerate()
            {
                for (b, block) in message["content"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .enumerate()
                {
                    visit(format!("messages.{m}.content.{b}"), block);
                }
            }
            found
        }

        fn clearing() -> ServerClearing {
            ServerClearing {
                tool_uses: Some(ToolUseClearing {
                    trigger_tokens: 120_000,
                    clear_at_least: 20_000,
                    keep: 3,
                    exclude_tools: vec!["TodoWrite".into()],
                }),
                thinking: Some(ThinkingKeep::All),
            }
        }

        #[test]
        fn the_four_breakpoints_are_the_system_the_frozen_context_the_previous_turn_and_the_end() {
            let mut messages = working(3);
            messages[0] = message(
                Role::User,
                vec![
                    ContentBlock::text("<context>"),
                    ContentBlock::text("fix the build"),
                ],
            );
            let request = Request {
                frozen_head: true,
                ..request("claude-opus-5-5", messages)
            };

            assert_eq!(
                breakpoints(&body(&request, true, &[])),
                [
                    ("messages.0.content.0".to_owned(), "1h".to_owned()),
                    ("messages.0.content.1".to_owned(), "1h".to_owned()),
                    ("messages.4.content.0".to_owned(), "5m".to_owned()),
                    ("messages.6.content.0".to_owned(), "5m".to_owned()),
                ]
            );
        }

        #[test]
        fn the_system_covers_the_tools_and_a_request_without_one_marks_its_last_tool() {
            let request = request("claude-opus-5-5", working(1));
            let with_system = breakpoints(&body(&request, false, &[]));
            assert_eq!(with_system[0], ("system.0".to_owned(), "1h".to_owned()));
            assert!(
                with_system
                    .iter()
                    .all(|(path, _)| !path.starts_with("tools"))
            );

            let bare = Request {
                system: "".into(),
                ..request
            };
            assert_eq!(
                breakpoints(&body(&bare, false, &[]))[0],
                ("tools.0".to_owned(), "1h".to_owned())
            );
        }

        #[test]
        fn a_long_turn_gives_the_hour_to_the_two_last_points_and_no_more_than_four_exist() {
            for turns in [0, 1, 2, 5, 30] {
                let request = Request {
                    long_turn: true,
                    ..request("claude-opus-5-5", working(turns))
                };
                let points = breakpoints(&body(&request, true, &[]));
                assert!(points.len() <= 4, "{turns}: {points:?}");
                assert!(
                    points.iter().all(|(_, ttl)| ttl == "1h"),
                    "{turns}: {points:?}"
                );
            }
        }

        #[test]
        fn the_short_points_never_come_before_a_long_one() {
            for turns in 0..8 {
                let points = breakpoints(&body(
                    &request("claude-opus-5-5", working(turns)),
                    true,
                    &[],
                ));
                let first_short = points.iter().position(|(_, ttl)| ttl == "5m");
                if let Some(first_short) = first_short {
                    assert!(
                        points[first_short..].iter().all(|(_, ttl)| ttl == "5m"),
                        "{turns}: {points:?}"
                    );
                }
            }
        }

        /// Messages with what makes a cut go wrong: braces and quotes in the text, nested objects, a
        /// block that cannot carry a breakpoint at the end, a reply of thinking alone.
        fn varied() -> Vec<SharedMessage> {
            let input = json!({ "a": { "b": [{ "c": "}" }, "\"{"] }, "z": "\u{e9}\u{1F600}" });
            vec![
                message(
                    Role::User,
                    vec![
                        ContentBlock::text("fix } {\"x\": [1,2] \\ \" the build"),
                        ContentBlock::text(""),
                    ],
                ),
                message(
                    Role::Assistant,
                    vec![
                        ContentBlock::Thinking {
                            thinking: "hmm {".into(),
                            signature: "sig".into(),
                        },
                        ContentBlock::text("on it"),
                        ContentBlock::ToolUse {
                            id: "toolu_a".into(),
                            name: "Read".into(),
                            input,
                        },
                    ],
                ),
                message(
                    Role::User,
                    vec![ContentBlock::ToolResult {
                        tool_use_id: "toolu_a".into(),
                        content: ToolContent::Text("} {\"k\": [".into()),
                        is_error: true,
                    }],
                ),
                message(
                    Role::Assistant,
                    vec![ContentBlock::Thinking {
                        thinking: "only".into(),
                        signature: "sig".into(),
                    }],
                ),
                message(Role::User, vec![ContentBlock::text("and then?")]),
                message(
                    Role::Assistant,
                    vec![
                        ContentBlock::text("done"),
                        ContentBlock::Thinking {
                            thinking: "late".into(),
                            signature: "sig".into(),
                        },
                    ],
                ),
                message(Role::User, vec![ContentBlock::text("thanks")]),
            ]
        }

        #[test]
        fn the_messages_with_a_breakpoint_go_out_as_their_bytes_cut_where_it_goes() {
            let all = varied();
            for oauth in [false, true] {
                for long_turn in [false, true] {
                    for count in 1..=all.len() {
                        let request = Request {
                            long_turn,
                            ..request("claude-opus-5-5", all[..count].to_vec())
                        };
                        let text = prepare(&request, oauth, &[]).body.text();
                        let sent: Value = serde_json::from_str(&text).unwrap();
                        let case = format!("oauth {oauth}, long {long_turn}, {count} messages");
                        // Rebuilding the messages as JSON, the way the lot did before.
                        let mut expected = sent.clone();
                        for (at, original) in all[..count].iter().enumerate() {
                            let ttl = breakpoints(&sent)
                                .into_iter()
                                .find(|(path, _)| path.starts_with(&format!("messages.{at}.")))
                                .map(|(_, ttl)| ttl);
                            let mut value = json!(original.message());
                            if at == 0 && oauth {
                                // The system prompt moved in front of its blocks.
                                continue;
                            }
                            if let Some(ttl) = ttl {
                                let block = value["content"]
                                    .as_array_mut()
                                    .unwrap()
                                    .iter_mut()
                                    .rev()
                                    .find(|block| is_cacheable(block))
                                    .unwrap();
                                block["cache_control"] = json!({ "type": "ephemeral", "ttl": ttl });
                            }
                            expected["messages"][at] = value;
                        }
                        assert_eq!(sent, expected, "{case}");
                        assert_eq!(canonical(sent).to_string(), text, "{case}");
                    }
                }
            }
        }

        #[test]
        fn right_after_a_compaction_the_third_point_is_on_the_end_of_the_summary() {
            let mut messages = working(1);
            messages.push(message(
                Role::Assistant,
                vec![
                    ContentBlock::Compaction {
                        content: Some("the work so far".into()),
                    },
                    ContentBlock::text("going on"),
                ],
            ));
            messages.push(message(Role::User, vec![ContentBlock::text("ok")]));
            let request = request("claude-opus-5-5", messages.clone());

            let text = prepare(&request, false, &[]).body.text();
            let sent: Value = serde_json::from_str(&text).unwrap();

            assert_eq!(
                breakpoints(&sent),
                [
                    ("system.0".to_owned(), "1h".to_owned()),
                    ("messages.3.content.0".to_owned(), "5m".to_owned()),
                    ("messages.4.content.0".to_owned(), "5m".to_owned()),
                ]
            );
            assert_eq!(canonical(sent.clone()).to_string(), text);
            assert_eq!(sent["messages"][3]["content"][0]["type"], "compaction");

            // A turn later the summary is the previous turn's own end: the usual point.
            messages.push(message(Role::Assistant, vec![ContentBlock::text("a")]));
            messages.push(message(Role::User, vec![ContentBlock::text("b")]));
            let later = body(
                &Request {
                    messages: messages.into(),
                    ..request
                },
                false,
                &[],
            );
            assert_eq!(
                breakpoints(&later)[1..],
                [
                    ("messages.4.content.0".to_owned(), "5m".to_owned()),
                    ("messages.6.content.0".to_owned(), "5m".to_owned()),
                ]
            );
        }

        #[test]
        fn an_edit_of_the_api_leaves_every_message_with_the_bytes_it_had() {
            let plain = request("claude-opus-5-5", working(6));
            let edited = Request {
                clearing: clearing(),
                ..plain.clone()
            };

            let (before, after) = (body(&plain, true, &[]), body(&edited, true, &[]));

            assert_eq!(before["messages"], after["messages"]);
            assert_eq!(before["system"], after["system"]);
            assert_eq!(before["tools"], after["tools"]);
            assert!(before.get("context_management").is_none());
            let edits = after["context_management"]["edits"].as_array().unwrap();
            assert_eq!(edits[0]["type"], "clear_thinking_20251015");
            assert_eq!(edits[1]["type"], "clear_tool_uses_20250919");
        }

        #[test]
        fn the_reasoning_edit_needs_a_model_that_reasons_by_default() {
            let request = Request {
                clearing: clearing(),
                ..request("claude-sonnet-4-5", working(2))
            };
            let edits = body(&request, true, &[])["context_management"]["edits"].clone();
            assert_eq!(edits.as_array().unwrap().len(), 1);
            assert_eq!(edits[0]["type"], "clear_tool_uses_20250919");
        }

        #[test]
        fn the_compaction_goes_in_at_the_threshold_with_its_beta_and_a_refusal_removes_it() {
            let request = Request {
                compaction: Compaction::Threshold(900_000),
                clearing: clearing(),
                ..request("claude-opus-5-5", working(2))
            };

            let all = prepare(&request, true, &[]);
            assert_eq!(all.features, [Feature::Clearing, Feature::Compaction]);
            assert_eq!(
                all.betas(),
                [
                    BINDING_BETA,
                    "context-management-2025-06-27",
                    "compact-2026-01-12"
                ]
            );
            let edits = serde_json::from_str::<Value>(&all.body.text()).unwrap()
                ["context_management"]["edits"]
                .clone();
            assert_eq!(edits[2]["type"], "compact_20260112");
            assert_eq!(edits[2]["trigger"]["value"], 900_000);

            let without = prepare(&request, true, &[Feature::Compaction]);
            assert_eq!(without.features, [Feature::Clearing]);
            let bare = prepare(&request, true, &[Feature::Compaction, Feature::Clearing]);
            assert!(bare.features.is_empty());
            assert_eq!(bare.betas(), [BINDING_BETA]);
            assert!(
                serde_json::from_str::<Value>(&bare.body.text()).unwrap()["context_management"]
                    .is_null()
            );
        }

        #[test]
        fn a_refusal_names_the_beta_that_the_api_did_not_accept() {
            let both = [Feature::Clearing, Feature::Compaction];
            for (message, wanted) in [
                (
                    "Unexpected value(s) `compact-2026-01-12` for the `anthropic-beta` header.",
                    Some(Feature::Compaction),
                ),
                (
                    "Unexpected value(s) `context-management-2025-06-27` for the `anthropic-beta` header.",
                    Some(Feature::Clearing),
                ),
                (
                    "context_management.edits.1.type: unknown edit clear_tool_uses_20250919",
                    Some(Feature::Clearing),
                ),
                (
                    "Unexpected value for the anthropic-beta header",
                    Some(Feature::Clearing),
                ),
                ("max_tokens: must be positive", None),
            ] {
                assert_eq!(declined_beta(&both, message), wanted, "{message}");
            }
            assert_eq!(declined_beta(&[], "anthropic-beta"), None);
        }

        /// A conversation of one turn, a system message, then the next prompt.
        fn with_system(blocks: Vec<ContentBlock>) -> Vec<SharedMessage> {
            let mut messages = working(1);
            messages.push(message(Role::System, blocks));
            messages.push(message(Role::User, vec![ContentBlock::text("next")]));
            messages
        }

        fn effort_message(effort: Effort) -> Vec<ContentBlock> {
            SystemNotice::effort(effort).message().content
        }

        #[test]
        fn an_effort_is_written_as_the_output_config_of_the_system_message_and_asks_for_its_beta() {
            let request = request("claude-opus-5-5", with_system(effort_message(Effort::High)));
            let prepared = prepare(&request, true, &[]);
            assert_eq!(prepared.features, [Feature::EffortMessages]);
            assert!(prepared.betas().contains(&EFFORT_MESSAGES_BETA));
            let body = body(&request, true, &[]);
            assert_eq!(
                body["messages"][3],
                json!({
                    "role": "system",
                    "output_config": { "effort": "high" },
                    "content": [],
                })
            );
            assert!(body.get("output_config").is_none());
        }

        #[test]
        fn a_refused_beta_takes_the_effort_from_the_message_and_the_message_goes_when_nothing_is_left()
         {
            let request = request("claude-opus-5-5", with_system(effort_message(Effort::High)));
            let prepared = prepare(&request, true, &[Feature::EffortMessages]);
            assert!(prepared.features.is_empty());
            let body = body(&request, true, &[Feature::EffortMessages]);
            let roles = body["messages"]
                .as_array()
                .unwrap()
                .iter()
                .map(|message| message["role"].as_str().unwrap())
                .collect::<Vec<_>>();
            assert!(!roles.contains(&"system"), "{roles:?}");
        }

        #[test]
        fn a_model_without_the_effort_per_message_loses_it_and_keeps_the_rest_of_the_message() {
            let mut blocks = effort_message(Effort::High);
            blocks.push(ContentBlock::text("Check the diff first."));
            // Opus 4.8 takes system messages, not the effort in them.
            let request = request("claude-opus-4-8", with_system(blocks));
            let prepared = prepare(&request, true, &[]);
            assert!(prepared.features.is_empty());
            let body = body(&request, true, &[]);
            assert_eq!(body["messages"][3]["role"], "system");
            assert!(body["messages"][3].get("output_config").is_none());
            assert_eq!(
                body["messages"][3]["content"][0]["text"],
                "Check the diff first."
            );
        }

        #[test]
        fn a_model_that_takes_no_system_message_never_sees_one() {
            let request = request("claude-sonnet-5", with_system(effort_message(Effort::High)));
            let body = body(&request, true, &[]);
            assert!(
                body["messages"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|message| message["role"] != "system")
            );
        }

        #[test]
        fn a_system_message_is_never_a_breakpoint() {
            let request = request("claude-opus-5-5", with_system(effort_message(Effort::Low)));
            let found = breakpoints(&body(&request, true, &[]));
            assert!(
                found
                    .iter()
                    .all(|(path, _)| !path.starts_with("messages.3.")),
                "{found:?}"
            );
        }

        #[test]
        fn the_effort_asked_is_brought_to_the_level_the_model_has() {
            assert_eq!(
                wire_effort("claude-opus-4-5", Effort::XHigh),
                Some(Effort::High)
            );
            assert_eq!(
                wire_effort("claude-opus-4-6", Effort::XHigh),
                Some(Effort::High)
            );
            assert_eq!(
                wire_effort("claude-opus-4-6", Effort::Max),
                Some(Effort::Max)
            );
            assert_eq!(
                wire_effort("claude-opus-5-5", Effort::XHigh),
                Some(Effort::XHigh)
            );
            assert_eq!(wire_effort("claude-haiku-4-5", Effort::High), None);
        }

        #[test]
        fn the_effort_of_a_message_the_request_cannot_send_goes_with_the_request() {
            let request = Request {
                effort: Some(Effort::Low),
                ..request("claude-opus-5-5", with_system(effort_message(Effort::High)))
            };
            let carried =
                |refused: &[Feature]| body(&request, true, refused)["output_config"].clone();
            assert_eq!(
                carried(&[]),
                json!({ "effort": "low" }),
                "the message says it"
            );
            assert_eq!(
                carried(&[Feature::EffortMessages]),
                json!({ "effort": "high" })
            );
            // Opus 4.8 takes system messages and not the effort in them.
            let opus_4_8 = Request {
                model: "claude-opus-4-8".into(),
                ..request
            };
            assert_eq!(
                body(&opus_4_8, true, &[])["output_config"],
                json!({ "effort": "high" })
            );
        }

        #[test]
        fn a_request_that_adapts_a_system_message_does_not_assemble_the_history_again() {
            let reminder = vec![
                ContentBlock::MessageOptions {
                    clear_at: Some(crate::ClearAt::NextUserMessage),
                    effort: Some(Effort::High),
                },
                ContentBlock::text("Look at the diff first."),
            ];
            let mut transcript: Transcript = with_system(reminder).into();
            for turn in 0..40 {
                transcript.push(message(
                    Role::Assistant,
                    vec![ContentBlock::text(format!("a{turn}"))],
                ));
                transcript.push(message(
                    Role::User,
                    vec![ContentBlock::text(format!("u{turn}"))],
                ));
            }
            let refused = [Feature::EffortMessages];
            let adapted = |transcript: &Transcript| {
                let request = request("claude-opus-5-5", Vec::new());
                let request = Request {
                    messages: transcript.clone(),
                    ..request
                };
                let chunks = prepare(&request, true, &refused).body.chunks();
                chunks
                    .into_iter()
                    .find(|chunk| chunk.windows(8).any(|window| window == b"clear_at"))
                    .expect("the message is in the body without its effort")
            };
            let first = adapted(&transcript);
            assert!(!String::from_utf8_lossy(&first).contains("output_config"));
            for turn in 40..44 {
                transcript.push(message(
                    Role::Assistant,
                    vec![ContentBlock::text(format!("a{turn}"))],
                ));
                transcript.push(message(
                    Role::User,
                    vec![ContentBlock::text(format!("u{turn}"))],
                ));
            }
            let second = adapted(&transcript);
            assert_eq!(
                first.as_ptr(),
                second.as_ptr(),
                "the adapted message was written once and shared"
            );
        }
    }
}
