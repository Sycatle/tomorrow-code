//! What the host tells the model of a conversation as its turns go on, apart from the prompts:
//! the reminders of plan mode. They go as system messages at the end of the context (ADR 0015),
//! so that the prefix the cache holds never changes.

use std::sync::Arc;

use crate::SessionId;

/// The user message a session has just recorded, after which the host may have something to say.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step<'a> {
    /// A prompt of the person, with its text.
    Prompt(&'a str),
    /// The results of the calls of the model's last message, within a turn.
    Results,
}

/// The reminders of one conversation. The session asks after each step and tells the model what
/// it gets, in one system message; a model that takes no system message in the conversation
/// reads it in a user message after a prompt, and is not asked after the results of its calls,
/// so that no reminder is ever stuck to a `tool_result`.
pub trait Reminders: Send + Sync {
    /// What to tell the model after `step`, if anything. Called once per step, in order: an
    /// implementation counts the prompts and keeps what it said.
    fn after(&mut self, step: Step<'_>) -> Option<String>;

    /// The model calls `tool` with `input`, as the call `id`, before the call runs: what the
    /// calls touch may give something to say after their results.
    fn called(&mut self, _id: &str, _tool: &str, _input: &serde_json::Value) {}

    /// The results of the calls of the last message, before the session records them: a
    /// call whose result is an error touched nothing.
    fn answered(&mut self, _results: &[tmrw_provider::ContentBlock]) {}

    /// The past of the conversation was summarized (a compaction, a chapter of the relay, or
    /// the way back from one): what was told before it is no longer in the history.
    fn summarized(&mut self) {}
}

/// The `criticalSystemReminder_EXPERIMENTAL` of an agent: told again after each step.
pub(crate) struct Critical(pub(crate) String);

impl Reminders for Critical {
    fn after(&mut self, _step: Step<'_>) -> Option<String> {
        Some(self.0.clone())
    }
}

/// Two sets of reminders, `first`'s told first, in one system message.
pub(crate) struct Both(pub(crate) Box<dyn Reminders>, pub(crate) Box<dyn Reminders>);

impl Both {
    /// The reminders of `first` and `second`, whichever there are.
    pub(crate) fn of(
        first: Option<Box<dyn Reminders>>,
        second: Option<Box<dyn Reminders>>,
    ) -> Option<Box<dyn Reminders>> {
        match (first, second) {
            (Some(first), Some(second)) => Some(Box::new(Self(first, second))),
            (first, second) => first.or(second),
        }
    }
}

impl Reminders for Both {
    fn after(&mut self, step: Step<'_>) -> Option<String> {
        match (self.0.after(step), self.1.after(step)) {
            (Some(first), Some(second)) => Some(format!("{first}\n\n{second}")),
            (first, second) => first.or(second),
        }
    }

    fn called(&mut self, id: &str, tool: &str, input: &serde_json::Value) {
        self.0.called(id, tool, input);
        self.1.called(id, tool, input);
    }

    fn answered(&mut self, results: &[tmrw_provider::ContentBlock]) {
        self.0.answered(results);
        self.1.answered(results);
    }

    fn summarized(&mut self) {
        self.0.summarized();
        self.1.summarized();
    }
}

/// What a conversation that opens holds of its past, in order, for its reminders to take up
/// where they were (`--continue`, `--resume`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Recalled {
    /// A prompt of the person.
    Prompt,
    /// What the model was told apart from the prompts: the text of a system message, or of a
    /// `<system-reminder>` without its tags.
    Notice(String),
}

/// Gives each main conversation its own reminders, from what its past holds; subagents get
/// none.
pub type ReminderFactory = Arc<dyn Fn(&SessionId, &[Recalled]) -> Box<dyn Reminders> + Send + Sync>;
