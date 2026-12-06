//! Native Anthropic Messages, OpenAI Responses and Gemini adapters, the OpenAI-compatible Chat
//! Completions adapter, OAuth, named accounts (ADR 0004, 0016).
//!
//! This module fixes the contract shared by every provider and by `tmrw-core`: the request, the
//! content blocks of the conversation, the streamed events, the typed errors and the capabilities
//! each adapter declares.

mod accounts;
mod anthropic;
mod auth;
#[cfg(any(test, feature = "bench"))]
#[doc(hidden)]
pub mod bench;
mod cache;
mod claude;
mod compat;
mod context_management;
mod delegation;
mod fallback;
mod gemini;
mod key_helper;
mod loopback;
mod network;
pub use network::proxy_problem;
mod openai;
#[cfg(test)]
mod prepare_cost;
mod quota;
mod retry;
mod secret;
mod shared;
mod sse;
mod stream;
mod version;
pub use version::{set_version, user_agent, version};

pub use accounts::{
    ANTHROPIC, Account, AccountPlan, AccountRegistry, GEMINI, Imported, LoggedOut, Method, OPENAI,
    Registry, Source, TokenState, import, import_account, is_valid_name, login_account,
    login_account_api_key, login_account_api_key_for, login_account_default, login_account_native,
    logout, logout_account,
};
pub use quota::{Quota, Window};

/// Signs in to ChatGPT (`openai`) or Google (`gemini`) natively and saves the login in tmrw's own
/// auth file. Experimental. `paste` gets the URL to open and returns the code, if the redirect
/// does not come first.
///
/// # Errors
/// The redirect fails, or the code is refused.
pub async fn login_native(
    provider: &str,
    paste: impl FnOnce(&str) -> std::io::Result<String> + Send + 'static,
) -> Result<(), ProviderError> {
    loopback::login(provider, &AuthStore::default_path(), paste).await
}

/// Signs in to ChatGPT without a browser (`--device-auth`): `announce` gets the page and the
/// one-time code to type there. Experimental.
///
/// # Errors
/// The code is refused or expires.
pub async fn login_device_chatgpt(announce: impl FnOnce(&str, &str)) -> Result<(), ProviderError> {
    loopback::login_device(&AuthStore::default_path(), announce).await
}

/// Forgets tmrw's own login of `provider`: its entry of the auth file is deleted.
///
/// # Errors
/// The auth file cannot be rewritten.
pub fn logout_native(provider: &str) -> Result<(), ProviderError> {
    AuthStore::for_provider(AuthStore::default_path(), provider).remove()
}

pub use anthropic::{AnthropicConfig, AnthropicProvider};
pub use auth::{
    AuthStore, LoginAttempt, OAuthEndpoints, OAuthTokens, StoredCredential,
    claude_credentials_path, codex_auth_path, fork_auth_path, gemini_cli_path, login,
    login_api_key, login_with,
};
pub use cache::{CacheMiss, CacheTurn, MissCause};
pub use claude::ClaudeModel;
pub use compat::{CompatConfig, CompatProvider, Endpoint, Probed, endpoints, is_local_endpoint};
pub use context_management::{
    ADVISOR_BETA, ADVISOR_TOOL, CLEAR_AT_BETA, ClearAt, EFFORT_MESSAGES_BETA, Feature,
    INLINE_TOOLS_BETA, KEPT_TOOL_USES, ServerClearing, SystemNotice, ThinkingKeep, ToolChange,
    ToolUseClearing,
};
pub use delegation::{
    AccessToken, Delegation, Pushed, TokenHolder, issue_access, issue_access_after,
    issue_access_with, receive,
};
pub use fallback::FallbackProvider;
pub use gemini::{GeminiConfig, GeminiProvider};
pub use key_helper::{ApiKeyHelper, DEFAULT_HELPER_TTL};
pub use openai::{CacheTtl, ExplicitCache, OpenAiConfig, OpenAiProvider, effort_update};
pub use retry::{RetryPolicy, RetryProvider};
pub use secret::Secret;
pub use shared::{Recorded, SharedMessage, ToolSpecs, Transcript};

use base64::Engine;
use futures::StreamExt;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::borrow::Cow;
use std::str::FromStr;

/// The name `route` gives to every model served through a named OpenAI-compatible endpoint.
pub const COMPAT: &str = "compat";

/// The provider that serves `model`: the one whose API names it. `endpoint/model` (`ollama/qwen3`,
/// `openrouter/openai/gpt-5`) goes to the OpenAI-compatible adapter, which finds the endpoint by
/// its name. A model nothing recognizes goes to Anthropic, the default. `--provider` overrides
/// this.
pub fn route(model: &str) -> &'static str {
    if split_endpoint(model).is_some() {
        return COMPAT;
    }
    let model = model.to_ascii_lowercase();
    if model.starts_with("gemini-") || model.starts_with("models/gemini-") {
        return GEMINI;
    }
    let reasoning_series = model
        .strip_prefix('o')
        .is_some_and(|rest| rest.starts_with(|ch: char| ch.is_ascii_digit()));
    if reasoning_series
        || ["gpt-", "codex-", "chatgpt-"]
            .iter()
            .any(|p| model.starts_with(p))
    {
        return OPENAI;
    }
    ANTHROPIC
}

/// `endpoint/model` as its two parts. The endpoint is a name of the form `[a-z0-9][a-z0-9_-]*`;
/// the model is everything after the first slash, slashes included (`openai/gpt-5` on OpenRouter,
/// `hf.co/user/model` on Ollama).
pub fn split_endpoint(model: &str) -> Option<(&str, &str)> {
    let (endpoint, name) = model.split_once('/')?;
    let valid = endpoint.starts_with(|ch: char| ch.is_ascii_lowercase() || ch.is_ascii_digit())
        && endpoint
            .chars()
            .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-' || ch == '_');
    (valid && !name.is_empty() && endpoint != "models").then_some((endpoint, name))
}

/// How an adapter caches the prompt prefix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheMode {
    None,
    /// The caller places explicit breakpoints with a lifetime (Anthropic `cache_control`).
    Breakpoints,
    /// The provider caches the longest common prefix by itself; a key routes requests of one
    /// conversation to the same cache (OpenAI `prompt_cache_key`).
    Keyed,
    /// The provider caches the longest common prefix by itself, with nothing to send and no key
    /// (Gemini implicit caching, DeepSeek).
    Automatic,
}

/// What an adapter declares it can do for a model (ADR 0016). The core picks its path from this
/// and never from the name of the provider: `ToolSearch` answers with `tool_reference` blocks
/// where `deferred_tools` holds and with a text block of definitions elsewhere; `WebSearch` is
/// offered only where `server_tools` holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Capabilities {
    pub cache: CacheMode,
    /// A tool sent with `defer_loading` stays out of the cached prefix until it is referenced.
    pub deferred_tools: bool,
    /// Tools the API runs itself, such as `web_search`.
    pub server_tools: bool,
    /// Runs the `advisor` tool on its side: a stronger model that reviews the work (Anthropic).
    pub advisor: bool,
    /// Honors [`Request::effort`].
    pub effort: bool,
    /// Streams the model's reasoning as [`StreamEvent::ThinkingDelta`].
    pub thinking: bool,
    pub images: bool,
    /// Takes images and PDFs in tool results ([`ResultBlock::Image`], [`ResultBlock::Document`]).
    /// Elsewhere a tool that would return one says it cannot.
    pub tool_result_media: bool,
    /// Context window, in tokens.
    pub max_context: u64,
    /// Compacts the conversation on its own side (OpenAI): [`Request::compaction`] is honored and
    /// [`Provider::compact`] answers. What it keeps is opaque and encrypted, and the reasoning
    /// survives it; a summary the client writes would not.
    pub server_compaction: bool,
    /// Compacts the conversation on its own side once a request is over a threshold, and nowhere
    /// else (Anthropic): [`Request::compaction`] with a `Threshold` is honored, there is no call
    /// of its own for [`Provider::compact`] and no item to keep. The reply carries the summary,
    /// the history of the client stays whole, and the API ignores what precedes it.
    pub threshold_compaction: bool,
    /// Drops the oldest tool results, and the reasoning, from what it reads, where
    /// [`Request::clearing`] says so, and leaves the messages of the client as they are
    /// (Anthropic context editing).
    pub server_clearing: bool,
    /// Takes `role: "system"` messages in the middle of the conversation (Anthropic, on the
    /// models that do). Elsewhere the core says a reminder in a user message, and an adapter
    /// leaves the system messages of a history out.
    pub system_messages: bool,
    /// The least a call must add to what the cache holds for the addition to be cached; below it
    /// the last tokens of the request are processed again at the full price (Gemini 4: the last
    /// 2 050 tokens of the request, when the call adds fewer). 0 where no such step exists.
    pub min_cached_turn: u64,
    /// The least a request must hold for the implicit cache to take it at all: below it nothing
    /// is cached, whatever the call adds (Gemini: 4 096 tokens for the 3.x and 4 models, 2 048 for
    /// the 2.5 ones). Distinct from `min_cached_turn`, which is about what a call adds to a
    /// conversation that is already cached. 0 where the adapter diagnoses it itself or has none.
    pub min_cacheable: u64,
    /// The least `max_tokens` a request may ask for: what a call that only reads the cache (a
    /// ping, ADR 0018) asks. The Responses API of OpenAI refuses fewer than 16.
    pub min_output_tokens: u32,
}

impl Default for Capabilities {
    /// What nothing can be assumed to do.
    fn default() -> Self {
        Self {
            cache: CacheMode::None,
            deferred_tools: false,
            server_tools: false,
            advisor: false,
            effort: false,
            thinking: false,
            images: false,
            tool_result_media: false,
            max_context: 128_000,
            server_compaction: false,
            threshold_compaction: false,
            server_clearing: false,
            system_messages: false,
            min_cached_turn: 0,
            min_cacheable: 0,
            min_output_tokens: 1,
        }
    }
}

/// How hard the model reasons. An adapter maps it to what the model accepts and lowers it to the
/// highest level the model has.
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Effort {
    Low,
    Medium,
    High,
    #[serde(rename = "xhigh")]
    XHigh,
    Max,
}

impl Effort {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::XHigh => "xhigh",
            Self::Max => "max",
        }
    }
}

impl FromStr for Effort {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        match text.to_ascii_lowercase().as_str() {
            "low" => Ok(Self::Low),
            "medium" => Ok(Self::Medium),
            "high" => Ok(Self::High),
            "xhigh" => Ok(Self::XHigh),
            "max" => Ok(Self::Max),
            _ => Err(format!(
                "unknown effort '{text}': use low, medium, high, xhigh or max"
            )),
        }
    }
}

/// A provider streams one model turn per call. The core reloads history and calls again for the
/// next turn; a provider never runs tools itself.
pub trait Provider: Send + Sync {
    fn stream(&self, request: Request) -> BoxStream<'static, Result<StreamEvent, ProviderError>>;

    /// What this adapter does for `model`.
    fn capabilities(&self, _model: &str) -> Capabilities {
        Capabilities::default()
    }

    /// The block that has the effort of a conversation on `model` become `effort` from where it
    /// stands in the history, which leaves the prefix of the request, and the cache entries
    /// behind it, as they are. `None` when the model has no such item: its effort can only change
    /// with the request, and the prefix with it.
    fn effort_update(&self, _model: &str, _effort: Effort) -> Option<ContentBlock> {
        None
    }

    /// The system message that has the effort of a conversation on `model` become `effort` from
    /// where it stands in the history, which leaves the top-level setting, and the cache entries
    /// behind it, as they are. `None` when the model takes no such message, or the account was
    /// refused it: the effort then changes with the request.
    fn effort_notice(&self, _model: &str, _effort: Effort) -> Option<SystemNotice> {
        None
    }

    /// Whether `model` has a fast tier (`/fast`, decision L12-3): Anthropic's fast mode,
    /// OpenAI's `service_tier: priority`.
    fn fast_mode(&self, _model: &str) -> bool {
        false
    }

    /// The efforts a user can choose for `model`, lowest first: none when the model takes no
    /// effort. The adapters that go beyond `high` for some models say so.
    fn efforts(&self, model: &str) -> Vec<Effort> {
        if self.capabilities(model).effort {
            vec![Effort::Low, Effort::Medium, Effort::High]
        } else {
            Vec::new()
        }
    }

    /// Has the provider compact the conversation of `request` on its own side, in a call of its
    /// own. Only an adapter whose [`Capabilities::server_compaction`] holds answers; the error of
    /// the others is an `InvalidRequest`, the one a refusal of the endpoint is too, and the caller
    /// then summarizes by itself.
    fn compact(&self, _request: Request) -> BoxFuture<'static, Result<Compacted, ProviderError>> {
        Box::pin(async {
            Err(ProviderError {
                kind: ErrorKind::InvalidRequest,
                message: "this provider has no compaction of its own".into(),
            })
        })
    }
}

/// What a provider keeps of a conversation it compacted: opaque items, to be sent back as they
/// are in place of what they replace. Each one is a [`ContentBlock::is_compaction`] block, but
/// for the [`ContentBlock::is_configuration_update`] block that restores the settings of the
/// conversation after them, when it had any.
#[derive(Debug, Clone, PartialEq)]
pub struct Compacted {
    pub blocks: Vec<ContentBlock>,
    /// What the call of the compaction consumed.
    pub usage: Usage,
}

/// Whether a request has the provider compact the conversation (OpenAI), and how.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Compaction {
    #[default]
    Off,
    /// The provider compacts by itself once the request holds this many tokens: the compaction
    /// item is part of the reply, ahead of what the model says.
    Threshold(u64),
    /// The request ends with the order to compact now. The reply holds the compaction item and
    /// nothing the model decided.
    Trigger,
}

/// The stream of a request that moved between accounts before it was served: one
/// [`StreamEvent::AccountSwitch`] per move, then `rest`. The switches belong to the request, so
/// that concurrent sessions each see their own.
pub(crate) fn with_switches(
    switches: Vec<AccountSwitch>,
    rest: BoxStream<'static, Result<StreamEvent, ProviderError>>,
) -> BoxStream<'static, Result<StreamEvent, ProviderError>> {
    if switches.is_empty() {
        return rest;
    }
    futures::stream::iter(
        switches
            .into_iter()
            .map(|switch| Ok(StreamEvent::AccountSwitch(switch))),
    )
    .chain(rest)
    .boxed()
}

/// A request that moved from one account of a provider to the next because the first one's
/// subscription window was exhausted (ADR 0016). The new account starts without the prompt cache
/// of the old one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountSwitch {
    pub provider: String,
    pub from: String,
    pub to: String,
    /// For example `five_hour window exhausted, resets in 2h14`.
    pub reason: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Request {
    pub model: String,
    /// Shared: a session sends the same prompt every turn without copying it.
    pub system: std::sync::Arc<str>,
    pub messages: Transcript,
    /// Shared: the sessions of one configuration send the same tools, and a request copies neither
    /// their schemas nor what an adapter wrote of them.
    pub tools: ToolSpecs,
    pub max_tokens: u32,
    /// Asked reasoning effort; an adapter without the capability ignores it.
    pub effort: Option<Effort>,
    /// Identifies the conversation, so that a provider that routes by key keeps its requests on
    /// the same cache.
    pub cache_key: Option<String>,
    /// The first block of the first message is the session's context, written once and sent with
    /// the same bytes for the whole conversation and its resumes. An adapter with explicit
    /// breakpoints ends a long-lived cached region on that block; the others ignore it.
    pub frozen_head: bool,
    /// Has the provider compact the conversation; an adapter without
    /// [`Capabilities::server_compaction`] ignores it.
    pub compaction: Compaction,
    /// What the API drops of its own context before it reads it; an adapter without
    /// [`Capabilities::server_clearing`] ignores it.
    pub clearing: ServerClearing,
    /// The entries the conversation writes to the cache live an hour, not the 5 minutes: the
    /// session worked out that the wait before its next call is likely to outlast them and that
    /// the longer entry pays (ADR 0018). The prefix entries are an hour whatever this says; an
    /// adapter without explicit breakpoints ignores it.
    pub long_turn: bool,
    /// The call only writes the cache for the conversation, and says nothing: the warm-up before
    /// a fan-out or the first turn of a cold session. An adapter without an explicit cache
    /// ignores it.
    pub prewarm: bool,
    /// What the settings say of the model's reasoning: `alwaysThinkingEnabled`,
    /// `MAX_THINKING_TOKENS`.
    pub thinking: Thinking,
    /// The fast tier of the provider (`/fast`, decision L12-3): Anthropic's fast mode,
    /// `service_tier: priority` at OpenAI; the other adapters ignore it.
    pub fast: bool,
}

/// The reasoning the settings ask for, as Claude Code reads them: `alwaysThinkingEnabled: false`
/// or `CLAUDE_CODE_DISABLE_THINKING` turn it off, `MAX_THINKING_TOKENS` bounds it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Thinking {
    /// No reasoning: Anthropic's `thinking: disabled`.
    pub off: bool,
    /// At most this many tokens of reasoning, on the models that take a budget.
    pub budget: Option<u32>,
    /// `showThinkingSummaries`: the summary is asked of the APIs that give it only on demand.
    pub summaries: bool,
}

/// A lifetime the settings give the entries a conversation writes to the cache, in place of the
/// one the session works out: `5m` or `1h`, as Claude Code's `promptCacheTtl`,
/// `subagentPromptCacheTtl` and an agent's `experimental.cacheTtl` name it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptCacheTtl {
    FiveMinutes,
    OneHour,
}

impl PromptCacheTtl {
    /// `5m` or `1h`; any other value sets nothing, as in Claude Code.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim() {
            "5m" => Some(Self::FiveMinutes),
            "1h" => Some(Self::OneHour),
            _ => None,
        }
    }

    /// Whether the entries take the long lifetime.
    pub fn long(self) -> bool {
        self == Self::OneHour
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    User,
    Assistant,
    /// A message of the middle of the conversation that speaks with the authority of the system
    /// prompt (see [`SystemNotice`]). Only the adapters of the models that take it send it.
    System,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub role: Role,
    pub content: Vec<ContentBlock>,
}

/// Content blocks use the Anthropic Messages shape, so they round-trip through the API unchanged.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentBlock {
    Text {
        text: String,
        /// The sources the text cites (a `web_search` answer), as the API wrote them. Absent
        /// from most blocks, where it holds nothing and allocates nothing.
        #[serde(default, skip_serializing_if = "Citations::is_empty")]
        citations: Citations,
    },
    Thinking {
        thinking: String,
        signature: String,
    },
    ToolUse {
        id: String,
        name: String,
        input: Value,
    },
    ToolResult {
        tool_use_id: String,
        content: ToolContent,
        #[serde(default)]
        is_error: bool,
    },
    /// A call to a tool the API runs itself (`web_search`). Kept as the API sent it, and sent
    /// back as is: the next request must carry it, with its result, to follow the conversation.
    ServerToolUse {
        id: String,
        name: String,
        input: Value,
    },
    /// The results of a `web_search`, or its error object. `encrypted_content` of each result
    /// must travel back unchanged, so the content stays opaque.
    WebSearchToolResult {
        tool_use_id: String,
        content: Value,
    },
    /// The answer of the `advisor` tool, or its error object (`advisor_tool_unavailable`), kept
    /// as the API sent it: the next request must carry it back unchanged.
    AdvisorToolResult {
        tool_use_id: String,
        content: Value,
    },
    /// An image the user attached to a prompt. The bytes travel inside the block, as base64, so
    /// that the journal keeps them once and a resume sends the very same text.
    Image {
        source: ImageSource,
    },
    /// The summary the Anthropic API wrote at its threshold (`compact_20260112`), opening the
    /// reply. Sent back as it is: the API ignores what precedes the last one, so the history of
    /// the client stays whole and the context shrinks on its side. `None` when the compaction
    /// produced no summary (the API then ignores the block). Not [`ContentBlock::is_compaction`]:
    /// nothing of the history is replaced here.
    /// <https://platform.claude.com/docs/en/build-with-claude/compaction-threshold>
    Compaction {
        content: Option<String>,
    },
    /// What a `system` message says besides its blocks: the API takes them as fields of the
    /// message and not as blocks, so the history keeps them here, first in the message, and the
    /// adapter writes them where they belong. That keeps the journal and the replay of a message
    /// to its blocks, whatever the message is.
    MessageOptions {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        clear_at: Option<ClearAt>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        effort: Option<Effort>,
    },
    /// A tool offered from here on, in a `system` message: a reference to one the request
    /// declares or its definition, as the API writes it.
    ToolAddition {
        tool: Value,
    },
    /// A tool withdrawn from here on, in a `system` message.
    ToolRemoval {
        tool: Value,
    },
}

/// Where the bytes of an image are: the `source` of an Anthropic `image` block.
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ImageSource {
    Base64 { media_type: String, data: String },
}

impl ImageSource {
    /// The most bytes the base64 text of an image may have: 5 MB, the limit of Amazon Bedrock
    /// and of Google's Vertex AI, the lowest of the platforms that serve Claude (the first-party
    /// API takes 10 MB), measured on that text.
    pub const MAX_BASE64_BYTES: usize = 5 * 1024 * 1024;
    /// The most bytes an image may have before base64: three quarters of
    /// [`Self::MAX_BASE64_BYTES`].
    pub const MAX_BYTES: usize = Self::MAX_BASE64_BYTES / 4 * 3;
    /// The formats every adapter that takes images takes.
    pub const MEDIA_TYPES: [&'static str; 4] =
        ["image/png", "image/jpeg", "image/gif", "image/webp"];

    pub fn base64(media_type: &str, bytes: &[u8]) -> Self {
        Self::Base64 {
            media_type: media_type.to_owned(),
            data: base64::engine::general_purpose::STANDARD.encode(bytes),
        }
    }

    pub fn media_type(&self) -> &str {
        match self {
            Self::Base64 { media_type, .. } => media_type,
        }
    }

    /// The base64 text of the image.
    pub fn data(&self) -> &str {
        match self {
            Self::Base64 { data, .. } => data,
        }
    }

    /// The image as a `data:` URL, which OpenAI and the servers that copy it take.
    pub(crate) fn data_url(&self) -> String {
        format!("data:{};base64,{}", self.media_type(), self.data())
    }

    /// Whether the image can be sent: a known format, valid base64 of at most
    /// [`Self::MAX_BASE64_BYTES`].
    ///
    /// # Errors
    /// A message for the user that says what is wrong.
    pub fn check(&self) -> Result<(), String> {
        let media_type = self.media_type();
        if !Self::MEDIA_TYPES.contains(&media_type) {
            return Err(format!(
                "unsupported image type '{media_type}': use {}",
                Self::MEDIA_TYPES.join(", ")
            ));
        }
        let data = self.data();
        let megabytes = |bytes: usize| bytes as f64 / (1024.0 * 1024.0);
        if data.len() > Self::MAX_BASE64_BYTES {
            return Err(format!(
                "the image is {:.1} MB once encoded, over the {} MB limit",
                megabytes(data.len()),
                Self::MAX_BASE64_BYTES / (1024 * 1024)
            ));
        }
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(data)
            .map_err(|error| format!("the image is not valid base64: {error}"))?;
        if decoded.is_empty() {
            return Err("the image is empty".to_owned());
        }
        Ok(())
    }
}

/// Where the bytes of a document are: the `source` of an Anthropic `document` block.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DocumentSource {
    Base64 { media_type: String, data: String },
}

impl DocumentSource {
    /// The most bytes a PDF may have, before base64: what keeps its text under the 32 MB of an
    /// Anthropic request.
    pub const MAX_BYTES: usize = 24 * 1024 * 1024;

    pub fn pdf(bytes: &[u8]) -> Self {
        Self::Base64 {
            media_type: "application/pdf".to_owned(),
            data: base64::engine::general_purpose::STANDARD.encode(bytes),
        }
    }

    pub fn media_type(&self) -> &str {
        match self {
            Self::Base64 { media_type, .. } => media_type,
        }
    }

    /// The base64 text of the document.
    pub fn data(&self) -> &str {
        match self {
            Self::Base64 { data, .. } => data,
        }
    }

    /// The document as a `data:` URL, which OpenAI takes.
    pub(crate) fn data_url(&self) -> String {
        format!("data:{};base64,{}", self.media_type(), self.data())
    }
}

impl ContentBlock {
    /// A text block that cites nothing.
    pub fn text(text: impl Into<String>) -> Self {
        Self::Text {
            text: text.into(),
            citations: Citations::default(),
        }
    }

    /// A block that only a `system` message holds: its options and the tools it offers or
    /// withdraws.
    pub fn is_system_only(&self) -> bool {
        matches!(
            self,
            Self::MessageOptions { .. } | Self::ToolAddition { .. } | Self::ToolRemoval { .. }
        )
    }

    /// An item the provider's own compaction wrote: opaque, encrypted, sent back as it is. It
    /// replaces the conversation before it and keeps the reasoning that follows valid.
    pub fn is_compaction(&self) -> bool {
        matches!(self, Self::Thinking { signature, .. } if signature.starts_with(openai::COMPACTION_PREFIX))
    }

    /// A `configuration_update` item of OpenAI: the effort or the output format of the session
    /// changed here. It stays where it was made, and goes back with the conversation; a
    /// compaction keeps the last one in force.
    pub fn is_configuration_update(&self) -> bool {
        matches!(self, Self::Thinking { signature, .. } if signature.starts_with(openai::CONFIGURATION_PREFIX))
    }
}

/// The citations of a text block: each one where a part of the text comes from
/// (`web_search_result_location` with its `url`, `title`, `cited_text` and `encrypted_index`, or
/// another location the API defines). Opaque, kept in the order the stream gave them and sent
/// back unchanged: the API checks what it encrypted. `null` reads as none.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(transparent)]
pub struct Citations(Vec<Value>);

impl Citations {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// One more citation, from a `citations_delta`.
    pub fn push(&mut self, citation: Value) {
        self.0.push(citation);
    }

    pub fn iter(&self) -> impl Iterator<Item = &Value> {
        self.0.iter()
    }
}

impl<'de> Deserialize<'de> for Citations {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Option::<Vec<Value>>::deserialize(deserializer).map(|list| Self(list.unwrap_or_default()))
    }
}

/// What a `tool_result` holds. Text is a plain string, as the journal has always stored it; blocks
/// are the array form of the API, used for the `tool_reference` blocks of a client-side tool search.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ToolContent {
    Text(String),
    Blocks(Vec<ResultBlock>),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ResultBlock {
    Text {
        text: String,
    },
    /// Makes the API expand the deferred tool of that name, in this request and in the later ones.
    ToolReference {
        tool_name: String,
    },
    /// An image a tool read, such as `Read` of a PNG file or of a page of a PDF.
    Image {
        source: ImageSource,
    },
    /// A PDF a tool read whole: the API reads its text and its pages.
    Document {
        source: DocumentSource,
    },
}

impl ResultBlock {
    /// What a client without the block says in its place: the text itself, the name of the
    /// tool, or a line that names the media.
    pub fn text(&self) -> Cow<'_, str> {
        match self {
            Self::Text { text } => Cow::Borrowed(text),
            Self::ToolReference { tool_name } => Cow::Borrowed(tool_name),
            Self::Image { source } => Cow::Owned(format!("[image: {}]", source.media_type())),
            Self::Document { source } => Cow::Owned(format!("[document: {}]", source.media_type())),
        }
    }
}

impl ToolContent {
    /// The text of the content: the string itself, or the text of each block
    /// ([`ResultBlock::text`]), one per line.
    pub fn text(&self) -> String {
        match self {
            Self::Text(text) => text.clone(),
            Self::Blocks(blocks) => blocks
                .iter()
                .map(ResultBlock::text)
                .collect::<Vec<_>>()
                .join("\n"),
        }
    }

    /// The length of [`Self::text`], without building it.
    pub fn text_len(&self) -> usize {
        match self {
            Self::Text(text) => text.len(),
            Self::Blocks(blocks) => {
                let separators = blocks.len().saturating_sub(1);
                blocks.iter().map(|block| block.text().len()).sum::<usize>() + separators
            }
        }
    }

    /// Whether a block carries an image or a document, which a text-only client cannot pass on.
    pub fn has_media(&self) -> bool {
        matches!(self, Self::Blocks(blocks) if blocks.iter().any(|block| matches!(
            block,
            ResultBlock::Image { .. } | ResultBlock::Document { .. }
        )))
    }
}

impl From<String> for ToolContent {
    fn from(text: String) -> Self {
        Self::Text(text)
    }
}

impl From<&str> for ToolContent {
    fn from(text: &str) -> Self {
        Self::Text(text.to_string())
    }
}

impl PartialEq<&str> for ToolContent {
    fn eq(&self, other: &&str) -> bool {
        matches!(self, Self::Text(text) if text == other)
    }
}

/// Tool names and schemas are Claude Code's (ADR 0005).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
    /// Sent with `defer_loading: true`: the API keeps the tool out of the cached prefix until a
    /// `tool_reference` names it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub defer_loading: bool,
}

impl ToolSpec {
    /// A tool the API runs itself. `name` is the one tmrw and the policy use (`WebSearch`);
    /// `definition` is what the request carries, with its `type` and the `name` the API expects.
    /// It lives in `input_schema`, where a client tool always has `"type": "object"`.
    pub fn server(name: &str, definition: Value) -> Self {
        Self {
            name: name.into(),
            description: String::new(),
            input_schema: definition,
            defer_loading: false,
        }
    }

    pub fn is_server(&self) -> bool {
        self.input_schema["type"]
            .as_str()
            .is_some_and(|kind| kind != "object")
    }

    /// The tool as the request carries it.
    pub fn wire(&self) -> Value {
        match self.is_server() {
            true => self.input_schema.clone(),
            false => serde_json::json!(self),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_input_tokens: u64,
    pub cache_creation_input_tokens: u64,
    /// The part of `cache_creation_input_tokens` written with the long TTL, billed more than the
    /// other writes (1.25× the input price): Anthropic's 1 h at 2×, OpenAI's 12 h at 2.5×.
    #[serde(default)]
    pub cache_creation_1h_input_tokens: u64,
    /// Searches the API ran for `web_search` calls, billed 10 USD per 1000.
    #[serde(default)]
    pub web_search_requests: u64,
    /// The part of `output_tokens` the model spent thinking, where the API reports it (OpenAI,
    /// Gemini); Anthropic does not split it from the output.
    #[serde(default)]
    pub reasoning_tokens: u64,
    /// What the compaction at a threshold sampled in the request, from the `compaction` entries
    /// of `usage.iterations`: the top-level `input_tokens` and `output_tokens` leave them out,
    /// and they are billed. They are not part of the context of the request
    /// ([`Usage::context_tokens`]). Billed here at the base input and output prices: the entries
    /// the documentation shows carry no cache split.
    /// <https://platform.claude.com/docs/en/build-with-claude/compaction-threshold#understanding-usage>
    #[serde(default)]
    pub compaction_input_tokens: u64,
    #[serde(default)]
    pub compaction_output_tokens: u64,
}

impl std::ops::Add for Usage {
    type Output = Usage;

    fn add(self, other: Usage) -> Usage {
        Usage {
            input_tokens: self.input_tokens + other.input_tokens,
            output_tokens: self.output_tokens + other.output_tokens,
            cache_read_input_tokens: self.cache_read_input_tokens + other.cache_read_input_tokens,
            cache_creation_input_tokens: self.cache_creation_input_tokens
                + other.cache_creation_input_tokens,
            cache_creation_1h_input_tokens: self.cache_creation_1h_input_tokens
                + other.cache_creation_1h_input_tokens,
            web_search_requests: self.web_search_requests + other.web_search_requests,
            reasoning_tokens: self.reasoning_tokens + other.reasoning_tokens,
            compaction_input_tokens: self.compaction_input_tokens + other.compaction_input_tokens,
            compaction_output_tokens: self.compaction_output_tokens
                + other.compaction_output_tokens,
        }
    }
}

impl Usage {
    /// What the request of this usage held, in tokens: the input, whether it was read from the
    /// cache, written to it or neither. Every adapter counts the three apart.
    pub fn context_tokens(&self) -> u64 {
        self.input_tokens + self.cache_read_input_tokens + self.cache_creation_input_tokens
    }

    /// List-price cost in USD, searches included, or `None` for a model whose prices are unknown.
    /// A price tier on the size of a call (Haiku 5.5 past 100 000 tokens) is not applied: a sum
    /// of calls cannot tell it; [`Usage::call_cost_usd`] does for the usage of one call.
    pub fn cost_usd(&self, model: &str) -> Option<f64> {
        self.priced(model, list_prices(model)?)
    }

    /// [`Usage::cost_usd`] for the usage of a single call, at the tier its input reaches.
    pub fn call_cost_usd(&self, model: &str) -> Option<f64> {
        self.priced(model, call_prices(model, self.context_tokens())?)
    }

    fn priced(&self, model: &str, (input, output, cached): (f64, f64, f64)) -> Option<f64> {
        let (short_write, long_write) = cache_write_prices(model);
        let created_1h = self
            .cache_creation_1h_input_tokens
            .min(self.cache_creation_input_tokens);
        let created_5m = self.cache_creation_input_tokens - created_1h;
        let millions = |tokens: u64| tokens as f64 / 1_000_000.0;
        Some(
            input
                * (millions(self.input_tokens)
                    + cached * millions(self.cache_read_input_tokens)
                    + short_write * millions(created_5m)
                    + long_write * millions(created_1h))
                + input * millions(self.compaction_input_tokens)
                + output * (millions(self.output_tokens) + millions(self.compaction_output_tokens))
                + WEB_SEARCH_USD * self.web_search_requests as f64,
        )
    }
}

/// What a model charges, in USD per million tokens, as `PreModelSwitch` hooks read it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pricing {
    pub input: f64,
    pub output: f64,
    pub cache_read: f64,
    pub cache_write_5m: f64,
    pub cache_write_1h: f64,
}

impl Pricing {
    /// The list prices of `model`, `None` when they are unknown.
    pub fn of(model: &str) -> Option<Self> {
        let (input, output, cached) = list_prices(model)?;
        let (short, long) = cache_write_prices(model);
        Some(Self {
            input,
            output,
            cache_read: input * cached,
            cache_write_5m: input * short,
            cache_write_1h: input * long,
        })
    }

    /// What writing `tokens` to the cache costs, for the long lifetime or the short one.
    pub fn cache_write_usd(&self, tokens: u64, long: bool) -> f64 {
        let price = if long {
            self.cache_write_1h
        } else {
            self.cache_write_5m
        };
        price * tokens as f64 / 1_000_000.0
    }
}

impl Usage {
    /// What the cache saved, in USD, against the same call without a cache: the cached tokens read
    /// at their share of the input price instead of all of it, less the premium of the ones
    /// written. Negative when the writes were not paid back. `None` for a model whose prices are
    /// unknown.
    pub fn cache_saving_usd(&self, model: &str) -> Option<f64> {
        let (input, _, cached) = list_prices(model)?;
        let (short_write, long_write) = cache_write_prices(model);
        let created_1h = self
            .cache_creation_1h_input_tokens
            .min(self.cache_creation_input_tokens);
        let created_5m = self.cache_creation_input_tokens - created_1h;
        let millions = |tokens: u64| tokens as f64 / 1_000_000.0;
        Some(
            input
                * ((1.0 - cached) * millions(self.cache_read_input_tokens)
                    - (short_write - 1.0) * millions(created_5m)
                    - (long_write - 1.0) * millions(created_1h)),
        )
    }

    /// The cost in input tokens at the base price of the model: what `cost_usd` says in the unit
    /// of the cost model of ADR 0018, which compares models whatever they charge. `None` for a
    /// model whose prices are unknown or free.
    pub fn equivalent_input_tokens(&self, model: &str) -> Option<f64> {
        let (input, _, _) = list_prices(model)?;
        (input > 0.0).then(|| self.cost_usd(model).map(|usd| usd / input * 1_000_000.0))?
    }
}

/// USD per `web_search` request, whatever the model.
const WEB_SEARCH_USD: f64 = 0.01;

/// What a token written to the cache costs, as a multiple of the input price, for the short
/// lifetime and for the long one: Anthropic's 5 min and 1 h (1.25 and 2), OpenAI's 30 min and
/// 12 h (1.25 and 2.5).
fn cache_write_prices(model: &str) -> (f64, f64) {
    match route(model) {
        OPENAI => (1.25, 2.5),
        _ => (1.25, 2.0),
    }
}

/// USD per million input and output tokens, and the share of the input price a cached input token
/// costs, from the public price lists.
fn list_prices(model: &str) -> Option<(f64, f64, f64)> {
    call_prices(model, 0)
}

/// [`list_prices`] for a call whose input holds `context_tokens` tokens.
fn call_prices(model: &str, context_tokens: u64) -> Option<(f64, f64, f64)> {
    // A model served through a named endpoint is priced by the model itself: a local endpoint
    // costs nothing, a hosted one passes the list price of the model it serves through.
    let model = match split_endpoint(model) {
        Some((endpoint, _)) if is_local_endpoint(endpoint) => return Some((0.0, 0.0, 0.0)),
        Some((_, name)) => name.rsplit('/').next().unwrap_or(name),
        None => model,
    };
    claude_prices(model, context_tokens)
        .or_else(|| gpt_prices(model))
        .or_else(|| gemini_prices(model, context_tokens))
        .or_else(|| mistral_prices(model))
        .or_else(|| deepseek_prices(model))
}

/// A name with a version is priced by its generation ([`ClaudeModel::list_prices_for`]), its
/// cached reads too. The others (Claude 3 names, `claude-3-5-sonnet-…`, `claude-mythos-preview`)
/// by their line: Opus before 4.5 (`claude-3-opus`) kept the old 15/75 prices, and a Fable or
/// Mythos without a version is priced as the dearest of its generations.
fn claude_prices(model: &str, context_tokens: u64) -> Option<(f64, f64, f64)> {
    if let Some(claude) = ClaudeModel::parse(model)
        && let Some((input, output)) = claude.list_prices_for(context_tokens)
    {
        return Some((input, output, claude.cache_read_ratio()));
    }
    let model = model.to_ascii_lowercase();
    let has = |parts: &[&str]| parts.iter().any(|part| model.contains(part));
    let (input, output) = if has(&["opus-4-1", "opus-4-0", "opus-4-2", "3-opus"]) {
        (15.0, 75.0)
    } else if has(&["opus"]) {
        (5.0, 25.0)
    } else if has(&["sonnet"]) {
        (3.0, 15.0)
    } else if has(&["3-5-haiku", "haiku-3-5"]) {
        (0.8, 4.0)
    } else if has(&["3-haiku"]) {
        (0.25, 1.25)
    } else if has(&["haiku"]) {
        (1.0, 5.0)
    } else if has(&["fable", "mythos"]) {
        (10.0, 50.0)
    } else {
        return None;
    };
    Some((input, output, 0.1))
}

/// Only models whose prices are known: a newer one reports no cost rather than a wrong one.
///
/// The gpt-5.6 and gpt-6 families are the Standard rates for a prompt of 272K tokens or less, from
/// the official price page (developers.openai.com/api/docs/pricing), read on 2026-11-30. A longer
/// prompt is billed more, which the usage sum cannot tell. The page says the promotional price of
/// gpt-5.6-sol runs until 2026-11-30: its figure is the one the page listed that day.
fn gpt_prices(model: &str) -> Option<(f64, f64, f64)> {
    let model = model.to_ascii_lowercase();
    // A dated snapshot costs what its family does: `gpt-5-2025-08-07` ends in `-YYYY-MM-DD`.
    let family = model
        .len()
        .checked_sub(11)
        .filter(|at| model.is_char_boundary(*at))
        .map(|at| model.split_at(at))
        .filter(|(_, date)| {
            date.bytes().enumerate().all(|(at, byte)| match at {
                0 | 5 | 8 => byte == b'-',
                _ => byte.is_ascii_digit(),
            })
        })
        .map_or(model.as_str(), |(family, _)| family);
    Some(match family {
        "gpt-5" | "gpt-5-codex" | "gpt-5.1" | "gpt-5.1-codex" | "gpt-5.1-codex-max" => {
            (1.25, 10.0, 0.1)
        }
        "gpt-5-mini" | "gpt-5.1-codex-mini" => (0.25, 2.0, 0.1),
        "gpt-5-nano" => (0.05, 0.4, 0.1),
        "gpt-5.2" | "gpt-5.2-codex" => (1.75, 14.0, 0.1),
        "gpt-5.6-sol" => (4.0, 20.0, 0.1),
        "gpt-5.6-terra" => (2.0, 12.0, 0.1),
        "gpt-5.6-luna" => (0.2, 1.2, 0.1),
        "gpt-6-astra" => (10.0, 50.0, 0.1),
        "gpt-6-sol" => (2.0, 10.0, 0.1),
        "gpt-6-luna" => (0.1, 0.5, 0.1),
        "gpt-6.1-sol" => (2.0, 10.0, 0.05),
        "gpt-6.1-terra" => (1.0, 5.0, 0.05),
        "gpt-6.2-astra" => (8.0, 40.0, 0.05),
        "gpt-6.2-sol" => (2.0, 10.0, 0.05),
        "gpt-4.1" => (2.0, 8.0, 0.25),
        "gpt-4.1-mini" => (0.4, 1.6, 0.25),
        "gpt-4.1-nano" => (0.1, 0.4, 0.25),
        "gpt-4o" => (2.5, 10.0, 0.5),
        "gpt-4o-mini" => (0.15, 0.6, 0.5),
        "o3" => (2.0, 8.0, 0.25),
        "o3-mini" => (1.1, 4.4, 0.5),
        "o4-mini" => (1.1, 4.4, 0.25),
        _ => return None,
    })
}

/// Gemini list prices; a prompt over 200k tokens of 2.5 Pro, 3 Pro and 3.1 Pro costs more. Thinking tokens are billed as output. Cached
/// input is 10 % of the price (5 % for Gemini 4). Text, image and video prices: audio costs more.
///
/// Source: <https://ai.google.dev/gemini-api/docs/pricing>, seen 2026-11-29. Time-bounded prices
/// carry the one in force that day. Gemini 2.0 Flash and Flash-Lite are not priced: they were shut
/// down on 2026-06-01 (<https://ai.google.dev/gemini-api/docs/deprecations>).
fn gemini_prices(model: &str, context_tokens: u64) -> Option<(f64, f64, f64)> {
    let long = context_tokens > 200_000;
    let model = model.to_ascii_lowercase();
    let model = model.strip_prefix("models/").unwrap_or(&model);
    // A dated or preview suffix (`-preview-09-2025`, `-001`) costs what its family does.
    let family = ["-preview", "-exp", "-001", "-002"]
        .iter()
        .find_map(|marker| model.find(marker).map(|at| &model[..at]))
        .unwrap_or(model);
    Some(match family {
        // From 2026-12-01 the API routes `gemini-2.5-pro` to `gemini-3.8-flash` and
        // `gemini-2.5-flash` to `gemini-3.5-flash-lite`, and bills them at the rates of those
        // models (deprecations page): these two prices end on 2026-11-30.
        "gemini-2.5-pro" if long => (2.5, 15.0, 0.1),
        "gemini-2.5-pro" => (1.25, 10.0, 0.1),
        "gemini-2.5-flash" => (0.30, 2.50, 0.1),
        "gemini-2.5-flash-lite" => (0.10, 0.40, 0.1),
        // `gemini-3-pro-preview` was shut down on 2026-03-09 in favour of 3.1 Pro.
        "gemini-3-pro" | "gemini-3.1-pro" if long => (4.0, 18.0, 0.1),
        "gemini-3-pro" => (2.0, 12.0, 0.1),
        "gemini-3-flash" => (0.50, 3.0, 0.1),
        "gemini-3.1-pro" => (2.0, 12.0, 0.1),
        "gemini-3.1-flash-lite" => (0.25, 1.5, 0.1),
        "gemini-3.5-flash-lite" => (0.30, 2.5, 0.1),
        // 0.75 / 3.75 (cache 0.075) through 2026-12-31; 1.50 / 7.50 (cache 0.15) from 2027-01-01.
        "gemini-3.6-flash" | "gemini-3.8-flash" => (0.75, 3.75, 0.1),
        // Carbon and Argon: 2 / 10 (cache 0.10) through 2026-11-30; 4 / 20 (cache 0.20) from
        // 2026-12-01. Neon and Hydrogen have one price.
        "gemini-4-carbon" | "gemini-4-argon" => (2.0, 10.0, 0.05),
        "gemini-4-neon" => (3.0, 15.0, 0.05),
        "gemini-4-hydrogen" => (1.5, 7.5, 0.05),
        _ => return None,
    })
}

/// Mistral list prices of the pinned model names. A `-latest` alias moves from one model to
/// another, so it is not priced. Cached input is priced only where the page lists it (Large 4).
///
/// Source: <https://docs.mistral.ai/inference/pricing>, seen 2026-11-29; the ids are the ones the
/// page of each model lists (`docs.mistral.ai/models/<model>`): its versioned name and its dated
/// alias. Every id this table priced before is deprecated (Large 2411, Pixtral Large, Medium
/// 2505, Small 2506, the Devstral 2507 pair, NeMo). Mistral Medium 3.5 has no price on that page,
/// so it is left out.
fn mistral_prices(model: &str) -> Option<(f64, f64, f64)> {
    Some(match model.to_ascii_lowercase().as_str() {
        "mistral-large-4-0" => (0.7, 2.1, 0.1),
        "mistral-small-4-0-26-03" | "mistral-small-2603" => (0.15, 0.6, 1.0),
        "ministral-3-14b-25-12" | "ministral-14b-2512" => (0.2, 0.2, 1.0),
        "ministral-3-8b-25-12" | "ministral-8b-2512" => (0.15, 0.15, 1.0),
        "ministral-3-3b-25-12" | "ministral-3b-2512" => (0.1, 0.1, 1.0),
        "codestral-2508" | "codestral-25-08" => (0.3, 0.9, 1.0),
        _ => return None,
    })
}

/// DeepSeek list prices: `deepseek-flash` and `deepseek-v4-pro`, plus the legacy Flash names the
/// page says are still accepted and billed at the Flash price. `deepseek-chat` and
/// `deepseek-reasoner` are no longer listed, so they are not priced.
///
/// The page gives a peak price and a half-price off-peak one (peak: 01:00-04:00 and
/// 06:00-10:00 UTC on weekdays, Chinese public holidays excluded). The **peak** price is encoded:
/// the cost is a list-price estimate and must not fall under what is billed. A cache hit costs
/// 2 % of a miss for Flash, 1/30 for Pro.
///
/// Source: <https://api-docs.deepseek.com/quick_start/pricing>, seen 2026-11-29.
fn deepseek_prices(model: &str) -> Option<(f64, f64, f64)> {
    Some(match model.to_ascii_lowercase().as_str() {
        "deepseek-flash" | "deepseek-v4-flash" | "deepseek-v4-flash-vision-exp" => (0.3, 1.2, 0.02),
        "deepseek-v4-pro" => (1.32, 3.96, 1.0 / 30.0),
        _ => return None,
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    EndTurn,
    ToolUse,
    MaxTokens,
    StopSequence,
    PauseTurn,
    Refusal,
}

/// Deltas are for live display; `MessageDone` carries the assembled assistant message, which is
/// the only thing the core persists.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StreamEvent {
    TextDelta {
        text: String,
    },
    ThinkingDelta {
        text: String,
    },
    /// A block of the message is complete, after its deltas: the blocks come in the order of the
    /// message, and the `MessageDone` that follows holds them all. An adapter that cannot tell
    /// where a block ends never sends it.
    BlockDone {
        block: ContentBlock,
    },
    MessageDone {
        message: Message,
        usage: Usage,
        stop_reason: StopReason,
    },
    /// The provider read the request and begins to answer (`message_start`): what it read from
    /// the cache and wrote to it is in `usage`, and the entries it wrote are in the cache from
    /// now. An adapter that cannot tell never sends it, and its first event says as much.
    Started {
        usage: Usage,
    },
    /// The request moved to the next account of the provider before it was served (ADR 0016).
    /// Comes before anything else of the stream, the error included when every account is out.
    AccountSwitch(AccountSwitch),
    /// The prompt cache missed what it was expected to read, and why. Sent just before the
    /// `MessageDone` it belongs to; an adapter that cannot tell never sends it.
    CacheMiss(CacheMiss),
    /// The API refused the beta `feature` of the request, and the request was sent again without
    /// it: the answer that follows is served, and the session does without the feature from
    /// now on. Comes before anything else of the stream, like [`StreamEvent::AccountSwitch`].
    Declined {
        feature: Feature,
    },
    /// The model of the request was busy or unavailable and a fallback model
    /// (`--fallback-model`) serves the request: the answer, its usage and its cost are that
    /// model's. Comes before anything else of the answer.
    ModelFallback(ModelFallback),
    /// What the response said of the windows of the subscription that served it. Comes before
    /// the answer; an adapter whose responses say nothing never sends it. Boxed: inline, it would
    /// make every event of the stream half as large again.
    Quota(Box<Quota>),
}

/// A request served by a fallback model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelFallback {
    /// The model the request named.
    pub from: String,
    /// The model that serves it.
    pub to: String,
    /// Why the models before it gave way.
    pub reason: String,
}

impl StreamEvent {
    /// Whether the event is part of the answer: by then the provider has read the request, and
    /// the cache holds what it wrote of it.
    pub fn answers(&self) -> bool {
        matches!(
            self,
            Self::Started { .. }
                | Self::TextDelta { .. }
                | Self::ThinkingDelta { .. }
                | Self::BlockDone { .. }
                | Self::MessageDone { .. }
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[error("{kind:?}: {message}")]
pub struct ProviderError {
    pub kind: ErrorKind,
    pub message: String,
}

impl ProviderError {
    const RESET_MARKER: &'static str = "resets at ";

    /// The error with the Unix second at which the quota window opens again.
    pub fn with_reset_at(mut self, reset: u64) -> Self {
        self.message = format!("{} ({}{reset})", self.message, Self::RESET_MARKER);
        self
    }

    /// The Unix second a quota error says its window opens again, if it does.
    pub fn reset_at(&self) -> Option<u64> {
        let (_, tail) = self.message.rsplit_once(Self::RESET_MARKER)?;
        tail.trim_end_matches(')').parse().ok()
    }
}

/// `UnauthorizedClient` is the subscription block that triggers the API-key fallback (ADR 0004).
/// `QuotaExhausted` is a subscription window (5 h or 7 d) that rejected the request, with no
/// account left to move to; `RateLimited` is any other 429, which is transient.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    Auth,
    UnauthorizedClient,
    RateLimited,
    QuotaExhausted,
    Overloaded,
    InvalidRequest,
    Network,
    Server,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(media_type: &str, data: &str) -> ImageSource {
        ImageSource::Base64 {
            media_type: media_type.into(),
            data: data.into(),
        }
    }

    #[test]
    fn an_image_is_checked_for_its_type_its_base64_and_its_size() {
        assert_eq!(ImageSource::base64("image/webp", b"bytes").check(), Ok(()));

        let svg = ImageSource::base64("image/svg+xml", b"bytes")
            .check()
            .unwrap_err();
        assert!(
            svg.contains("unsupported image type 'image/svg+xml'"),
            "{svg}"
        );
        let garbled = image("image/png", "not base64!").check().unwrap_err();
        assert!(garbled.contains("not valid base64"), "{garbled}");
        assert_eq!(
            image("image/png", "").check(),
            Err("the image is empty".to_owned())
        );

        let limit = vec![1; ImageSource::MAX_BYTES];
        assert_eq!(ImageSource::base64("image/png", &limit).check(), Ok(()));
        let over = vec![1; ImageSource::MAX_BYTES + 1];
        let message = ImageSource::base64("image/png", &over).check().unwrap_err();
        assert!(message.contains("over the 5 MB limit"), "{message}");
    }

    #[test]
    fn an_image_is_written_as_the_anthropic_source_it_is_read_from() {
        let block = ContentBlock::Image {
            source: ImageSource::base64("image/png", b"abc"),
        };
        let json = serde_json::to_value(&block).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "type": "image",
                "source": { "type": "base64", "media_type": "image/png", "data": "YWJj" },
            })
        );
        assert_eq!(serde_json::from_value::<ContentBlock>(json).unwrap(), block);
    }

    #[test]
    fn cost_follows_list_prices_and_the_cache_write_ttl() {
        let usage = Usage {
            input_tokens: 1_000_000,
            output_tokens: 1_000_000,
            cache_read_input_tokens: 1_000_000,
            cache_creation_input_tokens: 2_000_000,
            cache_creation_1h_input_tokens: 1_000_000,
            web_search_requests: 0,
            ..Usage::default()
        };
        // Input-priced tokens: 1 + 0.1 (read) + 1.25 (5 min write) + 2 (1 h write) = 4.35.
        let expect = |model: &str, input: f64, output: f64| {
            let cost = usage.cost_usd(model).unwrap();
            assert!(
                (cost - (input * 4.35 + output)).abs() < 1e-9,
                "{model}: {cost}"
            );
        };
        expect("claude-haiku-4-5", 1.0, 5.0);
        expect("claude-sonnet-4-5", 3.0, 15.0);
        expect("claude-opus-4-5", 5.0, 25.0);
        expect("claude-opus-4-1-20250805", 15.0, 75.0);
        expect("claude-opus-4-20250514", 15.0, 75.0);
        assert_eq!(usage.cost_usd("some-local-model"), None);
    }

    #[test]
    fn a_claude_generation_has_its_own_prices_and_reads_its_cache_at_its_own_share() {
        let usage = Usage {
            input_tokens: 1_000_000,
            output_tokens: 1_000_000,
            cache_read_input_tokens: 1_000_000,
            cache_creation_input_tokens: 2_000_000,
            cache_creation_1h_input_tokens: 1_000_000,
            ..Usage::default()
        };
        // Input-priced tokens: 1 + read + 1.25 (5 min write) + 2 (1 h write).
        for (model, input, output, read) in [
            ("claude-sonnet-5-5", 2.0, 10.0, 0.05),
            ("claude-sonnet-5", 2.0, 10.0, 0.1),
            ("claude-sonnet-4-6", 3.0, 15.0, 0.1),
            ("claude-opus-5-5", 4.0, 20.0, 0.05),
            ("claude-opus-5", 5.0, 25.0, 0.1),
            ("claude-fable-5-2", 8.0, 40.0, 0.025),
            ("claude-mythos-5-1", 10.0, 50.0, 0.025),
            ("claude-haiku-5-5", 0.1, 0.5, 0.1),
        ] {
            let cost = usage.cost_usd(model).unwrap();
            let expected = input * (1.0 + read + 1.25 + 2.0) + output;
            assert!(
                (cost - expected).abs() < 1e-9,
                "{model}: {cost} != {expected}"
            );
        }
        // A Vertex snapshot is priced as its generation, a name without a version as its line.
        for (model, input, output, read) in [
            ("claude-opus-4-5@20251101", 5.0, 25.0, 0.1),
            ("claude-opus-5-5@20261101", 4.0, 20.0, 0.05),
            ("claude-mythos-preview", 10.0, 50.0, 0.1),
            ("claude-fable", 10.0, 50.0, 0.1),
        ] {
            let cost = usage.cost_usd(model).unwrap();
            let expected = input * (1.0 + read + 1.25 + 2.0) + output;
            assert!(
                (cost - expected).abs() < 1e-9,
                "{model}: {cost} != {expected}"
            );
        }
        // Sonnet 5.5 at $2 in, $10 out, $0.10 read, $2.50 and $4 written: what Claude Code
        // reported for a run of the bench.
        let run = Usage {
            input_tokens: 12,
            output_tokens: 1_559,
            cache_read_input_tokens: 161_067,
            cache_creation_input_tokens: 19_999,
            cache_creation_1h_input_tokens: 19_999,
            ..Usage::default()
        };
        let cost = run.cost_usd("claude-sonnet-5-5").unwrap();
        assert!((cost - 0.111_716_7).abs() < 1e-9, "{cost}");
    }

    #[test]
    fn a_haiku_call_past_its_tier_costs_the_higher_rate_which_a_sum_does_not_guess() {
        let call = |input_tokens| Usage {
            input_tokens,
            output_tokens: 1_000_000,
            ..Usage::default()
        };
        let small = call(100_000);
        let large = call(200_000);
        assert!((small.call_cost_usd("claude-haiku-5-5").unwrap() - (0.01 + 0.5)).abs() < 1e-9);
        assert!((large.call_cost_usd("claude-haiku-5-5").unwrap() - (0.1 + 2.5)).abs() < 1e-9);
        assert!((large.cost_usd("claude-haiku-5-5").unwrap() - (0.02 + 0.5)).abs() < 1e-9);
        assert_eq!(
            large.call_cost_usd("claude-sonnet-5-5"),
            large.cost_usd("claude-sonnet-5-5"),
            "no tier"
        );
    }

    #[test]
    fn an_openai_write_for_12_hours_costs_two_and_a_half_times_the_input() {
        let usage = Usage {
            input_tokens: 1_000_000,
            cache_read_input_tokens: 1_000_000,
            cache_creation_input_tokens: 2_000_000,
            cache_creation_1h_input_tokens: 1_000_000,
            ..Usage::default()
        };
        // gpt-4.1 reads at 0.25 of the input price; the writes are 1.25 (30 min) and 2.5 (12 h).
        let cost = usage.cost_usd("gpt-4.1").unwrap();
        assert!(
            (cost - 2.0 * (1.0 + 0.25 + 1.25 + 2.5)).abs() < 1e-9,
            "{cost}"
        );
        let saved = usage.cache_saving_usd("gpt-4.1").unwrap();
        assert!((saved - 2.0 * (0.75 - 0.25 - 1.5)).abs() < 1e-9, "{saved}");
    }

    #[test]
    fn the_cache_saves_what_it_reads_less_what_its_writes_cost_over_the_base_price() {
        let usage = Usage {
            input_tokens: 100_000,
            cache_read_input_tokens: 1_000_000,
            cache_creation_input_tokens: 400_000,
            cache_creation_1h_input_tokens: 200_000,
            ..Usage::default()
        };
        // In input-priced tokens: 0.9 saved on the reads, 0.25 × 0.2 and 1 × 0.2 paid on the writes.
        let saved = usage.cache_saving_usd("claude-sonnet-4-5").unwrap();
        assert!((saved - 3.0 * (0.9 - 0.05 - 0.2)).abs() < 1e-9, "{saved}");

        let cold = Usage {
            cache_creation_input_tokens: 1_000_000,
            ..Usage::default()
        };
        assert!(cold.cache_saving_usd("claude-sonnet-4-5").unwrap() < 0.0);
        assert_eq!(usage.cache_saving_usd("some-local-model"), None);

        let sonnet = Usage {
            input_tokens: 1_000_000,
            ..Usage::default()
        };
        assert_eq!(
            sonnet.equivalent_input_tokens("claude-sonnet-4-5"),
            Some(1_000_000.0)
        );
        assert_eq!(sonnet.equivalent_input_tokens("some-local-model"), None);
    }

    #[test]
    fn gpt_cost_prices_cached_input_apart_and_ignores_the_snapshot_date() {
        // Usage as the OpenAI adapter reports it: cached tokens are not in `input_tokens`.
        let usage = Usage {
            input_tokens: 1_000_000,
            output_tokens: 1_000_000,
            cache_read_input_tokens: 1_000_000,
            ..Usage::default()
        };
        let expect = |model: &str, cost: f64| {
            let got = usage.cost_usd(model).unwrap();
            assert!((got - cost).abs() < 1e-9, "{model}: {got}");
        };
        expect("gpt-5", 1.25 * 1.1 + 10.0);
        expect("gpt-5-2025-08-07", 1.25 * 1.1 + 10.0);
        expect("gpt-5.2-codex", 1.75 * 1.1 + 14.0);
        expect("gpt-4.1", 2.0 * 1.25 + 8.0);
        // The gpt-5.6 and gpt-6 families, Standard, short context (price page of 2026-11-30).
        expect("gpt-5.6-terra", 2.0 * 1.1 + 12.0);
        expect("gpt-6-luna", 0.1 * 1.1 + 0.5);
        expect("gpt-6-astra", 10.0 * 1.1 + 50.0);
        expect("gpt-6.1-terra", 1.0 * 1.05 + 5.0);
        expect("gpt-6.2-sol", 2.0 * 1.05 + 10.0);
        expect("gpt-6.2-astra-2026-11-01", 8.0 * 1.05 + 40.0);
        // A model whose price is not known reports none rather than a wrong one.
        assert_eq!(usage.cost_usd("gpt-6.3-sol"), None);
        assert_eq!(usage.cost_usd("gpt-6.2-astra-law"), None);
    }

    #[test]
    fn gemini_mistral_and_deepseek_costs_follow_their_price_lists() {
        // Gemini counts cached tokens apart too: `input_tokens` excludes them.
        let usage = Usage {
            input_tokens: 1_000_000,
            output_tokens: 1_000_000,
            cache_read_input_tokens: 1_000_000,
            ..Usage::default()
        };
        let expect = |model: &str, input: f64, output: f64, cached: f64| {
            let got = usage.cost_usd(model).unwrap();
            let want = input * (1.0 + cached) + output;
            assert!((got - want).abs() < 1e-9, "{model}: {got} != {want}");
        };
        expect("gemini-2.5-pro", 1.25, 10.0, 0.1);
        expect("gemini-2.5-flash", 0.30, 2.50, 0.1);
        expect("gemini-2.5-flash-lite-preview-09-2025", 0.10, 0.40, 0.1);
        expect("models/gemini-3-pro-preview", 2.0, 12.0, 0.1);
        expect("gemini-3.1-pro-preview", 2.0, 12.0, 0.1);
        expect("gemini-3.1-flash-lite", 0.25, 1.5, 0.1);
        expect("gemini-3.5-flash-lite", 0.30, 2.5, 0.1);
        expect("gemini-3.6-flash", 0.75, 3.75, 0.1);
        expect("gemini-3.8-flash", 0.75, 3.75, 0.1);
        expect("gemini-4-carbon", 2.0, 10.0, 0.05);
        expect("gemini-4-argon", 2.0, 10.0, 0.05);
        expect("gemini-4-neon", 3.0, 15.0, 0.05);
        expect("gemini-4-hydrogen", 1.5, 7.5, 0.05);
        expect("mistral-large-4-0", 0.7, 2.1, 0.1);
        expect("mistral/mistral-small-2603", 0.15, 0.6, 1.0);
        expect("ministral-3-14b-25-12", 0.2, 0.2, 1.0);
        expect("ministral-8b-2512", 0.15, 0.15, 1.0);
        expect("ministral-3b-2512", 0.1, 0.1, 1.0);
        expect("codestral-2508", 0.3, 0.9, 1.0);
        expect("deepseek-flash", 0.3, 1.2, 0.02);
        expect("deepseek-v4-flash", 0.3, 1.2, 0.02);
        expect("deepseek-v4-pro", 1.32, 3.96, 1.0 / 30.0);
        // An endpoint prefix is not part of the model: OpenRouter passes the list price through.
        expect("openrouter/google/gemini-2.5-flash", 0.30, 2.50, 0.1);
        expect("deepseek/deepseek-v4-pro", 1.32, 3.96, 1.0 / 30.0);
        // Aliases that move, unknown models and hosted endpoints with unknown models: no cost.
        assert_eq!(usage.cost_usd("mistral-large-latest"), None);
        // Retired or unlisted ids: the shut-down Gemini 2.0, the deprecated Mistral 2024-2025
        // ids, and the DeepSeek names that left the price list.
        for retired in [
            "gemini-2.0-flash",
            "gemini-2.0-flash-lite",
            "mistral-large-2411",
            "mistral-medium-2505",
            "open-mistral-nemo",
            "deepseek-chat",
            "deepseek-reasoner",
        ] {
            assert_eq!(usage.cost_usd(retired), None, "{retired}");
        }
        assert_eq!(usage.cost_usd("gemini-9-ultra"), None);
        assert_eq!(usage.cost_usd("openrouter/acme/mystery-1"), None);
    }

    #[test]
    fn a_local_endpoint_costs_nothing_whatever_the_model() {
        let usage = Usage {
            input_tokens: 5_000_000,
            output_tokens: 5_000_000,
            ..Usage::default()
        };
        assert_eq!(usage.cost_usd("ollama/qwen2.5-coder:7b"), Some(0.0));
        assert_eq!(usage.cost_usd("lmstudio/anything"), Some(0.0));
    }

    #[test]
    fn a_model_is_routed_to_the_adapter_whose_api_names_it() {
        for (model, provider) in [
            ("claude-haiku-4-5", ANTHROPIC),
            ("some-unknown-model", ANTHROPIC),
            ("gpt-5", OPENAI),
            ("o3", OPENAI),
            ("codex-mini-latest", OPENAI),
            ("gemini-2.5-flash", GEMINI),
            ("models/gemini-2.5-pro", GEMINI),
            ("ollama/qwen2.5-coder:7b", COMPAT),
            ("openrouter/openai/gpt-5", COMPAT),
            ("my-box_2/llama", COMPAT),
        ] {
            assert_eq!(route(model), provider, "{model}");
        }
    }

    #[test]
    fn an_endpoint_prefix_is_the_name_before_the_first_slash() {
        assert_eq!(split_endpoint("ollama/qwen3"), Some(("ollama", "qwen3")));
        assert_eq!(
            split_endpoint("openrouter/openai/gpt-5"),
            Some(("openrouter", "openai/gpt-5"))
        );
        assert_eq!(
            split_endpoint("ollama/hf.co/user/model:Q4"),
            Some(("ollama", "hf.co/user/model:Q4"))
        );
        for not_an_endpoint in [
            "gpt-5",
            "models/gemini-2.5-pro",
            "Org/Model",
            "ollama/",
            "/x",
        ] {
            assert_eq!(split_endpoint(not_an_endpoint), None, "{not_an_endpoint}");
        }
    }

    #[test]
    fn a_search_costs_a_cent_on_top_of_the_tokens() {
        let usage = Usage {
            web_search_requests: 3,
            ..Usage::default()
        };
        assert!((usage.cost_usd("claude-haiku-4-5").unwrap() - 0.03).abs() < 1e-12);
    }

    #[test]
    fn a_server_tool_goes_to_the_wire_as_its_definition() {
        let search = ToolSpec::server(
            "WebSearch",
            serde_json::json!({ "type": "web_search_20250305", "name": "web_search" }),
        );
        let client = ToolSpec {
            name: "Read".into(),
            description: "d".into(),
            input_schema: serde_json::json!({ "type": "object" }),
            defer_loading: false,
        };
        assert!(search.is_server() && !client.is_server());
        assert_eq!(search.wire()["name"], "web_search");
        assert_eq!(client.wire()["name"], "Read");
    }
}
