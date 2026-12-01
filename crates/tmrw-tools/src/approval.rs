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
    /// The subagent that makes the call; `None` for the main conversation.
    pub agent: Option<String>,
    /// What the question is about, which decides what it shows and the answers it takes.
    pub topic: Topic,
}

impl Question {
    /// Whether `answer` answers this question: a refusal or a plain yes answer any question, a
    /// mode to work in only a plan to approve. A host replaces any other answer with a refusal,
    /// so that no client changes what the question does not offer.
    pub fn accepts(&self, answer: &Answer) -> bool {
        match answer {
            Answer::Allow | Answer::Deny { .. } => true,
            Answer::AllowIn { .. } => matches!(self.topic, Topic::ExitPlan { .. }),
        }
    }
}

/// What a question is about: a call to let run, or a step of plan mode, which has Claude Code's
/// own choices. Each kind of question is a variant with what it shows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Topic {
    /// Run the call or not.
    Call {
        /// The input of the call in a line: the command, the path, the URL.
        summary: String,
        /// Why the policy does not allow the call by itself.
        reason: String,
        /// The allow rule that would let the same calls run without asking again.
        rule: Option<String>,
    },
    /// `EnterPlanMode`: plan before coding, or start now.
    EnterPlan,
    /// `ExitPlanMode`: the plan the model wrote, to approve with edits accepted or approved one by
    /// one, or to keep planning with what to change.
    ExitPlan {
        /// The plan; `None` when none was written.
        plan: Option<String>,
        /// Where the plan is kept.
        file: Option<String>,
    },
}

/// The mode an approved plan goes on in: Claude Code's two choices, and nothing else.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ApprovedMode {
    /// The edits are accepted (`acceptEdits`).
    AcceptEdits,
    /// Each edit is approved (`default`).
    Default,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Answer {
    Allow,
    /// Approve the plan, and work in `mode` from then on. Only [`Topic::ExitPlan`] takes it.
    AllowIn {
        mode: ApprovedMode,
    },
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

#[cfg(test)]
mod tests {
    use super::*;

    fn question(topic: Topic) -> Question {
        Question {
            tool: "t".into(),
            agent: None,
            topic,
        }
    }

    #[test]
    fn only_a_plan_takes_a_mode_to_work_in() {
        let mode = Answer::AllowIn {
            mode: ApprovedMode::AcceptEdits,
        };
        let call = question(Topic::Call {
            summary: "ls".into(),
            reason: "r".into(),
            rule: None,
        });
        let plan = question(Topic::ExitPlan {
            plan: None,
            file: None,
        });
        for asked in [&call, &question(Topic::EnterPlan), &plan] {
            assert!(asked.accepts(&Answer::Allow));
            assert!(asked.accepts(&Answer::Deny { instruction: None }));
        }
        assert!(!call.accepts(&mode));
        assert!(!question(Topic::EnterPlan).accepts(&mode));
        assert!(plan.accepts(&mode));
    }

    #[test]
    fn a_mode_is_one_of_claude_codes_two_names_and_nothing_else() {
        let wire = |mode| serde_json::to_value(Answer::AllowIn { mode }).unwrap();
        assert_eq!(wire(ApprovedMode::AcceptEdits)["mode"], "acceptEdits");
        assert_eq!(wire(ApprovedMode::Default)["mode"], "default");
        for other in ["plan", "bypassPermissions", "dontAsk", "auto", "manual"] {
            let answer = serde_json::json!({ "type": "allow_in", "mode": other });
            assert!(serde_json::from_value::<Answer>(answer).is_err(), "{other}");
        }
    }
}
