//! Sessions, agent loop, orchestration, autonomy, Router and effort.
//! The only interface is `Command` in and `Event` out (ADR 0002, 0008, 0014).

mod agent;
mod ansi;
mod subagent;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tmrw_provider::{ErrorKind, Message, StopReason, ToolContent, Usage};

pub use agent::{AgentConfig, spawn};
pub use subagent::{Child, SubagentHost, Subagents};

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SessionId(pub String);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Command {
    /// Creates the session with a history loaded from the journal, before its first `Prompt`.
    /// Ignored when the session already exists.
    Resume {
        session_id: SessionId,
        history: Vec<Message>,
    },
    Prompt {
        session_id: SessionId,
        text: String,
    },
    Interrupt {
        session_id: SessionId,
    },
}

/// A turn runs tools until the model stops asking for them; `TurnEnd` closes it with the usage
/// summed over every provider call of the turn.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    TextDelta {
        session_id: SessionId,
        text: String,
    },
    ThinkingDelta {
        session_id: SessionId,
        text: String,
    },
    ToolCall {
        session_id: SessionId,
        id: String,
        name: String,
        input: Value,
    },
    ToolResult {
        session_id: SessionId,
        id: String,
        content: ToolContent,
        is_error: bool,
    },
    TurnEnd {
        session_id: SessionId,
        stop_reason: StopReason,
        usage: Usage,
    },
    /// A subagent launched with `run_in_background` ended. Its report reaches the model as a user
    /// message; the host uses this event to tell it apart from the answer to the prompt.
    BackgroundResult {
        session_id: SessionId,
        id: String,
        content: ToolContent,
        is_error: bool,
    },
    /// Closes a turn cut short by `Command::Interrupt`; no `TurnEnd` follows.
    Interrupted {
        session_id: SessionId,
    },
    Error {
        session_id: SessionId,
        kind: ErrorKind,
        message: String,
    },
}
