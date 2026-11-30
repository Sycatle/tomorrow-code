//! The edits of the projection (ADR 0007): the masking of the old tool outputs and the
//! compaction. Both rewrite the conversation a session holds and nothing of the journal, and a
//! resume applies the same [`History::apply`] to the rows it reads, so it gets the same
//! conversation by construction.
//!
//! A rewrite costs the length of the conversation and breaks the cache from the first message it
//! changes: a session makes one when it frees enough to be worth it, not at each message.

use tmrw_context::{Instructions, continuation, masked_output};
use tmrw_provider::{ContentBlock, Message, Recorded, Role, SharedMessage, ToolContent};

use super::{History, size};
use crate::ContextEdit;

/// The most recent tool results that masking leaves alone: the model is working with them.
const KEPT_RESULTS: usize = 3;
/// The text outputs below this are not worth a stub.
const MASKABLE_BYTES: usize = 1024;
/// The complete recent turns a manual compaction keeps, at most.
const KEPT_TURNS: usize = 2;

/// What masking now would do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct MaskPlan {
    /// The messages before this position are masked.
    pub(crate) upto: usize,
    /// The bytes it frees.
    pub(crate) freed: u64,
}

impl History {
    /// Makes `edit` to the conversation.
    pub(crate) fn apply(&mut self, edit: &ContextEdit) {
        match edit {
            ContextEdit::Mask { upto } => {
                let masking = self.masking(*upto);
                self.replace_all(masking.messages);
            }
            ContextEdit::Compact { summary, kept, .. } => self.compact(summary, *kept),
            ContextEdit::Opaque { blocks, kept, .. } => self.compact_opaque(blocks, *kept),
        }
    }

    /// The masking of the outputs before the last [`KEPT_RESULTS`] results, when there is
    /// something to mask.
    pub(crate) fn mask_plan(&self) -> Option<MaskPlan> {
        let messages = self.transcript.messages();
        let mut seen = 0;
        let upto = messages
            .iter()
            .enumerate()
            .rev()
            .find_map(|(at, message)| {
                seen += results(message).map_or(0, |blocks| blocks.len());
                (seen >= KEPT_RESULTS).then_some(at)
            })?;
        let freed = masked(&messages, upto).freed;
        (freed > 0).then_some(MaskPlan { upto, freed })
    }

    /// How many of the last messages a compaction keeps as they are: up to [`KEPT_TURNS`]
    /// complete turns that weigh `budget` bytes together. None when the conversation does not end
    /// on a finished answer, as it does in the middle of a turn, or when no turn but the first fits.
    pub(crate) fn kept_tail(&self, budget: u64) -> usize {
        let messages = self.transcript.messages();
        if !messages
            .last()
            .is_some_and(|last| last.role() == Role::Assistant && !last.calls_tools())
        {
            return 0;
        }
        let (mut kept, mut weight, mut turns) = (0, 0, 0);
        for (at, message) in messages.iter().enumerate().rev() {
            weight += size(message);
            // The first message is where the project context is: it stays whole as the head.
            if at == 0 || message.role() != Role::User || has_results(message) {
                continue;
            }
            if weight > budget {
                break;
            }
            kept = messages.len() - at;
            turns += 1;
            if turns == KEPT_TURNS {
                break;
            }
        }
        kept
    }

    /// The conversation as the summary begins it: the project context if the first message has
    /// it, the message that resumes from `summary`, then the last `kept` messages.
    pub(crate) fn compact(&mut self, summary: &str, kept: usize) {
        let messages = self.transcript.messages();
        let tail = &messages[messages.len() - kept.min(messages.len())..];
        let mut next = History::default();
        if let Some(head) = messages.first().and_then(context_block) {
            next.record(Message {
                role: Role::User,
                content: vec![head],
            });
        }
        next.record(Message {
            role: Role::User,
            content: vec![ContentBlock::Text {
                text: continuation(summary),
            }],
        });
        for message in tail {
            next.fold(Recorded::new(message.message()));
        }
        *self = next;
    }

    /// The conversation as the provider's compaction begins it: the project context if the first
    /// message has it, the message that holds `items`, then the last `kept` messages from what
    /// follows the items they hold.
    pub(crate) fn compact_opaque(&mut self, items: &[ContentBlock], kept: usize) {
        let messages = self.transcript.messages();
        let tail = &messages[messages.len() - kept.min(messages.len())..];
        let mut next = History::default();
        if let Some(head) = messages.first().and_then(context_block) {
            next.record(Message {
                role: Role::User,
                content: vec![head],
            });
        }
        next.record(Message {
            role: Role::User,
            content: items.to_vec(),
        });
        for message in tail {
            let Message { role, mut content } = message.message();
            if let Some(last) = content.iter().rposition(ContentBlock::is_compaction) {
                content.drain(..=last);
            }
            if !content.is_empty() {
                next.fold(Recorded::new(Message { role, content }));
            }
        }
        *self = next;
    }

    fn masking(&self, upto: usize) -> Masking {
        masked(&self.transcript.messages(), upto)
    }

    fn replace_all(&mut self, messages: Vec<SharedMessage>) {
        self.bytes = messages.iter().map(size).sum();
        self.transcript = messages.into();
    }
}

struct Masking {
    messages: Vec<SharedMessage>,
    freed: u64,
}

/// `messages` with the big text outputs before `upto` replaced by their stub.
fn masked(messages: &[SharedMessage], upto: usize) -> Masking {
    let mut out = Vec::with_capacity(messages.len());
    let mut freed = 0;
    for (at, message) in messages.iter().enumerate() {
        // Only the messages before `upto` are read; the others are kept as they are.
        let Some(mut blocks) = (at < upto).then(|| results(message)).flatten() else {
            out.push(message.clone());
            continue;
        };
        let before = size(message);
        let mut changed = false;
        for block in &mut blocks {
            let ContentBlock::ToolResult {
                tool_use_id,
                content: ToolContent::Text(text),
                ..
            } = block
            else {
                continue;
            };
            if text.len() < MASKABLE_BYTES {
                continue;
            }
            let tool = at
                .checked_sub(1)
                .and_then(|prev| call_name(&messages[prev], tool_use_id))
                .unwrap_or_else(|| "a tool".into());
            *text = masked_output(&tool, tool_use_id, text.len());
            changed = true;
        }
        if !changed {
            out.push(message.clone());
            continue;
        }
        let rebuilt = SharedMessage::new(&Message {
            role: Role::User,
            content: message
                .message()
                .content
                .into_iter()
                .map(|block| match block {
                    ContentBlock::ToolResult { .. } => blocks.remove(0),
                    other => other,
                })
                .collect(),
        });
        freed += before.saturating_sub(size(&rebuilt));
        out.push(rebuilt);
    }
    Masking {
        messages: out,
        freed,
    }
}

/// The tool results of a user message, in order: none for any other message.
fn results(message: &SharedMessage) -> Option<Vec<ContentBlock>> {
    has_results(message).then(|| {
        message
            .message()
            .content
            .into_iter()
            .filter(|block| matches!(block, ContentBlock::ToolResult { .. }))
            .collect()
    })
}

/// Whether the message is a user message with a `tool_result` block.
fn has_results(message: &SharedMessage) -> bool {
    message.role() == Role::User && message.has_tool_results()
}

/// The name of the tool of the call `id` in `message`, an assistant message.
fn call_name(message: &SharedMessage, id: &str) -> Option<String> {
    message.tool_call_ids().any(|call| call == id).then(|| {
        message
            .message()
            .content
            .into_iter()
            .find_map(|block| match block {
                ContentBlock::ToolUse { id: call, name, .. } if call == id => Some(name),
                _ => None,
            })
            .unwrap_or_default()
    })
}

/// The block of project context that opens the first user message, if there is one.
fn context_block(first: &SharedMessage) -> Option<ContentBlock> {
    (first.role() == Role::User)
        .then(|| first.message().content.into_iter().next())
        .flatten()
        .filter(
            |block| matches!(block, ContentBlock::Text { text } if Instructions::is_context(text)),
        )
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::CompactTrigger;

    fn text(role: Role, text: &str) -> Message {
        Message {
            role,
            content: vec![ContentBlock::Text { text: text.into() }],
        }
    }

    fn call(id: &str, tool: &str) -> Message {
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::ToolUse {
                id: id.into(),
                name: tool.into(),
                input: json!({}),
            }],
        }
    }

    fn result(id: &str, output: &str) -> Message {
        Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: id.into(),
                content: ToolContent::Text(output.into()),
                is_error: false,
            }],
        }
    }

    /// A user prompt, then `calls` rounds of a call and its output of `big` bytes, then an answer.
    fn session(calls: usize, big: usize) -> History {
        let mut history = History::default();
        history.record(text(Role::User, "go"));
        for at in 0..calls {
            history.record(call(&format!("c{at}"), "Read"));
            history.record(result(&format!("c{at}"), &"x".repeat(big)));
        }
        history.record(text(Role::Assistant, "done"));
        history
    }

    fn outputs(history: &History) -> Vec<String> {
        history
            .request()
            .messages()
            .iter()
            .filter(|message| has_results(message))
            .flat_map(|message| {
                message
                    .message()
                    .content
                    .into_iter()
                    .filter_map(|block| match block {
                        ContentBlock::ToolResult {
                            content: ToolContent::Text(text),
                            ..
                        } => Some(text),
                        _ => None,
                    })
            })
            .collect()
    }

    #[test]
    fn masking_leaves_the_last_three_results_and_names_the_calls() {
        let mut history = session(6, 4_000);
        let before = history.bytes();
        let plan = history.mask_plan().expect("something to mask");
        history.apply(&ContextEdit::Mask { upto: plan.upto });

        let outputs = outputs(&history);
        assert!(outputs[..3].iter().all(|text| text.contains("masked")));
        assert!(outputs[0].contains("Read") && outputs[0].contains("c0"));
        assert!(outputs[3..].iter().all(|text| text.len() == 4_000));
        assert_eq!(history.bytes(), before - plan.freed);
    }

    #[test]
    fn small_outputs_and_few_results_are_left_alone() {
        assert!(session(2, 4_000).mask_plan().is_none());
        assert!(session(8, 100).mask_plan().is_none());
    }

    #[test]
    fn masking_is_idempotent() {
        let mut history = session(6, 4_000);
        let plan = history.mask_plan().unwrap();
        history.apply(&ContextEdit::Mask { upto: plan.upto });
        assert!(history.mask_plan().is_none());
    }

    #[test]
    fn a_result_with_blocks_is_not_masked() {
        let mut history = session(5, 4_000);
        history.record(call("ref", "ToolSearch"));
        history.record(Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: "ref".into(),
                content: ToolContent::Blocks(vec![]),
                is_error: false,
            }],
        });
        history.record(text(Role::Assistant, "ok"));
        let plan = history.mask_plan().unwrap();
        history.apply(&ContextEdit::Mask { upto: plan.upto });
        assert!(
            history
                .request()
                .messages()
                .iter()
                .any(|message| message.content_json().contains("\"content\":[]"))
        );
    }

    fn compacted(history: &mut History, kept: usize) {
        history.apply(&ContextEdit::Compact {
            summary: "the summary".into(),
            kept,
            trigger: CompactTrigger::Manual,
            tokens_before: 0,
            tokens_after: 0,
        });
    }

    #[test]
    fn a_compaction_replaces_the_conversation_by_the_summary() {
        let mut history = session(3, 100);
        compacted(&mut history, 0);
        let sent = history.request().messages();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].role(), Role::User);
        assert!(sent[0].content_json().contains("the summary"));
        assert_eq!(
            history.bytes(),
            sent.iter().map(size).sum::<u64>(),
            "the size follows"
        );
    }

    #[test]
    fn a_compaction_keeps_the_project_context_as_the_first_block() {
        let mut history = History::default();
        let context = "<system-reminder>\nAs you answer the user's questions, you can use the \
                       following context:\n# claudeMd\nrules\n</system-reminder>";
        history.record(Message {
            role: Role::User,
            content: vec![
                ContentBlock::Text {
                    text: context.into(),
                },
                ContentBlock::Text {
                    text: "first prompt".into(),
                },
            ],
        });
        history.record(text(Role::Assistant, "answer"));
        compacted(&mut history, 0);
        let sent = history.request().messages();
        assert_eq!(sent.len(), 1);
        let content = sent[0].message().content;
        assert_eq!(content.len(), 2);
        assert_eq!(
            content[0],
            ContentBlock::Text {
                text: context.into()
            }
        );
        assert!(!sent[0].content_json().contains("first prompt"));
    }

    #[test]
    fn the_tail_is_the_recent_complete_turns_that_fit() {
        let mut history = History::default();
        for turn in 0..4 {
            history.record(text(Role::User, &format!("prompt {turn}")));
            history.record(call(&format!("c{turn}"), "Bash"));
            history.record(result(&format!("c{turn}"), "out"));
            history.record(text(Role::Assistant, &format!("answer {turn}")));
        }
        assert_eq!(history.kept_tail(u64::MAX), 8, "two turns of four messages");
        assert_eq!(history.kept_tail(0), 0);
        compacted(&mut history, 8);
        let sent = history.request().messages();
        assert!(sent[0].content_json().contains("the summary"));
        assert!(
            sent[0].content_json().contains("prompt 2"),
            "the prompt joins it"
        );
        assert_eq!(sent.len(), 8, "the first of the eight messages is joined");
    }

    fn item(body: &str) -> ContentBlock {
        ContentBlock::Thinking {
            thinking: String::new(),
            signature: format!("openai-compaction:{body}"),
        }
    }

    fn compacted_by_the_provider(history: &mut History, blocks: Vec<ContentBlock>, kept: usize) {
        history.apply(&ContextEdit::Opaque {
            blocks,
            kept,
            trigger: CompactTrigger::Auto,
            tokens_before: 0,
            tokens_after: 0,
        });
    }

    #[test]
    fn the_items_of_a_provider_compaction_replace_the_conversation_and_keep_the_context() {
        let mut history = History::default();
        let context = "<system-reminder>\nAs you answer the user's questions, you can use the \
                       following context:\n# claudeMd\nrules\n</system-reminder>";
        history.record(Message {
            role: Role::User,
            content: vec![
                ContentBlock::Text {
                    text: context.into(),
                },
                ContentBlock::Text {
                    text: "first prompt".into(),
                },
            ],
        });
        history.record(text(Role::Assistant, "answer"));
        compacted_by_the_provider(&mut history, vec![item("a"), item("b")], 0);

        // The context and the items are consecutive user blocks: one message.
        let sent = history.request().messages();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].role(), Role::User);
        let content = sent[0].message().content;
        assert!(matches!(&content[0], ContentBlock::Text { text } if text == context));
        assert_eq!(content[1..], [item("a"), item("b")]);
        assert!(!sent[0].content_json().contains("first prompt"));
        assert_eq!(history.bytes(), sent.iter().map(size).sum::<u64>());
    }

    #[test]
    fn the_message_that_carries_the_compaction_goes_on_after_its_items() {
        let mut history = session(2, 100);
        history.record(text(Role::User, "next"));
        // The reply of a call that compacted: the item, the reasoning after it, then the answer.
        let reasoning = ContentBlock::Thinking {
            thinking: String::new(),
            signature: "openai-reasoning:r".into(),
        };
        history.record(Message {
            role: Role::Assistant,
            content: vec![
                item("a"),
                reasoning.clone(),
                ContentBlock::Text { text: "ok".into() },
            ],
        });
        compacted_by_the_provider(&mut history, vec![item("a")], 1);

        let sent = history.request().messages();
        assert_eq!(sent.len(), 2, "the items, then what the model said");
        assert_eq!(sent[0].message().content, vec![item("a")]);
        let content = sent[1].message().content;
        assert_eq!(content.len(), 2, "the item itself is not repeated");
        assert_eq!(content[0], reasoning, "the reasoning after it is kept");
    }

    #[test]
    fn a_message_that_held_only_the_item_leaves_nothing_after_it() {
        let mut history = session(1, 100);
        history.record(Message {
            role: Role::Assistant,
            content: vec![item("a")],
        });
        compacted_by_the_provider(&mut history, vec![item("a")], 1);
        assert_eq!(history.request().messages().len(), 1);
    }

    #[test]
    fn nothing_is_kept_in_the_middle_of_a_turn_or_of_the_first_one() {
        let mut history = session(2, 100);
        history.record(text(Role::User, "next"));
        assert_eq!(history.kept_tail(u64::MAX), 0);
        assert_eq!(
            session(2, 100).kept_tail(u64::MAX),
            0,
            "the first turn is the head"
        );
    }
}
