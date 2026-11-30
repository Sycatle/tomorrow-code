//! Makes a journaled conversation valid for the API when it is read back (ADR 0003).
//!
//! A process killed at the wrong moment leaves a journal that the API would refuse: a `tool_use`
//! with no `tool_result`, or a prompt that no answer followed. The journal stays as it was written;
//! the repair is a pure function of the journal, so two resumes of the same session send the same
//! bytes and the cache of the earlier prefix keeps hitting.

use std::collections::HashSet;

use tmrw_provider::{ContentBlock, Message, Role, ToolContent};

/// The text Claude Code puts in the error `tool_result` of a tool call that never finished.
pub const INTERRUPTED: &str = "[Request interrupted by user for tool use]";

/// `messages` made valid, leaving a valid conversation as it is:
/// - every `tool_use` gets a `tool_result` in the next user message, an error saying the call was
///   interrupted when the journal has none (that message is added when nothing follows);
/// - a `tool_result` that answers no `tool_use` of the message before it, or answers twice, goes;
/// - empty text blocks and empty messages go, and consecutive messages of one role are merged, so
///   the roles alternate.
///
/// The results of a user message come first, then its other blocks, as the API requires. The
/// interrupted results of a `tool_use` come after the real ones of the same message, so a prompt
/// that follows an interrupted call lands in the same user message, after them.
pub fn repair(messages: &[Message]) -> Vec<Message> {
    let mut repaired = folded(messages.to_vec());
    if let Some(closing) = closing(&repaired) {
        repaired.push(closing);
    }
    repaired
}

/// [`repair`] without its closing pass. Repair folds the messages from the left, so a session keeps
/// this form and adds each new message with [`fold`]: a request then costs one copy and
/// [`closing`], however long the conversation.
pub(crate) fn folded(messages: Vec<Message>) -> Vec<Message> {
    let mut repaired = Vec::with_capacity(messages.len());
    for message in messages {
        fold(&mut repaired, message);
    }
    repaired
}

/// Adds `message` to a conversation in [`folded`] form.
pub(crate) fn fold(repaired: &mut Vec<Message>, message: Message) {
    let mut blocks = message.content;
    blocks.retain(|block| !matches!(block, ContentBlock::Text { text } if text.trim().is_empty()));
    if blocks.is_empty() {
        return;
    }
    let pending = pending_tool_uses(repaired.last());
    match message.role {
        Role::Assistant => {
            match repaired.last_mut() {
                // The conversation starts with the user.
                None => return,
                Some(last) if last.role == Role::Assistant && pending.is_empty() => {
                    last.content.extend(blocks);
                    return;
                }
                Some(_) => {}
            }
            if !pending.is_empty() {
                repaired.push(interrupted(&pending));
            }
            repaired.push(Message {
                role: Role::Assistant,
                content: blocks,
            });
        }
        Role::User if answers_exactly(&blocks, &pending) => match repaired.last_mut() {
            // Kept as it is: rebuilding the blocks would leave spare capacity in every message.
            Some(last) if last.role == Role::User => last.content.extend(blocks),
            _ => repaired.push(Message {
                role: Role::User,
                content: blocks,
            }),
        },
        Role::User => {
            let (results, others) = blocks
                .into_iter()
                .partition::<Vec<_>, _>(|block| matches!(block, ContentBlock::ToolResult { .. }));
            let mut answered = HashSet::new();
            let mut content = results
                .into_iter()
                .filter(|block| match block {
                    ContentBlock::ToolResult { tool_use_id, .. } => {
                        pending.contains(tool_use_id) && answered.insert(tool_use_id.clone())
                    }
                    _ => false,
                })
                .collect::<Vec<_>>();
            let missing = pending
                .iter()
                .filter(|id| !answered.contains(*id))
                .cloned()
                .collect::<Vec<_>>();
            content.extend(interrupted_results(&missing));
            content.extend(others);
            if content.is_empty() {
                return;
            }
            match repaired.last_mut() {
                Some(last) if last.role == Role::User => last.content.extend(content),
                _ => repaired.push(Message {
                    role: Role::User,
                    content,
                }),
            }
        }
    }
}

/// The results come first, answer every pending call once and nothing else: the slow path would
/// give back the same blocks in the same order.
fn answers_exactly(blocks: &[ContentBlock], pending: &[String]) -> bool {
    fn id(block: &ContentBlock) -> Option<&String> {
        match block {
            ContentBlock::ToolResult { tool_use_id, .. } => Some(tool_use_id),
            _ => None,
        }
    }
    let results = blocks
        .iter()
        .take_while(|block| id(block).is_some())
        .count();
    results == pending.len()
        && blocks[results..].iter().all(|block| id(block).is_none())
        && blocks[..results].iter().enumerate().all(|(at, block)| {
            let answer = id(block).expect("a result");
            pending.contains(answer) && !blocks[..at].iter().any(|seen| id(seen) == Some(answer))
        })
}

/// The interrupted results that close a [`folded`] conversation ending on unanswered calls.
pub(crate) fn closing(repaired: &[Message]) -> Option<Message> {
    let pending = pending_tool_uses(repaired.last());
    (!pending.is_empty()).then(|| interrupted(&pending))
}

/// The ids of the `tool_use` blocks of `last`, when it is an assistant message.
fn pending_tool_uses(last: Option<&Message>) -> Vec<String> {
    last.filter(|message| message.role == Role::Assistant)
        .into_iter()
        .flat_map(|message| &message.content)
        .filter_map(|block| match block {
            ContentBlock::ToolUse { id, .. } => Some(id.clone()),
            _ => None,
        })
        .collect()
}

fn interrupted(ids: &[String]) -> Message {
    Message {
        role: Role::User,
        content: interrupted_results(ids),
    }
}

fn interrupted_results(ids: &[String]) -> Vec<ContentBlock> {
    ids.iter()
        .map(|id| ContentBlock::ToolResult {
            tool_use_id: id.clone(),
            content: ToolContent::Text(INTERRUPTED.into()),
            is_error: true,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn text(role: Role, text: &str) -> Message {
        Message {
            role,
            content: vec![ContentBlock::Text { text: text.into() }],
        }
    }

    fn calls(ids: &[&str]) -> Message {
        Message {
            role: Role::Assistant,
            content: ids
                .iter()
                .map(|id| ContentBlock::ToolUse {
                    id: (*id).into(),
                    name: "Bash".into(),
                    input: json!({}),
                })
                .collect(),
        }
    }

    fn results(ids: &[&str]) -> Message {
        Message {
            role: Role::User,
            content: ids.iter().map(|id| done(id)).collect(),
        }
    }

    fn done(id: &str) -> ContentBlock {
        ContentBlock::ToolResult {
            tool_use_id: id.into(),
            content: ToolContent::Text("ok".into()),
            is_error: false,
        }
    }

    fn cut(id: &str) -> ContentBlock {
        interrupted_results(&[id.to_string()]).remove(0)
    }

    #[test]
    fn a_valid_conversation_is_left_as_it_is() {
        let mut notified = results(&["a", "b"]);
        notified.content.push(ContentBlock::Text {
            text: "background".into(),
        });
        let valid = vec![
            text(Role::User, "go"),
            calls(&["a", "b"]),
            notified,
            text(Role::Assistant, "done"),
            text(Role::User, "more"),
        ];
        assert_eq!(repair(&valid), valid);
    }

    #[test]
    fn a_call_cut_at_the_end_gets_an_interrupted_result() {
        let history = vec![text(Role::User, "go"), calls(&["a"])];
        let repaired = repair(&history);
        assert_eq!(repaired.len(), 3);
        assert_eq!(repaired[2].role, Role::User);
        assert_eq!(repaired[2].content, vec![cut("a")]);
    }

    #[test]
    fn the_next_prompt_joins_the_interrupted_results_in_one_user_message() {
        let history = vec![
            text(Role::User, "go"),
            calls(&["a", "b"]),
            text(Role::User, "continue"),
        ];
        let repaired = repair(&history);
        assert_eq!(repaired.len(), 3);
        assert_eq!(
            repaired[2].content,
            vec![
                cut("a"),
                cut("b"),
                ContentBlock::Text {
                    text: "continue".into()
                }
            ]
        );
    }

    #[test]
    fn the_prefix_does_not_change_when_the_journal_grows() {
        let cut_short = vec![text(Role::User, "go"), calls(&["a"])];
        let grown = [
            cut_short.clone(),
            vec![
                text(Role::User, "continue"),
                text(Role::Assistant, "ok"),
                text(Role::User, "again"),
            ],
        ]
        .concat();
        let before = repair(&cut_short);
        let after = repair(&grown);
        assert_eq!(after[..2], before[..2]);
        assert_eq!(after[2].content[0], before[2].content[0]);
        assert_eq!(repair(&grown), after);
    }

    #[test]
    fn only_the_missing_results_are_added() {
        let history = vec![
            text(Role::User, "go"),
            calls(&["a", "b"]),
            results(&["b"]),
            text(Role::Assistant, "done"),
        ];
        let repaired = repair(&history);
        assert_eq!(repaired[2].content, vec![done("b"), cut("a")]);
        assert_eq!(repaired.len(), 4);
    }

    #[test]
    fn strays_and_repeated_results_go() {
        let mut doubled = results(&["a", "a", "zzz"]);
        doubled.content.push(ContentBlock::Text {
            text: "note".into(),
        });
        let history = vec![
            text(Role::User, "go"),
            calls(&["a"]),
            doubled,
            results(&["a"]),
            text(Role::Assistant, "done"),
        ];
        let repaired = repair(&history);
        assert_eq!(repaired.len(), 4);
        assert_eq!(
            repaired[2].content,
            vec![
                done("a"),
                ContentBlock::Text {
                    text: "note".into()
                }
            ]
        );
    }

    #[test]
    fn empty_messages_go_and_neighbours_of_one_role_merge() {
        let history = vec![
            text(Role::User, "one"),
            text(Role::User, "two"),
            Message {
                role: Role::Assistant,
                content: vec![ContentBlock::Text { text: " ".into() }],
            },
            text(Role::Assistant, "answer"),
            text(Role::Assistant, "more"),
        ];
        let repaired = repair(&history);
        assert_eq!(repaired.len(), 2);
        assert_eq!(repaired[0].content.len(), 2);
        assert_eq!(repaired[1].content.len(), 2);
    }

    #[test]
    fn an_assistant_message_after_an_unanswered_call_gets_its_results_first() {
        let history = vec![
            text(Role::User, "go"),
            calls(&["a"]),
            text(Role::Assistant, "hello"),
        ];
        let repaired = repair(&history);
        assert_eq!(repaired.len(), 4);
        assert_eq!(repaired[2].content, vec![cut("a")]);
        assert_eq!(repaired[3].role, Role::Assistant);
    }
}
