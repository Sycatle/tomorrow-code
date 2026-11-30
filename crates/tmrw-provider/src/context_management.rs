//! What the Anthropic API does to the context on its own side (ADR 0018, lot 5): the edits of
//! `context_management`, the compaction at a threshold, the system messages of the middle of a
//! conversation and the tools changed inline.
//!
//! Names, headers and shapes come from the documentation of the API:
//! - context editing, `https://platform.claude.com/docs/en/build-with-claude/context-editing`;
//! - compaction at a threshold,
//!   `https://platform.claude.com/docs/en/build-with-claude/compaction-threshold`;
//! - system messages in the middle of a conversation, `clear_at` and the inline tools,
//!   `https://platform.claude.com/docs/en/build-with-claude/mid-conversation-system-messages`.
//!
//! The client keeps its history whole and unchanged: the API applies the edits to what it reads.
//! An edit is a beta, so the account may not be offered it: [`Feature`] names what an adapter
//! can be refused, and the request is sent again without it.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::ClaudeModel;

/// Context editing: `context_management` in the request, `applied_edits` in the response.
pub(crate) const CONTEXT_MANAGEMENT_BETA: &str = "context-management-2025-06-27";
/// The `compact_20260112` edit.
pub(crate) const COMPACTION_BETA: &str = "compact-2026-01-12";
/// `clear_at` on a system message of the conversation.
pub const CLEAR_AT_BETA: &str = "mid-conversation-system-clear-at-2026-08-21";
/// `tool_addition` and `tool_removal` blocks, defined tools included.
pub const INLINE_TOOLS_BETA: &str = "inline-tools-2026-09-15";

const CLEAR_TOOL_USES: &str = "clear_tool_uses_20250919";
const CLEAR_THINKING: &str = "clear_thinking_20251015";
const COMPACT: &str = "compact_20260112";

/// The API does not compact before this many input tokens.
const LEAST_COMPACTION_TRIGGER: u64 = 50_000;
/// The tool uses the API keeps when nothing says otherwise.
pub const KEPT_TOOL_USES: u64 = 3;
/// The summary is text only: with tools in the request the model sometimes calls one while it
/// writes, which leaves the compaction with no content (compaction at a threshold, limitations).
const COMPACTION_INSTRUCTIONS: &str = "Summarize the transcript inside <summary></summary> tags. Include relevant information in the summary for continuing the task in the next context window. Do not call any tools while writing this summary; respond with text only.";

/// A beta of the API that a request may be refused, and that it then goes without.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Feature {
    /// `clear_tool_uses` and `clear_thinking`.
    Clearing,
    /// `compact_20260112` at the ceiling of the window.
    Compaction,
}

impl Feature {
    pub(crate) const ALL: [Feature; 2] = [Feature::Clearing, Feature::Compaction];

    /// The value of the `anthropic-beta` header the feature needs.
    pub(crate) fn beta(self) -> &'static str {
        match self {
            Self::Clearing => CONTEXT_MANAGEMENT_BETA,
            Self::Compaction => COMPACTION_BETA,
        }
    }

    /// What the text of a refusal of the feature names: its header value or its edits.
    pub(crate) fn markers(self) -> &'static [&'static str] {
        match self {
            Self::Clearing => &[CONTEXT_MANAGEMENT_BETA, "clear_tool_uses", "clear_thinking"],
            Self::Compaction => &[COMPACTION_BETA, COMPACT],
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Clearing => "clearing",
            Self::Compaction => "compaction",
        }
    }
}

/// How many turns of reasoning the API keeps in what it reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThinkingKeep {
    /// All of it: the cache of the conversation is not touched.
    All,
    /// The last `n` turns, `n` above zero.
    Turns(u64),
}

/// The `clear_tool_uses` edit: the API drops the oldest tool results of what it reads, once the
/// request is over `trigger_tokens` and when that frees at least `clear_at_least` (otherwise it
/// does nothing). The messages the client sends stay as they are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolUseClearing {
    /// The input tokens past which the API clears.
    pub trigger_tokens: u64,
    /// The least it must free: the cache is invalidated where it clears, and a clearing that
    /// frees less than that costs more than it saves.
    pub clear_at_least: u64,
    /// The latest tool uses it leaves alone.
    pub keep: u64,
    /// Tools whose uses it never clears.
    pub exclude_tools: Vec<String>,
}

/// What a request asks the API to drop of its own context, which the session decided by the cost
/// model. The same value is sent at each request once decided: the API then clears the same
/// results each time and the prefix it caches stays stable.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServerClearing {
    pub tool_uses: Option<ToolUseClearing>,
    pub thinking: Option<ThinkingKeep>,
}

impl ServerClearing {
    pub fn is_empty(&self) -> bool {
        self.tool_uses.is_none() && self.thinking.is_none()
    }

    /// The edits, `clear_thinking` first as in the examples of the documentation. `thinking_on`:
    /// the request has reasoning on, without which there is none to keep or clear.
    pub(crate) fn edits(&self, thinking_on: bool) -> Vec<Value> {
        let mut edits = Vec::new();
        if let Some(keep) = self.thinking.filter(|_| thinking_on) {
            edits.push(json!({
                "type": CLEAR_THINKING,
                "keep": match keep {
                    ThinkingKeep::All => json!("all"),
                    ThinkingKeep::Turns(turns) => json!({ "type": "thinking_turns", "value": turns }),
                },
            }));
        }
        if let Some(clearing) = &self.tool_uses {
            let mut edit = json!({
                "type": CLEAR_TOOL_USES,
                "trigger": { "type": "input_tokens", "value": clearing.trigger_tokens },
                "keep": { "type": "tool_uses", "value": clearing.keep },
                "clear_tool_inputs": false,
            });
            if clearing.clear_at_least > 0 {
                edit["clear_at_least"] =
                    json!({ "type": "input_tokens", "value": clearing.clear_at_least });
            }
            if !clearing.exclude_tools.is_empty() {
                edit["exclude_tools"] = json!(clearing.exclude_tools);
            }
            edits.push(edit);
        }
        edits
    }
}

/// The `compact_20260112` edit that has the API summarize the conversation once the request is
/// over `trigger` tokens: the net under the client's own compaction, at the ceiling of the window.
pub(crate) fn compaction_edit(trigger: u64) -> Value {
    json!({
        "type": COMPACT,
        "trigger": {
            "type": "input_tokens",
            "value": trigger.max(LEAST_COMPACTION_TRIGGER),
        },
        "instructions": COMPACTION_INSTRUCTIONS,
    })
}

/// What the API did to the context of a response, from `context_management.applied_edits`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "type")]
pub(crate) enum AppliedEdit {
    #[serde(rename = "clear_tool_uses_20250919")]
    ToolUses {
        #[serde(default)]
        cleared_tool_uses: u64,
        #[serde(default)]
        cleared_input_tokens: u64,
    },
    #[serde(rename = "clear_thinking_20251015")]
    Thinking {
        #[serde(default)]
        cleared_thinking_turns: u64,
        #[serde(default)]
        cleared_input_tokens: u64,
    },
    #[serde(other)]
    Other,
}

impl AppliedEdit {
    /// The edits of a `context_management` object; one of a shape not known yet is `Other`.
    pub(crate) fn of(context_management: &Value) -> Vec<AppliedEdit> {
        context_management["applied_edits"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|edit| serde_json::from_value(edit.clone()).unwrap_or(AppliedEdit::Other))
            .collect()
    }

    /// The input tokens the edit freed from what the API read.
    pub(crate) fn cleared_tokens(&self) -> u64 {
        match self {
            Self::ToolUses {
                cleared_input_tokens,
                ..
            }
            | Self::Thinking {
                cleared_input_tokens,
                ..
            } => *cleared_input_tokens,
            Self::Other => 0,
        }
    }
}

/// When a system message of the conversation is no longer rendered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClearAt {
    /// Never: it renders at its place on every request (the default of the API).
    Never,
    /// Once a user message follows it, a `tool_result` one included: it stays in the array, sent
    /// verbatim, and costs no input tokens.
    NextUserMessage,
}

/// A change to the tools, in a system message of the conversation: it applies from there on and
/// leaves the cached prefix alone. A tool named must be declared in `tools` of the request (one
/// that is not is a 400 `tool_reference_unresolved`), or defined in the block itself.
#[derive(Debug, Clone, PartialEq)]
pub enum ToolChange {
    /// Offers a tool declared with `defer_loading`, or withdrawn before.
    Offer(String),
    Withdraw(String),
    /// Defines and offers a tool the request does not declare.
    Define(Value),
}

impl ToolChange {
    fn block(&self) -> Value {
        match self {
            Self::Offer(name) => json!({
                "type": "tool_addition",
                "tool": { "type": "tool_reference", "name": name },
            }),
            Self::Withdraw(name) => json!({
                "type": "tool_removal",
                "tool": { "type": "tool_reference", "name": name },
            }),
            Self::Define(definition) => json!({
                "type": "tool_addition",
                "tool": { "type": "tool_definition", "definition": definition },
            }),
        }
    }
}

/// A `role: "system"` message of the middle of a conversation: a reminder, a change of effort or
/// of tools that does not touch the prefix, where the system prompt would invalidate it.
///
/// It goes right after a user message (a `tool_result` one included) and never between a
/// `tool_use` and its `tool_result`. A message with a [`ClearAt`] holds text only. Nothing from a
/// tool goes into one: the API trusts its text as it trusts the system prompt.
#[derive(Debug, Clone, PartialEq)]
pub struct SystemNotice {
    text: String,
    clear_at: ClearAt,
    tools: Vec<ToolChange>,
}

impl SystemNotice {
    /// Whether `model` takes system messages in the conversation: Fable and Mythos 5, Opus 4.8 and
    /// later, Sonnet and Haiku 5.5 and later, not Sonnet 5. The others keep the user message the
    /// reminder was until then (ADR 0015).
    pub fn supported(model: &str) -> bool {
        ClaudeModel::parse(model).is_some_and(|model| model.mid_conversation_system())
    }

    /// A text message.
    pub fn text(text: impl Into<String>, clear_at: ClearAt) -> Self {
        Self {
            text: text.into(),
            clear_at,
            tools: Vec::new(),
        }
    }

    /// A message that changes the tools, and holds no `clear_at`.
    pub fn tools(changes: Vec<ToolChange>) -> Self {
        Self {
            text: String::new(),
            clear_at: ClearAt::Never,
            tools: changes,
        }
    }

    /// The `anthropic-beta` values the message needs, none for a plain reminder.
    pub fn betas(&self) -> Vec<&'static str> {
        let mut betas = Vec::new();
        if self.clear_at == ClearAt::NextUserMessage {
            betas.push(CLEAR_AT_BETA);
        }
        if !self.tools.is_empty() {
            betas.push(INLINE_TOOLS_BETA);
        }
        betas
    }

    /// The element of `messages` the message is.
    pub fn wire(&self) -> Value {
        let mut content = Vec::new();
        if !self.text.is_empty() {
            content.push(json!({ "type": "text", "text": self.text }));
        }
        content.extend(self.tools.iter().map(ToolChange::block));
        let mut message = json!({ "role": "system", "content": content });
        if self.clear_at == ClearAt::NextUserMessage {
            message["clear_at"] = json!("next_user_message");
        }
        message
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clearing() -> ServerClearing {
        ServerClearing {
            tool_uses: Some(ToolUseClearing {
                trigger_tokens: 120_000,
                clear_at_least: 30_000,
                keep: KEPT_TOOL_USES,
                exclude_tools: vec!["TodoWrite".into(), "AskUserQuestion".into()],
            }),
            thinking: Some(ThinkingKeep::All),
        }
    }

    #[test]
    fn the_edits_have_the_names_and_fields_of_the_documentation_with_the_reasoning_first() {
        assert_eq!(
            clearing().edits(true),
            [
                json!({ "type": "clear_thinking_20251015", "keep": "all" }),
                json!({
                    "type": "clear_tool_uses_20250919",
                    "trigger": { "type": "input_tokens", "value": 120_000 },
                    "keep": { "type": "tool_uses", "value": 3 },
                    "clear_at_least": { "type": "input_tokens", "value": 30_000 },
                    "exclude_tools": ["TodoWrite", "AskUserQuestion"],
                    "clear_tool_inputs": false,
                }),
            ]
        );
    }

    #[test]
    fn the_reasoning_edit_is_left_out_when_the_request_has_none_on() {
        let edits = clearing().edits(false);
        assert_eq!(edits.len(), 1);
        assert_eq!(edits[0]["type"], "clear_tool_uses_20250919");
        assert!(ServerClearing::default().edits(true).is_empty());
        let turns = ServerClearing {
            tool_uses: None,
            thinking: Some(ThinkingKeep::Turns(2)),
        };
        assert_eq!(
            turns.edits(true),
            [json!({
                "type": "clear_thinking_20251015",
                "keep": { "type": "thinking_turns", "value": 2 },
            })]
        );
    }

    #[test]
    fn the_compaction_trigger_is_never_below_what_the_api_accepts() {
        assert_eq!(compaction_edit(900_000)["trigger"]["value"], 900_000);
        assert_eq!(compaction_edit(10_000)["trigger"]["value"], 50_000);
        let edit = compaction_edit(900_000);
        assert_eq!(edit["type"], "compact_20260112");
        assert!(
            edit["instructions"]
                .as_str()
                .is_some_and(|text| text.contains("Do not call any tools"))
        );
    }

    #[test]
    fn the_applied_edits_are_read_whatever_their_number_and_their_shape() {
        let applied = AppliedEdit::of(&json!({
            "applied_edits": [
                { "type": "clear_thinking_20251015", "cleared_thinking_turns": 2, "cleared_input_tokens": 7000 },
                { "type": "clear_tool_uses_20250919", "cleared_tool_uses": 5, "cleared_input_tokens": 41000 },
                { "type": "something_new" },
                "not an object",
            ]
        }));
        assert_eq!(applied.len(), 4);
        assert_eq!(
            applied.iter().map(AppliedEdit::cleared_tokens).sum::<u64>(),
            48_000
        );
        assert!(AppliedEdit::of(&json!(null)).is_empty());
    }

    #[test]
    fn a_turn_scoped_message_holds_text_and_asks_for_its_beta() {
        let notice = SystemNotice::text(
            "Request independent reads in one turn.",
            ClearAt::NextUserMessage,
        );
        assert_eq!(
            notice.wire(),
            json!({
                "role": "system",
                "clear_at": "next_user_message",
                "content": [{ "type": "text", "text": "Request independent reads in one turn." }],
            })
        );
        assert_eq!(notice.betas(), [CLEAR_AT_BETA]);
        let lasting = SystemNotice::text("The effort is now high.", ClearAt::Never);
        assert!(lasting.wire().get("clear_at").is_none());
        assert!(lasting.betas().is_empty());
    }

    #[test]
    fn the_inline_tools_are_references_or_definitions_in_a_message_of_their_own() {
        let notice = SystemNotice::tools(vec![
            ToolChange::Offer("mcp__a__one".into()),
            ToolChange::Withdraw("get_weather".into()),
            ToolChange::Define(json!({ "name": "x", "input_schema": { "type": "object" } })),
        ]);
        let wire = notice.wire();
        assert_eq!(wire["role"], "system");
        assert!(wire.get("clear_at").is_none());
        assert_eq!(
            wire["content"][0],
            json!({
                "type": "tool_addition",
                "tool": { "type": "tool_reference", "name": "mcp__a__one" },
            })
        );
        assert_eq!(wire["content"][1]["type"], "tool_removal");
        assert_eq!(wire["content"][2]["tool"]["type"], "tool_definition");
        assert_eq!(wire["content"][2]["tool"]["definition"]["name"], "x");
        assert_eq!(notice.betas(), [INLINE_TOOLS_BETA]);
    }

    #[test]
    fn the_system_messages_are_for_the_models_that_take_them_and_not_sonnet_5() {
        for model in [
            "claude-fable-5-1",
            "claude-mythos-5-2",
            "claude-opus-4-8",
            "claude-opus-5",
            "claude-opus-5-5",
            "claude-sonnet-5-5",
            "claude-haiku-5-5",
        ] {
            assert!(SystemNotice::supported(model), "{model}");
        }
        for model in [
            "claude-sonnet-5",
            "claude-opus-4-7",
            "claude-sonnet-4-5",
            "claude-haiku-4-5",
            "claude-opus",
            "gpt-5.5",
        ] {
            assert!(!SystemNotice::supported(model), "{model}");
        }
    }
}
