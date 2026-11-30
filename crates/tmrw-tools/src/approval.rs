//! Asking a person before a call runs.
//!
//! A tool that must ask (the permission guard of the host) calls [`ask_user`]. The session that runs
//! the call has set an [`Approver`] around it: `tmrw-core` routes the question to the client and
//! waits for the answer. Without one, nobody can be asked.

use std::sync::Arc;

use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};

tokio::task_local! {
    /// Who answers the questions of the call that runs. `tmrw-core` sets it around every tool call.
    pub static APPROVER: Arc<dyn Approver>;
}

/// What a person is asked about a call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Question {
    pub tool: String,
    /// The input of the call in a line: the command, the path, the URL.
    pub summary: String,
    /// Why the policy does not allow the call by itself.
    pub reason: String,
    /// The allow rule that would let the same calls run without asking again.
    pub rule: Option<String>,
    /// The subagent that makes the call; `None` for the main conversation.
    pub agent: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Answer {
    Allow,
    /// `instruction` is what the person says to do instead; the model reads it.
    Deny {
        instruction: Option<String>,
    },
}

pub trait Approver: Send + Sync {
    /// Resolves with the answer of the person. A question nobody can answer any more is a
    /// refusal.
    fn ask(&self, question: Question) -> BoxFuture<'static, Answer>;
}

/// Asks the approver of the running call. `None` when the call has none: nobody can be asked.
pub async fn ask_user(question: Question) -> Option<Answer> {
    let approver = APPROVER.try_with(Arc::clone).ok()?;
    Some(approver.ask(question).await)
}

/// The approver of the running call, for a session it starts: a subagent asks through it.
pub fn current_approver() -> Option<Arc<dyn Approver>> {
    APPROVER.try_with(Arc::clone).ok()
}

/// Passes the questions of a subagent to the approver of the session that launched it, with the
/// name of the agent. The outermost agent keeps its name.
pub struct OnBehalfOf {
    parent: Arc<dyn Approver>,
    agent: String,
}

impl OnBehalfOf {
    pub fn new(parent: Arc<dyn Approver>, agent: impl Into<String>) -> Self {
        Self {
            parent,
            agent: agent.into(),
        }
    }
}

impl Approver for OnBehalfOf {
    fn ask(&self, mut question: Question) -> BoxFuture<'static, Answer> {
        question.agent.get_or_insert_with(|| self.agent.clone());
        self.parent.ask(question)
    }
}
