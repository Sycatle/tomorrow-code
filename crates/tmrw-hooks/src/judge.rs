//! What evaluates `prompt` and `agent` hooks: a model of the host's, asked once or given tools to
//! look around (`Read`, `Grep`, `Glob`).

use futures::future::BoxFuture;

/// One evaluation a model hook asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Judgement {
    /// What the model is told about its task and the answer it gives.
    pub system: String,
    /// The hook's prompt, its `$ARGUMENTS` replaced by the event.
    pub prompt: String,
    /// The hook's `model`; `None` for the host's default.
    pub model: Option<String>,
    /// An `agent` hook: the model may read and search the project before it answers.
    pub investigate: bool,
    /// A `jev` hook: Jev, the fork's structured classifier, answers when it can; the host's
    /// model otherwise.
    pub jev: bool,
    /// The session the event belongs to: an `agent` hook runs as its subagent.
    pub session: String,
    /// The conversation so far, which a `Stop` or `SubagentStop` hook judges.
    pub transcript: Option<String>,
    /// The `.jsonl` of that conversation, which an `agent` hook reads; empty when none was
    /// written.
    pub transcript_path: String,
}

/// Implemented by the host, which holds the provider and the subagents.
pub trait Judge: Send + Sync {
    /// The text the model answered, or why it could not.
    fn judge(&self, judgement: Judgement) -> BoxFuture<'static, Result<String, String>>;
}
