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
        content: String,
        #[serde(default)]
        is_error: bool,
    },
}

/// Tool names and schemas are Claude Code's (ADR 0005).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_input_tokens: u64,
    pub cache_creation_input_tokens: u64,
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
