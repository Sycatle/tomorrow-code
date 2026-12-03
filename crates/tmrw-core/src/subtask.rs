//! `/subtask <task>`: a fork of the conversation works on `task` in the background, and its
//! report comes back to the conversation, as in Claude Code 2.1.330.

use std::sync::Weak;

use tmrw_tools::{APPROVER, CALLER, Caller};

use crate::Event;
use crate::agent::Session;
use crate::fork::ForkBase;

/// Claude Code's refusal before the first message.
const TOO_EARLY: &str = "Can't start a subtask yet. Send a message first.";
/// Claude Code's error when no agent can run the fork.
const NO_AGENT: &str = "No agent available for forked execution";

impl Session {
    /// Sends `task` off to a fork of this conversation as it is now: the system prompt, the
    /// tools and the history the model last read, so that the fork reads them from the cache.
    pub(crate) async fn subtask(&self, task: String) -> Event {
        let started = self.send_off(task).await;
        let is_error = started.is_err();
        Event::Subtask {
            session_id: self.id.clone(),
            message: started.unwrap_or_else(|error| error),
            is_error,
        }
    }

    async fn send_off(&self, task: String) -> Result<String, String> {
        if self.history.is_empty() {
            return Err(TOO_EARLY.into());
        }
        let Some(forker) = self.forker.as_ref().and_then(Weak::upgrade) else {
            return Err(NO_AGENT.into());
        };
        let caller = Caller {
            session: self.caller.0.clone(),
            model: self.caller.1.clone(),
            depth: self.depth,
            call: "subtask".into(),
            prompt_id: self.hooks.prompt_id().cloned(),
            effort: self.effort.in_force(),
            agent_type: self.hooks.agent_type().map(Into::into),
        };
        let run = CALLER.scope(caller, ForkBase::of(self).around(forker.subtask(task)));
        match &self.approver {
            Some(approver) => APPROVER.scope(approver.clone(), run).await,
            None => run.await,
        }
    }
}
