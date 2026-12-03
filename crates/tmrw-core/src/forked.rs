//! A skill of `context: fork` the person typed ([`crate::Command::Fork`]): its agent runs as a
//! call of `Task` would, and the conversation keeps the report, as in Claude Code 2.1.330.

use std::sync::Weak;

use tmrw_provider::{ContentBlock, Message, Role};
use tmrw_tools::{APPROVER, CALLER, Caller, ForkedSkill};

use crate::Event;
use crate::agent::{Closed, Session};

/// Claude Code's error when no agent can run the skill.
const NO_AGENT: &str = "No agent available for forked execution";

impl Session {
    /// Runs `skill` in its agent, after its prompt was recorded. The agent asks the person
    /// through this session; its calls count as those of a subagent. The report follows the
    /// prompt in the conversation as the output of a local command, which the model reads with
    /// the next prompt.
    pub(crate) async fn run_forked(&mut self, skill: ForkedSkill) -> Result<Event, Closed> {
        self.emit(Event::TurnStarted {
            session_id: self.id.clone(),
            at: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |since| since.as_secs()),
        })
        .await?;
        let report = self.fork(skill).await;
        let (tag, text) = match &report {
            Ok(text) => ("local-command-stdout", text),
            Err(text) => ("local-command-stderr", text),
        };
        self.record(Message {
            role: Role::User,
            content: vec![ContentBlock::text(format!("<{tag}>{text}</{tag}>"))],
        })
        .await;
        let is_error = report.is_err();
        Ok(Event::SkillForked {
            session_id: self.id.clone(),
            report: report.unwrap_or_else(|error| error),
            is_error,
        })
    }

    /// The report of the agent of `skill`, or why it could not run or finish.
    async fn fork(&self, skill: ForkedSkill) -> Result<String, String> {
        let Some(forker) = self.forker.as_ref().and_then(Weak::upgrade) else {
            return Err(NO_AGENT.into());
        };
        let caller = Caller {
            session: self.caller.0.clone(),
            model: self.caller.1.clone(),
            depth: self.depth,
            call: format!("forked-command-{}", skill.typed).into(),
            prompt_id: self.hooks.prompt_id().cloned(),
            effort: self.effort.in_force(),
            agent_type: self.hooks.agent_type().map(Into::into),
        };
        let ForkedSkill {
            typed,
            agent,
            prompt,
            steering,
        } = skill;
        let run = CALLER.scope(caller, forker.fork(&agent, &typed, prompt, steering));
        match &self.approver {
            Some(approver) => APPROVER.scope(approver.clone(), run).await,
            None => run.await,
        }
    }
}
