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

use crate::shared::SharedMessage;
use crate::{ClaudeModel, ContentBlock, Effort, Message, Role};

/// Context editing: `context_management` in the request, `applied_edits` in the response.
pub(crate) const CONTEXT_MANAGEMENT_BETA: &str = "context-management-2025-06-27";
/// The `compact_20260112` edit.
pub(crate) const COMPACTION_BETA: &str = "compact-2026-01-12";
/// `clear_at` on a system message of the conversation.
pub const CLEAR_AT_BETA: &str = "mid-conversation-system-clear-at-2026-08-21";
/// `tool_addition` and `tool_removal` blocks, defined tools included.
pub const INLINE_TOOLS_BETA: &str = "inline-tools-2026-09-15";
/// `output_config` on a system message of the conversation, which changes the effort from there
/// on (`https://platform.claude.com/docs/en/build-with-claude/effort-per-message`).
/// The `advisor` server tool.
pub const ADVISOR_BETA: &str = "advisor-tool-2026-03-01";
/// The type of the advisor tool in the request.
pub const ADVISOR_TOOL: &str = "advisor_20260301";
pub const EFFORT_MESSAGES_BETA: &str = "mid-conversation-output-config-2026-07-01";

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
    /// `clear_at` on a system message of the conversation.
    ClearAt,
    /// `output_config` on a system message of the conversation.
    EffortMessages,
    /// `tool_addition` and `tool_removal` in a system message of the conversation.
    InlineTools,
    /// The `advisor` server tool, a second model that reviews the work.
    Advisor,
}

impl Feature {
    pub(crate) const ALL: [Feature; 6] = [
        Feature::Clearing,
        Feature::Compaction,
        Feature::ClearAt,
        Feature::EffortMessages,
        Feature::InlineTools,
        Feature::Advisor,
    ];

    /// The value of the `anthropic-beta` header the feature needs.
    pub(crate) fn beta(self) -> &'static str {
        match self {
            Self::Clearing => CONTEXT_MANAGEMENT_BETA,
            Self::Compaction => COMPACTION_BETA,
            Self::ClearAt => CLEAR_AT_BETA,
            Self::EffortMessages => EFFORT_MESSAGES_BETA,
            Self::InlineTools => INLINE_TOOLS_BETA,
            Self::Advisor => ADVISOR_BETA,
        }
    }

    /// What the text of a refusal of the feature names: its header value or its edits.
    pub(crate) fn markers(self) -> &'static [&'static str] {
        match self {
            Self::Clearing => &[CONTEXT_MANAGEMENT_BETA, "clear_tool_uses", "clear_thinking"],
            Self::Compaction => &[COMPACTION_BETA, COMPACT],
            Self::ClearAt => &[CLEAR_AT_BETA],
            Self::EffortMessages => &[EFFORT_MESSAGES_BETA, "per-turn effort"],
            Self::InlineTools => &[INLINE_TOOLS_BETA, "tool_addition", "tool_removal"],
            Self::Advisor => &[ADVISOR_BETA, ADVISOR_TOOL, "advisor"],
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Clearing => "clearing",
            Self::Compaction => "compaction",
            Self::ClearAt => "clear_at",
            Self::EffortMessages => "effort_messages",
            Self::InlineTools => "inline_tools",
            Self::Advisor => "advisor",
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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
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
    fn block(&self) -> ContentBlock {
        match self {
            Self::Offer(name) => ContentBlock::ToolAddition {
                tool: json!({ "type": "tool_reference", "name": name }),
            },
            Self::Withdraw(name) => ContentBlock::ToolRemoval {
                tool: json!({ "type": "tool_reference", "name": name }),
            },
            Self::Define(definition) => ContentBlock::ToolAddition {
                tool: json!({ "type": "tool_definition", "definition": definition }),
            },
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
    effort: Option<Effort>,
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
            effort: None,
        }
    }

    /// A message that changes the tools, and holds no `clear_at`.
    pub fn tools(changes: Vec<ToolChange>) -> Self {
        Self {
            text: String::new(),
            clear_at: ClearAt::Never,
            tools: changes,
            effort: None,
        }
    }

    /// A message with no content that changes the effort from the next user turn, where the
    /// top-level `output_config` would invalidate the cache. Only the models of
    /// [`ClaudeModel::per_message_effort`] take it.
    pub fn effort(effort: Effort) -> Self {
        Self {
            text: String::new(),
            clear_at: ClearAt::Never,
            tools: Vec::new(),
            effort: Some(effort),
        }
    }

    /// The text a user message can say in its place, where the model takes no system message:
    /// `None` for a message with no text, since a tool or an effort has no such form.
    pub fn reminder(&self) -> Option<&str> {
        (!self.text.is_empty()).then_some(self.text.as_str())
    }

    /// The message as the history keeps it: its options first, then its text, then its tools.
    pub fn message(&self) -> Message {
        let mut content = Vec::new();
        let clear_at = (self.clear_at == ClearAt::NextUserMessage).then_some(self.clear_at);
        if clear_at.is_some() || self.effort.is_some() {
            content.push(ContentBlock::MessageOptions {
                clear_at,
                effort: self.effort,
            });
        }
        if !self.text.is_empty() {
            content.push(ContentBlock::text(self.text.clone()));
        }
        content.extend(self.tools.iter().map(ToolChange::block));
        Message {
            role: Role::System,
            content,
        }
    }

    /// The `anthropic-beta` values the message needs, none for a plain reminder.
    pub fn betas(&self) -> Vec<&'static str> {
        NoticeUse::of(&self.message().content)
            .features()
            .map(Feature::beta)
            .collect()
    }

    /// The element of `messages` the message is.
    pub fn wire(&self) -> Value {
        system_wire(&self.message().content)
    }
}

/// What the system messages of a conversation use that a beta covers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub(crate) struct NoticeUse {
    clear_at: bool,
    effort: bool,
    tools: bool,
}

impl NoticeUse {
    /// What the blocks of one system message use.
    pub(crate) fn of(blocks: &[ContentBlock]) -> Self {
        let mut used = Self::default();
        for block in blocks {
            match block {
                ContentBlock::MessageOptions { clear_at, effort } => {
                    used.clear_at |= clear_at.is_some();
                    used.effort |= effort.is_some();
                }
                ContentBlock::ToolAddition { .. } | ContentBlock::ToolRemoval { .. } => {
                    used.tools = true;
                }
                _ => {}
            }
        }
        used
    }

    /// What `self` and `other` use together.
    pub(crate) fn or(self, other: Self) -> Self {
        Self {
            clear_at: self.clear_at || other.clear_at,
            effort: self.effort || other.effort,
            tools: self.tools || other.tools,
        }
    }

    /// The betas they need, in the order of [`Feature::ALL`].
    pub(crate) fn features(self) -> impl Iterator<Item = Feature> {
        [
            (self.clear_at, Feature::ClearAt),
            (self.effort, Feature::EffortMessages),
            (self.tools, Feature::InlineTools),
        ]
        .into_iter()
        .filter_map(|(used, feature)| used.then_some(feature))
    }
}

/// What a request takes of the system messages of the conversation: none when the model takes
/// no such message, and of those it takes, what the model and the account allow. It is the
/// variant of the assembly of the messages, so the prefix of a request is kept for as long as it
/// does not change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct SystemPolicy {
    takes: bool,
    kept: NoticeUse,
}

impl SystemPolicy {
    /// The policy of `model` for an account that was refused the betas of `refused`: the effort
    /// of a message only goes to the models that read it there.
    pub(crate) fn of(model: &str, refused: &[Feature]) -> Self {
        let per_message_effort =
            ClaudeModel::parse(model).is_some_and(|model| model.per_message_effort());
        let kept = |feature: Feature| {
            !refused.contains(&feature)
                && (feature != Feature::EffortMessages || per_message_effort)
        };
        Self {
            takes: SystemNotice::supported(model),
            kept: NoticeUse {
                clear_at: kept(Feature::ClearAt),
                effort: kept(Feature::EffortMessages),
                tools: kept(Feature::InlineTools),
            },
        }
    }

    /// Whether the request may use `feature` in a system message.
    pub(crate) fn keeps(&self, feature: Feature) -> bool {
        self.takes
            && match feature {
                Feature::ClearAt => self.kept.clear_at,
                Feature::EffortMessages => self.kept.effort,
                Feature::InlineTools => self.kept.tools,
                Feature::Clearing | Feature::Compaction | Feature::Advisor => true,
            }
    }

    /// What of `used` the request carries.
    pub(crate) fn carried(&self, used: NoticeUse) -> impl Iterator<Item = Feature> + '_ {
        used.features().filter(|feature| self.keeps(*feature))
    }

    /// The element of `messages` a system message of the history is for this request: its blocks,
    /// and what its options say as the fields of the message (`clear_at`, `output_config`). `None`
    /// when nothing of it is left to say, which is the case of every message of a model that takes
    /// none.
    ///
    /// What the model cannot take is left out of the message. Without a `clear_at` a reminder
    /// would stay in view for good, so a message of that kind goes whole.
    pub(crate) fn wire(&self, message: &SharedMessage) -> Option<Value> {
        if !self.takes {
            return None;
        }
        let blocks = message.message().content;
        if self.carried(message.notices()).count() == message.notices().features().count() {
            return Some(system_wire(&blocks));
        }
        let clear_at_lost = !self.keeps(Feature::ClearAt);
        let mut adapted = Vec::new();
        for block in blocks {
            match block {
                ContentBlock::MessageOptions { clear_at, effort } => {
                    if clear_at.is_some() && clear_at_lost {
                        return None;
                    }
                    let effort = effort.filter(|_| self.keeps(Feature::EffortMessages));
                    if clear_at.is_some() || effort.is_some() {
                        adapted.push(ContentBlock::MessageOptions { clear_at, effort });
                    }
                }
                ContentBlock::ToolAddition { .. } | ContentBlock::ToolRemoval { .. }
                    if !self.keeps(Feature::InlineTools) => {}
                block => adapted.push(block),
            }
        }
        (!adapted.is_empty()).then(|| system_wire(&adapted))
    }
}

/// The element of `messages` that a system message of the history is: its blocks, and what its
/// options say as the fields of the message (`clear_at`, `output_config`).
pub(crate) fn system_wire(blocks: &[ContentBlock]) -> Value {
    let mut content = Vec::new();
    let mut message = json!({ "role": "system" });
    for block in blocks {
        match block {
            ContentBlock::MessageOptions { clear_at, effort } => {
                if let Some(clear_at) = clear_at {
                    message["clear_at"] = json!(clear_at);
                }
                if let Some(effort) = effort {
                    message["output_config"] = json!({ "effort": effort });
                }
            }
            block => content.push(json!(block)),
        }
    }
    message["content"] = Value::Array(content);
    message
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
