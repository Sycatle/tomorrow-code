//! The edits of the projection (ADR 0007): the masking of the old tool outputs and the
//! compaction. Both rewrite the conversation a session holds and nothing of the journal, and a
//! resume applies the same [`History::apply`] to the rows it reads, so it gets the same
//! conversation by construction.
//!
//! A rewrite costs the length of the conversation and breaks the cache from the first message it
//! changes: a session makes one when it frees enough to be worth it, not at each message.

use tmrw_context::{
    AgentRole, Environment, Instructions, continuation, masked_output, superseded_output,
};
use tmrw_provider::{ContentBlock, Message, Recorded, Role, SharedMessage, ToolContent};

use super::chapters::StaleAbandon;
use super::{History, size};
use crate::{ContextEdit, MaskCandidate};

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
    /// The bytes from the first message it changes to the end: what the request writes to the
    /// cache again, the cache being a prefix.
    pub(crate) tail: u64,
}

impl History {
    /// Makes `edit` to the conversation.
    ///
    /// # Errors
    /// A `ChapterAbandon` of a chapter that cannot be abandoned: the conversation is unchanged.
    pub(crate) fn apply(&mut self, edit: &ContextEdit) -> Result<(), StaleAbandon> {
        match edit {
            ContextEdit::Mask { upto, keep } => {
                let masking = self.masking(*upto, keep);
                self.replace_all(masking.messages);
            }
            ContextEdit::Compact { summary, kept, .. } => self.compact(summary, *kept),
            ContextEdit::Opaque { blocks, kept, .. } => self.compact_opaque(blocks, *kept),
            ContextEdit::Pin { text } => self.facts.pin(text),
            ContextEdit::Chapter {
                summary, blocks, ..
            } => self.open_chapter(summary, blocks),
            ContextEdit::ChapterAbandon { chapter } => return self.restore_chapter(*chapter),
            ContextEdit::Rewind { keep } => {
                let mut messages = self.transcript.messages();
                messages.truncate(*keep);
                self.replace_all(messages);
            }
        }
        Ok(())
    }

    /// The prompts of the person in the conversation as it stands, with their position: the user
    /// messages that carry text and no tool result, the project context left out.
    pub(crate) fn prompts(&self) -> Vec<(usize, String)> {
        let messages = self.transcript.messages();
        messages
            .iter()
            .enumerate()
            .filter(|(_, message)| message.role() == Role::User && !has_results(message))
            .filter_map(|(at, message)| {
                let opening = if at == 0 {
                    opening_blocks(message).len()
                } else {
                    0
                };
                let text = message
                    .message()
                    .content
                    .into_iter()
                    .skip(opening)
                    .filter_map(|block| match block {
                        ContentBlock::Text { text, .. }
                            if !text.starts_with("<system-reminder>") =>
                        {
                            Some(text)
                        }
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                (!text.trim().is_empty()).then_some((at, text))
            })
            .collect()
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
        let masking = masked(&messages, upto, &[]);
        let first = masking.first_changed?;
        let tail = messages[first..].iter().map(size).sum();
        (masking.freed > 0).then_some(MaskPlan {
            upto,
            freed: masking.freed,
            tail,
        })
    }

    /// The outputs before `upto` a masking would replace, for the Router to say which are worth
    /// keeping.
    pub(crate) fn mask_candidates(&self, upto: usize) -> Vec<MaskCandidate> {
        let messages = self.transcript.messages();
        let mut found = Vec::new();
        for (at, message) in messages.iter().enumerate().take(upto) {
            for block in results(message).into_iter().flatten() {
                let ContentBlock::ToolResult {
                    tool_use_id,
                    content,
                    ..
                } = block
                else {
                    continue;
                };
                let text = content.text();
                if text.len() < MASKABLE_BYTES {
                    continue;
                }
                found.push(MaskCandidate {
                    tool: at
                        .checked_sub(1)
                        .and_then(|prev| call_name(&messages[prev], &tool_use_id))
                        .unwrap_or_default(),
                    bytes: text.len(),
                    head: text.chars().take(160).collect(),
                    tool_use_id,
                });
            }
        }
        found
    }

    /// The bytes of what a compaction keeps whatever the summary says: the project context and
    /// the facts, as they are now.
    pub(crate) fn carried_bytes(&self) -> u64 {
        let head = self.transcript.first().map_or(0, |first| {
            opening_blocks(first)
                .iter()
                .map(|block| match block {
                    ContentBlock::Text { text, .. } => text.len() as u64,
                    _ => 0,
                })
                .sum()
        });
        head + self
            .facts
            .carried()
            .map(|block| block.len() as u64)
            .sum::<u64>()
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
        let split = messages.len() - kept.min(messages.len());
        // The messages that go are read for the facts before they do.
        self.facts.absorb(&messages[..split]);
        let mut next = History {
            facts: std::mem::take(&mut self.facts),
            opened: self.opened,
            ..History::default()
        };
        let head = messages.first().map(opening_blocks).unwrap_or_default();
        if !head.is_empty() {
            next.record(Message {
                role: Role::User,
                content: head,
            });
        }
        let mut resumed = vec![ContentBlock::text(continuation(summary))];
        resumed.extend(next.facts.carried().map(ContentBlock::text));
        next.record(Message {
            role: Role::User,
            content: resumed,
        });
        for message in within_image_budget(without_old_reads(&messages[split..])) {
            next.fold(Recorded::new(message.message()));
        }
        *self = next;
    }

    /// The conversation as the provider's compaction begins it: the project context if the first
    /// message has it, the message that holds `items`, then the last `kept` messages from what
    /// follows the items they hold.
    pub(crate) fn compact_opaque(&mut self, items: &[ContentBlock], kept: usize) {
        let messages = self.transcript.messages();
        let split = messages.len() - kept.min(messages.len());
        let tail = &messages[split..];
        // The messages that go are read for the facts before they do, as for a summary.
        self.facts.absorb(&messages[..split]);
        let mut next = History {
            facts: std::mem::take(&mut self.facts),
            opened: self.opened,
            ..History::default()
        };
        let head = messages.first().map(opening_blocks).unwrap_or_default();
        if !head.is_empty() {
            next.record(Message {
                role: Role::User,
                content: head,
            });
        }
        let mut resumed = items.to_vec();
        resumed.extend(next.facts.carried().map(ContentBlock::text));
        next.record(Message {
            role: Role::User,
            content: resumed,
        });
        for message in within_image_budget(without_old_reads(tail)) {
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

    fn masking(&self, upto: usize, keep: &[String]) -> Masking {
        masked(&self.transcript.messages(), upto, keep)
    }

    fn replace_all(&mut self, messages: Vec<SharedMessage>) {
        let view = messages
            .iter()
            .rposition(SharedMessage::has_summary)
            .unwrap_or(0);
        self.bytes = messages[view..].iter().map(size).sum();
        self.transcript = messages.into();
    }
}

struct Masking {
    messages: Vec<SharedMessage>,
    freed: u64,
    /// The first message that changes.
    first_changed: Option<usize>,
}

/// `messages` with the big text outputs before `upto` replaced by their stub.
fn masked(messages: &[SharedMessage], upto: usize, keep: &[String]) -> Masking {
    let mut out = Vec::with_capacity(messages.len());
    let mut freed = 0;
    let mut first_changed = None;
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
                content,
                ..
            } = block
            else {
                continue;
            };
            if keep.contains(tool_use_id) {
                continue;
            }
            // Text that is worth a stub, or images and PDFs, which weigh in every request and
            // count against the images a request may hold.
            let bytes = match &*content {
                ToolContent::Text(text) if text.len() >= MASKABLE_BYTES => text.len(),
                ToolContent::Blocks(_) if content.has_media() => {
                    serde_json::to_string(&*content).map_or(0, |json| json.len())
                }
                _ => continue,
            };
            let tool = at
                .checked_sub(1)
                .and_then(|prev| call_name(&messages[prev], tool_use_id))
                .unwrap_or_else(|| "a tool".into());
            *content = ToolContent::Text(masked_output(&tool, tool_use_id, bytes));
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
        first_changed.get_or_insert(at);
        out.push(rebuilt);
    }
    Masking {
        messages: out,
        freed,
        first_changed,
    }
}

/// `messages` with the outputs of `Read` calls replaced by a stub when the file is read again or
/// changed by a later call: only the latest version stays. The journal keeps them.
fn without_old_reads(messages: &[SharedMessage]) -> Vec<SharedMessage> {
    let path_of = |input: &serde_json::Value| {
        ["file_path", "notebook_path"]
            .iter()
            .find_map(|key| input.get(key).and_then(serde_json::Value::as_str))
            .map(str::to_owned)
    };
    let mut reads: Vec<(String, String, usize)> = Vec::new();
    let mut touched: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    let mut order = 0;
    for message in messages.iter().filter(|m| m.role() == Role::Assistant) {
        for block in message.message().content {
            let ContentBlock::ToolUse {
                id, name, input, ..
            } = block
            else {
                continue;
            };
            let Some(path) = path_of(&input) else {
                continue;
            };
            order += 1;
            match name.as_str() {
                "Read" if !path.starts_with("output:") => reads.push((id, path.clone(), order)),
                "Read" => continue,
                "Edit" | "MultiEdit" | "NotebookEdit" | "Write" => {}
                _ => continue,
            }
            touched.insert(path, order);
        }
    }
    let old: std::collections::HashSet<String> = reads
        .into_iter()
        .filter(|(_, path, at)| touched.get(path).is_some_and(|last| last > at))
        .map(|(id, _, _)| id)
        .collect();
    if old.is_empty() {
        return messages.to_vec();
    }
    messages
        .iter()
        .map(|message| {
            if !has_results(message) {
                return message.clone();
            }
            let mut changed = false;
            let mut content = message.message().content;
            for block in &mut content {
                if let ContentBlock::ToolResult {
                    tool_use_id,
                    content,
                    ..
                } = block
                    && old.contains(tool_use_id.as_str())
                    && let ToolContent::Text(text) = &*content
                {
                    *content = ToolContent::Text(superseded_output(tool_use_id, text.len()));
                    changed = true;
                }
            }
            if changed {
                SharedMessage::new(&Message {
                    role: Role::User,
                    content,
                })
            } else {
                message.clone()
            }
        })
        .collect()
}

/// The images a compaction leaves in the messages it keeps.
const COMPACTION_IMAGES: u64 = 5;

/// `messages` with the images and PDFs of tool results stubbed but the most recent
/// [`COMPACTION_IMAGES`]: the tail a compaction keeps does not bring a request's images back.
fn within_image_budget(messages: Vec<SharedMessage>) -> Vec<SharedMessage> {
    let mut seen = 0;
    let mut out = messages;
    for message in out.iter_mut().rev() {
        let count = message.image_count();
        seen += count;
        if count == 0 || seen <= COMPACTION_IMAGES || !has_results(message) {
            continue;
        }
        let mut content = message.message().content;
        for block in &mut content {
            if let ContentBlock::ToolResult {
                tool_use_id,
                content,
                ..
            } = block
                && content.has_media()
            {
                let bytes = serde_json::to_string(&*content).map_or(0, |json| json.len());
                *content = ToolContent::Text(masked_output("a tool", tool_use_id, bytes));
            }
        }
        *message = SharedMessage::new(&Message {
            role: Role::User,
            content,
        });
    }
    out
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

/// The blocks that open the first user message: the project context, the environment and the
/// role of a subagent, those of them it has.
fn opening_blocks(first: &SharedMessage) -> Vec<ContentBlock> {
    if first.role() != Role::User {
        return Vec::new();
    }
    first
        .message()
        .content
        .into_iter()
        .take_while(|block| {
            matches!(block, ContentBlock::Text { text, .. }
                if Instructions::is_context(text)
                    || Environment::is_environment(text)
                    || AgentRole::is_role(text))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::CompactTrigger;

    fn text(role: Role, text: &str) -> Message {
        Message {
            role,
            content: vec![ContentBlock::text(text)],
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
        history
            .apply(&ContextEdit::Mask {
                upto: plan.upto,
                keep: Vec::new(),
            })
            .unwrap();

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
        history
            .apply(&ContextEdit::Mask {
                upto: plan.upto,
                keep: Vec::new(),
            })
            .unwrap();
        assert!(history.mask_plan().is_none());
    }

    #[test]
    fn an_old_image_is_masked_like_a_long_output() {
        let mut history = History::default();
        history.record(text(Role::User, "look"));
        history.record(call("img", "Read"));
        history.record(Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: "img".into(),
                content: ToolContent::Blocks(vec![tmrw_provider::ResultBlock::Image {
                    source: tmrw_provider::ImageSource::base64("image/png", b"png"),
                }]),
                is_error: false,
            }],
        });
        for at in 0..3 {
            history.record(call(&format!("c{at}"), "Bash"));
            history.record(result(&format!("c{at}"), "short"));
        }
        assert_eq!(history.image_count(), 1);
        let plan = history.mask_plan().unwrap();
        history
            .apply(&ContextEdit::Mask {
                upto: plan.upto,
                keep: Vec::new(),
            })
            .unwrap();
        assert_eq!(history.image_count(), 0);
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
        history
            .apply(&ContextEdit::Mask {
                upto: plan.upto,
                keep: Vec::new(),
            })
            .unwrap();
        assert!(
            history
                .request()
                .messages()
                .iter()
                .any(|message| message.content_json().contains("\"content\":[]"))
        );
    }

    fn compacted(history: &mut History, kept: usize) {
        history
            .apply(&ContextEdit::Compact {
                summary: "the summary".into(),
                kept,
                trigger: CompactTrigger::Manual,
                tokens_before: 0,
                tokens_after: 0,
            })
            .unwrap();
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
                ContentBlock::text(context),
                ContentBlock::text("first prompt"),
            ],
        });
        history.record(text(Role::Assistant, "answer"));
        compacted(&mut history, 0);
        let sent = history.request().messages();
        assert_eq!(sent.len(), 1);
        let content = sent[0].message().content;
        assert_eq!(content.len(), 2);
        assert_eq!(content[0], ContentBlock::text(context));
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
        history
            .apply(&ContextEdit::Opaque {
                blocks,
                kept,
                trigger: CompactTrigger::Auto,
                tokens_before: 0,
                tokens_after: 0,
            })
            .unwrap();
    }

    #[test]
    fn the_items_of_a_provider_compaction_replace_the_conversation_and_keep_the_context() {
        let mut history = History::default();
        let context = "<system-reminder>\nAs you answer the user's questions, you can use the \
                       following context:\n# claudeMd\nrules\n</system-reminder>";
        history.record(Message {
            role: Role::User,
            content: vec![
                ContentBlock::text(context),
                ContentBlock::text("first prompt"),
            ],
        });
        history.record(text(Role::Assistant, "answer"));
        compacted_by_the_provider(&mut history, vec![item("a"), item("b")], 0);

        // The context and the items are consecutive user blocks: one message.
        let sent = history.request().messages();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].role(), Role::User);
        let content = sent[0].message().content;
        assert!(matches!(&content[0], ContentBlock::Text { text, .. } if text == context));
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
            content: vec![item("a"), reasoning.clone(), ContentBlock::text("ok")],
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

    fn call_with(id: &str, tool: &str, input: serde_json::Value) -> Message {
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::ToolUse {
                id: id.into(),
                name: tool.into(),
                input,
            }],
        }
    }

    #[test]
    fn the_facts_survive_a_compaction_and_the_next_one_and_a_pin() {
        let mut history = History::default();
        history.record(text(Role::User, "go"));
        history.record(call_with("a", "Edit", json!({"file_path": "/src/lib.rs"})));
        history.record(result("a", "edited"));
        history.record(text(Role::Assistant, "done"));
        history
            .apply(&ContextEdit::Pin {
                text: "keep the journal append-only".into(),
            })
            .unwrap();
        compacted(&mut history, 0);

        let sent = history.request().messages();
        assert_eq!(sent.len(), 1);
        let json = sent[0].content_json();
        assert!(json.contains("the summary"), "{json}");
        assert!(json.contains("/src/lib.rs (edited)"), "{json}");
        assert!(json.contains("keep the journal append-only"), "{json}");

        history.record(text(Role::Assistant, "more"));
        history.record(call_with("b", "Read", json!({"file_path": "/src/main.rs"})));
        history.record(result("b", "fn main() {}"));
        compacted(&mut history, 0);
        let json = history.request().messages()[0].content_json().to_owned();
        assert!(
            json.contains("/src/lib.rs (edited)"),
            "the first facts stay"
        );
        assert!(json.contains("/src/main.rs (read)"), "the new ones join");
    }

    #[test]
    fn what_a_compaction_keeps_in_the_tail_is_not_yet_a_fact_it_loses() {
        let mut history = History::default();
        history.record(text(Role::User, "go"));
        history.record(call_with("a", "Read", json!({"file_path": "/kept.rs"})));
        history.record(result("a", "x"));
        history.record(text(Role::Assistant, "done"));
        compacted(&mut history, 3);

        let json = history.request().messages()[0].content_json().to_owned();
        assert!(!json.contains("/kept.rs"), "the tail still says it: {json}");
    }

    #[test]
    fn the_plan_of_a_masking_says_what_the_cache_writes_again() {
        let history = session(6, 4_000);
        let plan = history.mask_plan().unwrap();
        let sizes = history
            .request()
            .messages()
            .iter()
            .map(size)
            .collect::<Vec<_>>();
        // The first output is the third message: everything from it on is written again.
        assert_eq!(plan.tail, sizes[2..].iter().sum::<u64>());
        assert!(plan.tail > plan.freed);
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
