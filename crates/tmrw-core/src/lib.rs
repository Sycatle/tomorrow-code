//! Sessions, agent loop, orchestration, autonomy, Router and effort.
//! The only interface is `Command` in and `Event` out, one pair of channels per session
//! (ADR 0002, 0008, 0014).

mod agent;
mod ansi;
mod history;
mod subagent;

use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tmrw_provider::{
    AccountSwitch, ErrorKind, Message, SharedMessage, StopReason, ToolContent, Usage,
};

pub use agent::{AgentConfig, Core, MAX_TURNS, ToolFactory};
pub use history::{HistoryError, INTERRUPTED, JournaledMessage, ResumedHistory};
pub use subagent::{Child, SubagentHost, Subagents};

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SessionId(pub String);

/// What a session is told. The session is the one of the channel: [`Core::open`] gives each its own.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Command {
    Prompt { text: String },
    Interrupt,
}

/// Where the core writes each message the moment it exists (ADR 0003): the prompt and the tool
/// results before the model call they belong to, an assistant message before any of its tools
/// starts. A process killed at any point then leaves a journal holding everything the model was
/// shown or said. A write that fails is the implementation's to report: the futures only resolve.
pub trait Journal: Send + Sync {
    /// Resolves once the message is committed. The journal writes its bytes as they are.
    fn append(&self, session: &SessionId, message: &SharedMessage) -> BoxFuture<'static, ()>;
    /// Records the session of a subagent under the session that launched it.
    fn open_child(&self, session: &SessionId, parent: &SessionId) -> BoxFuture<'static, ()>;
    fn account_switch(&self, session: &SessionId, switch: &AccountSwitch)
    -> BoxFuture<'static, ()>;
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
    /// A complete message of the model, before the `ToolCall`s of its `tool_use` blocks.
    AssistantMessage {
        session_id: SessionId,
        message: Message,
        usage: Usage,
        stop_reason: StopReason,
        /// From the request to the end of the stream.
        api_ms: u64,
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
        /// A permission rule refused the call: an error that is the policy's, not the tool's.
        /// Only an `is_error` result is denied.
        denied: bool,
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
    /// The request moved to another account of the provider; the journal has it too.
    AccountSwitch {
        session_id: SessionId,
        switch: AccountSwitch,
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
