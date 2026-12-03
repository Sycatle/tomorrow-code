//! A subagent that forks the conversation that launches it (`subagent_type: "fork"`), as in
//! Claude Code 2.1.330: it opens with that conversation's history, byte for byte, with its system
//! prompt and its tools, so it reads the parent's prefix from the cache; its directive follows,
//! in the `<fork-boilerplate>` frame.

use std::future::Future;
use std::sync::Arc;

use serde_json::Value;
use tmrw_provider::{ContentBlock, Role, ToolContent, ToolSpecs, Transcript};
use tmrw_tools::FORK;

use crate::agent::Session;
use crate::history::History;

tokio::task_local! {
    static BASE: ForkBase;
}

const TAG: &str = "fork-boilerplate";

/// Claude Code's refusal when a fork asks for a fork.
const NESTED: &str =
    "Fork is not available inside a forked worker. Complete your task directly using your tools.";

/// The result of the call that started the fork, as the fork reads it.
const STARTED: &str = "Fork started \u{2014} that fork is you.";
/// The result of a call that started the fork without being `Task`.
const STARTED_BY_OTHER: &str = "This call started a fork, and that fork is you. The call's \
other work and its result belong to the parent.";
/// The result of the parent's other calls of the same message.
const PARENTS: &str = "This is the parent's call, not yours. It may not have run yet, and its \
result goes to the parent.";

/// What a fork takes of the conversation whose `Task` call starts it, as it was when it called.
#[derive(Clone)]
pub(crate) struct ForkBase {
    transcript: Transcript,
    system: Arc<str>,
    specs: ToolSpecs,
    cache_key: String,
}

impl ForkBase {
    /// The base of a fork of `session`, as it is now.
    pub(crate) fn of(session: &Session) -> Self {
        Self {
            transcript: session.history.transcript(),
            system: session.system.clone(),
            specs: session.specs.clone(),
            cache_key: session.cache_key.clone(),
        }
    }

    /// Whether the call of the tool `name` with `input` starts a fork.
    pub(crate) fn asked(name: &str, input: &Value) -> bool {
        name == "Task" && input.get("subagent_type").and_then(Value::as_str) == Some(FORK)
    }

    /// Runs `task`, the call that starts a fork of this base.
    pub(crate) fn around<F: Future>(self, task: F) -> impl Future<Output = F::Output> {
        BASE.scope(self, task)
    }

    /// The base of the fork the call in progress starts, or why it may not.
    pub(crate) fn current() -> Result<Self, String> {
        let base = BASE
            .try_with(Clone::clone)
            .map_err(|_| "Fork is not available here: launch a fresh agent instead.".to_owned())?;
        if base.forked() {
            return Err(NESTED.into());
        }
        Ok(base)
    }

    /// Whether the conversation is a fork's own: its directive is in it.
    fn forked(&self) -> bool {
        let open = format!("<{TAG}>");
        self.transcript.messages().iter().any(|message| {
            message.role() == Role::User
                && message.message().content.iter().any(
                    |block| matches!(block, ContentBlock::Text { text, .. } if text.starts_with(&open)),
                )
        })
    }

    /// Opens `session` as the fork: the system prompt, the tools and the cache of the parent,
    /// and nothing of its own before the history it inherits.
    pub(crate) fn shape(&self, session: &mut Session) {
        session.system = self.system.clone();
        session.specs = self.specs.clone();
        session.cache_key = self.cache_key.clone();
        session.context = None;
        session.environment = None;
        session.role = None;
    }

    /// Gives `session` the parent's history, journaled as its own so that it reads back whole.
    pub(crate) async fn inherit(&self, session: &mut Session) {
        session.history = History::forked(&self.transcript);
        if let Some(journal) = &session.journal {
            for message in self.transcript.messages() {
                journal.append(&session.id, &message).await;
            }
        }
        session.frozen_head = session.history.opens_with_context();
        session.budget.frozen(session.history.frozen_bytes());
    }

    /// The first message of the fork: the results of the calls of the parent's last message,
    /// then `prompt` in Claude Code's frame. `call` is the call of `Task` that started it.
    pub(crate) fn directive(&self, call: &str, prompt: &str) -> Vec<ContentBlock> {
        let calls = self
            .transcript
            .last()
            .filter(|message| message.role() == Role::Assistant)
            .map(|message| {
                message
                    .message()
                    .content
                    .into_iter()
                    .filter_map(|block| match block {
                        ContentBlock::ToolUse { id, name, .. } => Some((id, name)),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let mine = match calls.as_slice() {
            [(only, _)] => only.clone(),
            _ => call.to_owned(),
        };
        calls
            .into_iter()
            .map(|(id, name)| {
                let text = match (id == mine, name == "Task") {
                    (false, _) => PARENTS,
                    (true, true) => STARTED,
                    (true, false) => STARTED_BY_OTHER,
                };
                ContentBlock::ToolResult {
                    tool_use_id: id,
                    content: ToolContent::Text(text.into()),
                    is_error: false,
                }
            })
            .chain(std::iter::once(ContentBlock::text(framed(prompt))))
            .collect()
    }
}

/// `prompt` in Claude Code 2.1.330's fork frame.
fn framed(prompt: &str) -> String {
    format!(
        "<{TAG}>\nYou are a worker fork. The transcript above is the parent's history \u{2014} \
         inherited reference, not your situation. You are NOT a continuation of that agent. \
         Execute ONE directive, then stop.\nHard rules:\n- Do NOT spawn subagents with the Task \
         tool. The \"default to forking\" guidance is for the parent; you ARE the fork, execute \
         directly.\n- One shot: report once and stop. No follow-up questions, no proposed next \
         steps, no waiting for the user.\nGuidelines (your directive may override any of \
         these):\n- Stay in scope. Other forks may be handling adjacent work; if you spot \
         something outside your directive, note it in a sentence and move on.\n- Open with one \
         line restating your task, so the parent can spot scope drift at a glance.\n- Be concise \
         \u{2014} as short as the answer allows, no shorter. Plain text, no preamble, no \
         meta-commentary.\n- If you committed changes, list the paths and commit hashes in your \
         report.\n</{TAG}>\nYour directive: {prompt}"
    )
}
