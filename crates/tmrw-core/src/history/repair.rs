//! Makes a journaled conversation valid for the API when it is read back (ADR 0003).
//!
//! A process killed at the wrong moment leaves a journal that the API would refuse: a `tool_use`
//! with no `tool_result`, or a prompt that no answer followed. The journal stays as it was written;
//! the repair is a pure function of the journal, so two resumes of the same session send the same
//! bytes and the cache of the earlier prefix keeps hitting.
//!
//! [`History`] is the one that repairs: it folds the messages from the left, one at a time, so a
//! session adds each new message to what it already holds. The conversation it keeps is valid but
//! for the [`History::closing`] results, which only a request adds:
//! - every `tool_use` gets a `tool_result` in the next user message, an error saying the call was
//!   interrupted when the journal has none (that message is added when nothing follows);
//! - a `tool_result` that answers no `tool_use` of the message before it, or answers twice, goes;
//! - empty text blocks and empty messages go, and consecutive messages of one role are merged, so
//!   the roles alternate.
//!
//! The results of a user message come first, then its other blocks, as the API requires. The
//! interrupted results of a `tool_use` come after the real ones of the same message, so a prompt
//! that follows an interrupted call lands in the same user message, after them.

use std::collections::HashSet;

use tmrw_provider::{ContentBlock, Message, Recorded, Role, SharedMessage, ToolContent};

use super::History;

/// Whether `content` is only system reminders, which hooks and notices write.
fn reminders_only(content: &[ContentBlock]) -> bool {
    !content.is_empty()
        && content.iter().all(|block| {
            matches!(block, ContentBlock::Text { text } if text.starts_with("<system-reminder>"))
        })
}

/// The text Claude Code puts in the error `tool_result` of a tool call that never finished.
pub const INTERRUPTED: &str = "[Request interrupted by user for tool use]";

impl History {
    /// Adds `recorded` to the conversation. A message the repair leaves as it is keeps its bytes,
    /// so the journal and the requests share them.
    pub(super) fn fold(&mut self, recorded: Recorded) {
        let blank = |block: &ContentBlock| matches!(block, ContentBlock::Text { text } if text.trim().is_empty());
        // The options of a message and the tools it offers belong to the system role.
        let system = recorded.role() == Role::System;
        let Some(recorded) =
            recorded.without(|block| blank(block) || !system && block.is_system_only())
        else {
            return;
        };
        // What hooks and notices tell the model comes as system reminders: no prompt of the person.
        if recorded.role() == Role::User
            && !recorded.shared().has_tool_results()
            && !reminders_only(&recorded.message().content)
        {
            self.note_prompt();
        }
        let pending = self.pending();
        match recorded.role() {
            Role::Assistant => {
                match self.transcript.last() {
                    // The conversation starts with the user.
                    None => return,
                    Some(last) if last.role() == Role::Assistant && pending.is_empty() => {
                        let joined = last.joined(recorded.shared());
                        self.replace_last(joined);
                        if recorded.shared().has_summary() {
                            self.noticed = None;
                        }
                        return;
                    }
                    Some(_) => {}
                }
                if !pending.is_empty() {
                    self.push(interrupted(&pending));
                }
                if recorded.shared().has_summary() {
                    self.noticed = None;
                }
                self.push(recorded.into_shared());
            }
            Role::System => {
                let Some(last) = self.transcript.last() else {
                    return;
                };
                // Its options come first, once.
                if recorded.shared().options_misplaced() {
                    return;
                }
                // A message with something to say follows a user turn, results included: not an
                // assistant turn, and never between a call and its result.
                if recorded.shared().says_something()
                    && pending.is_empty()
                    && last.role() != Role::User
                {
                    return;
                }
                if !pending.is_empty() {
                    self.push(interrupted(&pending));
                }
                if let Some(effort) = recorded.shared().effort() {
                    self.noticed = Some(effort);
                }
                self.push(recorded.into_shared());
            }
            Role::User if answers_exactly(&recorded.message().content, &pending) => {
                self.append(recorded.into_shared());
            }
            Role::User => {
                let (results, others) = recorded
                    .into_message()
                    .content
                    .into_iter()
                    .partition::<Vec<_>, _>(|block| {
                        matches!(block, ContentBlock::ToolResult { .. })
                    });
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
                let message = Message {
                    role: Role::User,
                    content,
                };
                self.append(SharedMessage::new(&message));
            }
        }
    }

    /// Adds a user message, merged into the last one when it is a user message too.
    fn append(&mut self, message: SharedMessage) {
        match self.transcript.last() {
            Some(last) if last.role() == message.role() => {
                let joined = last.joined(&message);
                self.replace_last(joined);
            }
            _ => self.push(message),
        }
    }

    /// The interrupted results that close a conversation ending on unanswered calls.
    pub(super) fn closing(&self) -> Option<SharedMessage> {
        let pending = self.pending();
        (!pending.is_empty()).then(|| interrupted(&pending))
    }

    /// The ids of the calls of the last message, when it is an assistant message: the calls the
    /// conversation ends on with no result, those an interrupt cut.
    pub(crate) fn pending(&self) -> Vec<String> {
        self.transcript
            .last()
            .filter(|message| message.role() == Role::Assistant)
            .into_iter()
            .flat_map(SharedMessage::tool_call_ids)
            .map(str::to_owned)
            .collect()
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

fn interrupted(ids: &[String]) -> SharedMessage {
    SharedMessage::new(&Message {
        role: Role::User,
        content: interrupted_results(ids),
    })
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

    /// `messages` recorded one by one, as a request would send them.
    fn typed(messages: &[Message]) -> Vec<Message> {
        sent(messages).iter().map(SharedMessage::message).collect()
    }

    fn sent(messages: &[Message]) -> Vec<SharedMessage> {
        let mut history = History::default();
        for message in messages {
            history.record(message.clone());
        }
        history.request().iter().cloned().collect()
    }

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
        assert_eq!(typed(&valid), valid);
        let shared: Vec<SharedMessage> = valid.iter().map(SharedMessage::new).collect();
        assert_eq!(sent(&valid), shared, "the bytes are those of the messages");
    }

    #[test]
    fn a_call_cut_at_the_end_gets_an_interrupted_result() {
        let history = vec![text(Role::User, "go"), calls(&["a"])];
        let repaired = typed(&history);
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
        let repaired = typed(&history);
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
        let before = typed(&cut_short);
        let after = typed(&grown);
        assert_eq!(after[..2], before[..2]);
        assert_eq!(after[2].content[0], before[2].content[0]);
        assert_eq!(typed(&grown), after);
    }

    #[test]
    fn only_the_missing_results_are_added() {
        let history = vec![
            text(Role::User, "go"),
            calls(&["a", "b"]),
            results(&["b"]),
            text(Role::Assistant, "done"),
        ];
        let repaired = typed(&history);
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
        let repaired = typed(&history);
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
        let repaired = typed(&history);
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
        let repaired = typed(&history);
        assert_eq!(repaired.len(), 4);
        assert_eq!(repaired[2].content, vec![cut("a")]);
        assert_eq!(repaired[3].role, Role::Assistant);
    }
}
