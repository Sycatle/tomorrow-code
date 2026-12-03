//! One turn of a headless run as its events come: what it has said, cost and been refused, the
//! limit that stopped it, and the result it ends with.

use std::collections::HashMap;
use std::time::Instant;

use serde_json::{Value, json};
use tmrw_core::{MAX_TURNS, Refusal};
use tmrw_provider::{ContentBlock, ErrorKind, Message, StopReason, ToolContent, Usage};
use tmrw_tools::StructuredOutput;

use super::Turns;
use super::limits::{Budget, Structured};
use super::output::{self, Outcome, Spent, Subtype};

/// The state of the turn being read.
pub struct Turn {
    /// The text streamed since the last tool call: the answer, unless a search says otherwise.
    pub text: String,
    pub stats: Stats,
    /// The tool calls of the turn by id: their name and input, for their results.
    pub tool_calls: HashMap<String, (String, Value)>,
    denials: Vec<Value>,
    /// `--json-schema`: the answer given through `StructuredOutput`.
    structured: Option<Structured>,
    /// How the turn failed: the error kind and message.
    failure: Option<(Option<ErrorKind>, String)>,
    /// The limit of the run that stopped the turn.
    stopped: Option<Subtype>,
    /// The last result of the turn was an accepted `StructuredOutput`, which ended it without
    /// another model call.
    answered: bool,
    /// An interrupt ended the turn: the command that opened it was cancelled.
    pub interrupted: bool,
    /// The call a `PreToolUse` hook deferred, as the result gives it.
    deferred: Option<Value>,
    /// The findings of a review, as `ReportFindings` gave them (the last report).
    pub findings: Option<tmrw_core::Findings>,
    pub finished: bool,
}

impl Turn {
    /// A turn of a session of `model`.
    pub fn new(model: &str, structured: bool) -> Self {
        Self {
            text: String::new(),
            stats: Stats::new(model),
            tool_calls: HashMap::new(),
            denials: Vec::new(),
            structured: structured.then(Structured::default),
            failure: None,
            stopped: None,
            answered: false,
            interrupted: false,
            deferred: None,
            findings: None,
            finished: false,
        }
    }

    /// A `PreToolUse` hook deferred `call`: the turn ends without it.
    pub fn deferred(&mut self, call: &tmrw_core::DeferredCall) {
        self.deferred = Some(json!({
            "id": call.tool_use_id,
            "name": call.tool_name,
            "input": call.tool_input,
        }));
    }

    /// Counts a model call that gave `message`.
    pub fn called(&mut self, message: &Message, usage: Usage, api_ms: u64, model: &str) {
        self.stats.answer = answer_after_search(
            message,
            self.stats.stop_reason.as_ref() == Some(&StopReason::PauseTurn),
        );
        self.stats.calls += 1;
        self.stats.api_ms += u128::from(api_ms);
        self.billed(usage, model);
        self.answered = false;
    }

    /// Counts what a call to `model` cost: a model call, or the summary request of a compaction,
    /// of the session or of one of its subagents.
    pub fn billed(&mut self, usage: Usage, model: &str) {
        self.stats.spent.add(model, usage);
    }

    /// Notes the result of call `id`. True once `StructuredOutput` has failed as many times as
    /// allowed.
    pub fn tool_result(
        &mut self,
        id: &str,
        content: &ToolContent,
        is_error: bool,
        refusal: Option<Refusal>,
    ) -> bool {
        let (name, input) = self.tool_calls.get(id).cloned().unwrap_or_default();
        let mut exhausted = false;
        if let Some(structured) = &mut self.structured
            && name == StructuredOutput::NAME
        {
            exhausted = structured.attempt(input.clone(), is_error.then(|| content.text()));
            self.answered = !is_error;
        }
        // `refusal` is tmrw's: what refused the call (decision of 2026-12-02).
        if let Some(refusal) = refusal {
            self.denials.push(json!({
                "tool_name": name,
                "tool_use_id": id,
                "tool_input": input,
                "refusal": refusal,
            }));
        }
        exhausted
    }

    /// Whether the model must be asked once for the structured output it has not given, at the
    /// end of the turn. Never once a limit stopped it.
    pub fn remind(&mut self) -> bool {
        self.stopped.is_none() && self.structured.as_mut().is_some_and(Structured::remind)
    }

    pub fn fail(&mut self, kind: Option<ErrorKind>, message: String) {
        self.failure = Some((kind, message));
        self.finished = true;
    }

    /// Notes that `limit` was reached. True when it is the first and the turn is still running:
    /// it must be interrupted.
    pub fn stop(&mut self, limit: Subtype) -> bool {
        if self.stopped.is_some() {
            return false;
        }
        self.stopped = Some(limit);
        !self.finished
    }

    /// How the turn ended: the limit that stopped it first, else its failure.
    fn subtype(&self) -> Subtype {
        match (self.stopped, &self.failure) {
            (Some(limit), _) => limit,
            (None, None) => Subtype::Success,
            (None, Some((_, message))) if message == MAX_TURNS => Subtype::ErrorMaxTurns,
            (None, Some(_)) => Subtype::ErrorDuringExecution,
        }
    }

    /// The result of the turn, which started at `started`.
    pub fn outcome(mut self, turns: &Turns, started: Instant) -> Outcome {
        if !self.finished {
            self.failure = Some((None, "the agent stopped without finishing the turn".into()));
        }
        let subtype = self.subtype();
        let output = self
            .structured
            .as_ref()
            .and_then(Structured::output)
            .filter(|_| subtype == Subtype::Success)
            .cloned();
        let errors = match (subtype, &self.failure) {
            (Subtype::Success, _) => Vec::new(),
            (Subtype::ErrorMaxTurns, _) if turns.max_turns.is_some() => vec![format!(
                "Reached maximum number of turns ({})",
                turns.max_turns.unwrap_or_default()
            )],
            (Subtype::ErrorMaxBudgetUsd, _) => turns.budget.iter().map(Budget::error).collect(),
            (Subtype::ErrorMaxStructuredOutputRetries, _) => {
                self.structured.iter().map(Structured::error).collect()
            }
            (_, Some((_, message))) => vec![message.clone()],
            (_, None) => Vec::new(),
        };
        let api_error_status = match (subtype, &self.failure) {
            (Subtype::ErrorDuringExecution, Some((kind, _))) => {
                kind.and_then(output::api_error_status)
            }
            _ => None,
        };
        let result = (subtype == Subtype::Success).then(|| match &output {
            Some(output) => output.to_string(),
            None => self.stats.answer.unwrap_or(self.text),
        });
        // Claude Code counts the turn it refused to start, and the one of the result that
        // `StructuredOutput` ended the turn with.
        let extra = subtype == Subtype::ErrorMaxTurns || (self.answered && output.is_some());
        Outcome {
            session_id: turns.session_id.clone(),
            subtype,
            result,
            structured_output: output,
            errors,
            stop_reason: self.stats.stop_reason,
            api_error_status,
            num_turns: self.stats.calls + u32::from(extra),
            duration_ms: started.elapsed().as_millis(),
            duration_api_ms: self.stats.api_ms,
            spent: self.stats.spent,
            permission_denials: self.denials,
            interrupted: self.interrupted,
            deferred_tool_use: self.deferred,
            deferred_unavailable: false,
            findings: self.findings,
        }
    }
}

/// What the turn cost so far, summed over its model calls and those of its subagents.
pub struct Stats {
    /// The model calls of the session.
    pub calls: u32,
    pub api_ms: u128,
    pub spent: Spent,
    pub stop_reason: Option<StopReason>,
    /// The final text of a run that searched the web, where the streamed text would also hold
    /// what the model said before and between the searches.
    pub answer: Option<String>,
}

impl Stats {
    fn new(model: &str) -> Self {
        Self {
            calls: 0,
            api_ms: 0,
            spent: Spent::new(model),
            stop_reason: None,
            answer: None,
        }
    }
}

/// A search is a server tool: no `ToolCall` event separates the model's commentary from its
/// answer, so the answer is the text after the last search result of the message. After a
/// `pause_turn` the message continues the paused one, whose text was only commentary.
fn answer_after_search(message: &Message, resumed: bool) -> Option<String> {
    let after = message
        .content
        .iter()
        .rposition(|block| matches!(block, ContentBlock::WebSearchToolResult { .. }))
        .map_or(0, |at| at + 1);
    let searched = after > 0;
    (searched || resumed).then(|| {
        message.content[after..]
            .iter()
            .filter_map(|block| match block {
                ContentBlock::Text { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect()
    })
}
