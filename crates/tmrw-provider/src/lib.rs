//! Native Anthropic Messages, OAuth, OpenAI-compatible client (ADR 0004).
//!
//! This module fixes the contract shared by every provider and by `tmrw-core`: the request, the
//! content blocks of the conversation, the streamed events and the typed errors.

mod anthropic;
mod auth;
mod secret;
mod sse;

pub use anthropic::{AnthropicConfig, AnthropicProvider};
pub use auth::{
    AuthStore, OAuthEndpoints, OAuthTokens, StoredCredential, claude_credentials_path,
    fork_auth_path, login, login_api_key, login_with,
};
pub use secret::Secret;

use futures::stream::BoxStream;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// A provider streams one model turn per call. The core reloads history and calls again for the
/// next turn; a provider never runs tools itself.
pub trait Provider: Send + Sync {
    fn stream(&self, request: Request) -> BoxStream<'static, Result<StreamEvent, ProviderError>>;
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Request {
    pub model: String,
    pub system: String,
    pub messages: Vec<Message>,
    pub tools: Vec<ToolSpec>,
    pub max_tokens: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    User,
    Assistant,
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
}

impl ToolContent {
    /// The text of the content: the string itself, or the text blocks and the `tool_reference`
    /// names, one per line.
    pub fn text(&self) -> String {
        match self {
            Self::Text(text) => text.clone(),
            Self::Blocks(blocks) => blocks
                .iter()
                .map(|block| match block {
                    ResultBlock::Text { text } => text.as_str(),
                    ResultBlock::ToolReference { tool_name } => tool_name.as_str(),
                })
                .collect::<Vec<_>>()
                .join("\n"),
        }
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

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_input_tokens: u64,
    pub cache_creation_input_tokens: u64,
    /// The part of `cache_creation_input_tokens` written with the 1 h TTL, billed 2× the input
    /// price instead of 1.25×.
    #[serde(default)]
    pub cache_creation_1h_input_tokens: u64,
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
        }
    }
}

impl Usage {
    /// List-price cost in USD, or `None` for a model whose prices are unknown.
    pub fn cost_usd(&self, model: &str) -> Option<f64> {
        let (input, output) = list_prices(model)?;
        let created_1h = self
            .cache_creation_1h_input_tokens
            .min(self.cache_creation_input_tokens);
        let created_5m = self.cache_creation_input_tokens - created_1h;
        let millions = |tokens: u64| tokens as f64 / 1_000_000.0;
        Some(
            input
                * (millions(self.input_tokens)
                    + 0.1 * millions(self.cache_read_input_tokens)
                    + 1.25 * millions(created_5m)
                    + 2.0 * millions(created_1h))
                + output * millions(self.output_tokens),
        )
    }
}

/// USD per million input and output tokens, from Anthropic's public price list. Opus before 4.5
/// (`claude-opus-4-20250514`, `-4-1`, Claude 3) kept the old 15/75 prices.
fn list_prices(model: &str) -> Option<(f64, f64)> {
    let model = model.to_ascii_lowercase();
    let has = |parts: &[&str]| parts.iter().any(|part| model.contains(part));
    if has(&["opus-4-1", "opus-4-0", "opus-4-2", "3-opus"]) {
        return Some((15.0, 75.0));
    }
    if has(&["opus"]) {
        return Some((5.0, 25.0));
    }
    if has(&["sonnet"]) {
        return Some((3.0, 15.0));
    }
    if has(&["3-5-haiku", "haiku-3-5"]) {
        return Some((0.8, 4.0));
    }
    if has(&["3-haiku"]) {
        return Some((0.25, 1.25));
    }
    has(&["haiku"]).then_some((1.0, 5.0))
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
    MessageDone {
        message: Message,
        usage: Usage,
        stop_reason: StopReason,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[error("{kind:?}: {message}")]
pub struct ProviderError {
    pub kind: ErrorKind,
    pub message: String,
}

/// `UnauthorizedClient` is the subscription block that triggers the API-key fallback (ADR 0004).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    Auth,
    UnauthorizedClient,
    RateLimited,
    Overloaded,
    InvalidRequest,
    Network,
    Server,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cost_follows_list_prices_and_the_cache_write_ttl() {
        let usage = Usage {
            input_tokens: 1_000_000,
            output_tokens: 1_000_000,
            cache_read_input_tokens: 1_000_000,
            cache_creation_input_tokens: 2_000_000,
            cache_creation_1h_input_tokens: 1_000_000,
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
        assert_eq!(usage.cost_usd("gpt-5"), None);
    }
}
