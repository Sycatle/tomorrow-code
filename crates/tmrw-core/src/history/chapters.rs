//! The chapters of a conversation (ADR 0018): a relay summary prepared while the person was away
//! replaces the conversation when they come back after the cache expired, and the conversation
//! before it stays whole in the journal. Until the person sends a second prompt, `/full` can
//! put the full history back: the chapter keeps what it replaced, as handles on the same bytes.

use std::collections::HashSet;
use std::fmt;

use tmrw_provider::{ContentBlock, Effort, Transcript};

use super::History;
use super::facts::PinnedFacts;

/// The longest input of a call the note of `/full` names.
const INPUT_CHARS: usize = 100;

/// What the conversation was before the chapter opened.
struct Before {
    transcript: Transcript,
    bytes: u64,
    facts: PinnedFacts,
    noticed: Option<Effort>,
}

/// The chapter the conversation is in, while it can still be abandoned.
pub(super) struct OpenChapter {
    before: Before,
    /// Its number: the first chapter is the conversation as it began.
    number: u32,
    /// The blocks of the message of the summary, which the prompt of the person joins.
    head_blocks: usize,
    /// The position of that message.
    message: usize,
    /// The prompts of the person since the chapter opened.
    prompts: usize,
}

/// A `ChapterAbandon` that names a chapter the conversation cannot go back from: not the one
/// open, or one a second prompt made final.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StaleAbandon {
    chapter: u32,
}

impl fmt::Display for StaleAbandon {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "chapter {} cannot be abandoned: it is not the one open, or a second prompt made it \
             final",
            self.chapter
        )
    }
}

impl std::error::Error for StaleAbandon {}

/// What `/full` takes back from the chapter it abandons.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Abandoned {
    pub(crate) chapter: u32,
    /// The prompt that opened the chapter, to be asked again over the full history.
    pub(crate) prompt: Vec<ContentBlock>,
    /// The calls the chapter ran and that got a result, as `Name(input)`: the full history does
    /// not hold them.
    pub(crate) executed: Vec<String>,
}

impl History {
    /// The number of the chapter the conversation is in, for the chapters opened so far.
    pub(crate) fn chapter(&self) -> u32 {
        self.opened + 1
    }

    /// Opens a chapter: the conversation becomes the project context, `summary` (`blocks` when
    /// the provider wrote it as opaque items) and the facts, and `/full` can undo it until a
    /// second prompt comes.
    pub(crate) fn open_chapter(&mut self, summary: &str, blocks: &[ContentBlock]) {
        let before = Before {
            transcript: self.transcript.clone(),
            bytes: self.bytes,
            facts: self.facts.clone(),
            noticed: self.noticed,
        };
        let read = format!(
            "The conversation before this one is whole in the journal: read it with Read or Grep \
             on chapter:{}.",
            self.chapter()
        );
        let opened = self.opened + 1;
        if blocks.is_empty() {
            self.compact(&format!("{summary}\n\n{read}"), 0);
        } else {
            let mut items = blocks.to_vec();
            items.push(ContentBlock::Text { text: read });
            self.compact_opaque(&items, 0);
        }
        let message = self.transcript.len() - 1;
        self.opened = opened;
        self.open = Some(OpenChapter {
            before,
            number: opened + 1,
            head_blocks: self
                .transcript
                .last()
                .map_or(0, |last| last.message().content.len()),
            message,
            prompts: 0,
        });
    }

    /// What `/full` would take back, when the chapter can still be abandoned.
    pub(crate) fn abandon_chapter(&self) -> Option<Abandoned> {
        let open = self.open.as_ref()?;
        let messages = self.transcript.messages();
        let prompt = messages
            .get(open.message)?
            .message()
            .content
            .into_iter()
            .skip(open.head_blocks)
            .collect();
        let mut calls = Vec::new();
        let mut answered = HashSet::new();
        for message in &messages[open.message + 1..] {
            for block in message.message().content {
                match block {
                    ContentBlock::ToolUse { id, name, input } => {
                        let input = input.to_string();
                        let shown = match input.char_indices().nth(INPUT_CHARS) {
                            Some((end, _)) => format!("{}...", &input[..end]),
                            None => input,
                        };
                        calls.push((id, format!("{name}({shown})")));
                    }
                    ContentBlock::ToolResult { tool_use_id, .. } => {
                        answered.insert(tool_use_id);
                    }
                    _ => {}
                }
            }
        }
        Some(Abandoned {
            chapter: open.number,
            prompt,
            executed: calls
                .into_iter()
                .filter(|(id, _)| answered.contains(id))
                .map(|(_, call)| call)
                .collect(),
        })
    }

    /// Puts back the conversation as it was before chapter `chapter` opened.
    ///
    /// # Errors
    /// That chapter is not the one open, or a second prompt made it final: the conversation is
    /// left as it is.
    pub(crate) fn restore_chapter(&mut self, chapter: u32) -> Result<(), StaleAbandon> {
        match self.open.take() {
            Some(open) if open.number == chapter => {
                self.transcript = open.before.transcript;
                self.bytes = open.before.bytes;
                self.facts = open.before.facts;
                self.noticed = open.before.noticed;
                self.opened = chapter.saturating_sub(2);
                Ok(())
            }
            other => {
                self.open = other;
                Err(StaleAbandon { chapter })
            }
        }
    }

    /// Counts the prompt of the person that `fold` is adding to the chapter. The second one
    /// makes the chapter final: what it replaced is let go.
    pub(super) fn note_prompt(&mut self) {
        if let Some(open) = &mut self.open {
            open.prompts += 1;
            if open.prompts > 1 {
                self.open = None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use tmrw_provider::{Message, Role, SharedMessage, ToolContent};

    use super::*;
    use crate::{ContextEdit, JournaledEdit, JournaledMessage, SessionId};

    fn text(role: Role, text: &str) -> Message {
        Message {
            role,
            content: vec![ContentBlock::Text { text: text.into() }],
        }
    }

    fn call(id: &str) -> Message {
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::ToolUse {
                id: id.into(),
                name: "Bash".into(),
                input: json!({"command": "ls"}),
            }],
        }
    }

    fn result(id: &str) -> Message {
        Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: id.into(),
                content: ToolContent::Text("ok".into()),
                is_error: false,
            }],
        }
    }

    fn texts(history: &History) -> Vec<String> {
        history
            .request()
            .iter()
            .map(|message| {
                message
                    .message()
                    .content
                    .iter()
                    .map(|block| match block {
                        ContentBlock::Text { text } => text.clone(),
                        other => format!("{other:?}"),
                    })
                    .collect::<Vec<_>>()
                    .join("|")
            })
            .collect()
    }

    fn worked() -> History {
        let mut history = History::default();
        history.record(text(Role::User, "first"));
        history.record(text(Role::Assistant, "answer"));
        history
    }

    #[test]
    fn a_chapter_replaces_the_conversation_and_names_where_the_old_one_is() {
        let mut history = worked();
        history.open_chapter("the summary", &[]);
        history.record(text(Role::User, "next"));

        let sent = texts(&history);
        assert_eq!(sent.len(), 1, "the prompt joins the message of the summary");
        assert!(sent[0].contains("the summary"));
        assert!(sent[0].contains("chapter:1"), "{}", sent[0]);
        assert!(sent[0].ends_with("|next"));
        assert_eq!(history.chapter(), 2);
    }

    #[test]
    fn abandoning_gives_back_the_prompt_and_the_calls_the_chapter_ran() {
        let mut history = worked();
        history.open_chapter("the summary", &[]);
        history.record(text(Role::User, "next"));
        history.record(call("a"));
        history.record(result("a"));

        let abandoned = history.abandon_chapter().expect("one prompt since");
        assert_eq!(abandoned.chapter, 2);
        assert_eq!(
            abandoned.prompt,
            vec![ContentBlock::Text {
                text: "next".into()
            }]
        );
        assert_eq!(
            abandoned.executed,
            vec![r#"Bash({"command":"ls"})"#.to_owned()]
        );

        assert_eq!(history.restore_chapter(2), Ok(()));
        assert_eq!(texts(&history), ["first", "answer"]);
        assert_eq!(history.chapter(), 1);
        assert!(history.abandon_chapter().is_none());
    }

    #[test]
    fn what_hooks_tell_the_model_is_no_second_prompt() {
        let mut history = worked();
        history.open_chapter("the summary", &[]);
        history.record(text(Role::User, "next"));
        history.record(text(
            Role::User,
            "<system-reminder>\nUserPromptSubmit hook additional context: x\n</system-reminder>",
        ));
        history.record(text(Role::Assistant, "done"));
        // A `Stop` hook sends the model back to work.
        history.record(text(
            Role::User,
            "<system-reminder>\nStop hook feedback:\n[check]: run the tests\n</system-reminder>",
        ));
        history.record(text(Role::Assistant, "tested"));

        assert!(history.abandon_chapter().is_some());
        assert_eq!(history.restore_chapter(2), Ok(()));
    }

    #[test]
    fn a_second_prompt_makes_the_chapter_final() {
        let mut history = worked();
        history.open_chapter("the summary", &[]);
        history.record(text(Role::User, "next"));
        history.record(text(Role::Assistant, "done"));
        history.record(text(Role::User, "and then"));

        assert!(history.abandon_chapter().is_none());
        assert_eq!(history.restore_chapter(2), Err(StaleAbandon { chapter: 2 }));
        assert_eq!(history.chapter(), 2);
    }

    #[test]
    fn a_reminder_after_the_prompt_is_no_prompt_and_keeps_the_chapter_open() {
        let mut history = worked();
        history.open_chapter("the summary", &[]);
        history.record(text(Role::User, "next"));
        history.record(text(
            Role::User,
            "<system-reminder>\nPlan mode is active.\n</system-reminder>",
        ));

        assert!(history.abandon_chapter().is_some(), "/full still goes back");
    }

    #[test]
    fn a_compaction_closes_the_chapter() {
        let mut history = worked();
        history.open_chapter("the summary", &[]);
        history.record(text(Role::User, "next"));
        history.compact("another", 0);

        assert!(history.abandon_chapter().is_none());
        assert_eq!(
            history.chapter(),
            2,
            "the count goes on through a compaction"
        );
    }

    #[test]
    fn a_chapter_of_opaque_items_ends_with_the_note() {
        let mut history = worked();
        let items = [ContentBlock::Text {
            text: "item".into(),
        }];
        history.open_chapter("", &items);
        history.record(text(Role::User, "next"));

        let sent = texts(&history);
        assert!(sent[0].starts_with("item|"), "{}", sent[0]);
        assert!(sent[0].contains("chapter:1"));
        assert!(sent[0].ends_with("|next"));
    }

    fn journaled(messages: &[Message]) -> Vec<JournaledMessage> {
        messages
            .iter()
            .map(|message| JournaledMessage {
                role: message.role,
                json: SharedMessage::new(message).content_json().to_owned(),
            })
            .collect()
    }

    fn edit(after_messages: usize, edit: &ContextEdit) -> JournaledEdit {
        JournaledEdit {
            after_messages,
            json: serde_json::to_string(edit).expect("an edit"),
        }
    }

    fn chapter() -> ContextEdit {
        ContextEdit::Chapter {
            summary: "the summary".into(),
            blocks: Vec::new(),
            tokens_before: 100,
            tokens_after: 10,
            decision: None,
        }
    }

    #[test]
    fn a_resume_rebuilds_the_chapter_and_the_abandon() {
        let messages = [
            text(Role::User, "first"),
            text(Role::Assistant, "answer"),
            text(Role::User, "next"),
            text(Role::Assistant, "done"),
        ];
        let session = SessionId("s".into());
        let live = {
            let mut history = History::default();
            history.record(messages[0].clone());
            history.record(messages[1].clone());
            history.open_chapter("the summary", &[]);
            history.record(messages[2].clone());
            history.record(messages[3].clone());
            history
        };

        let resumed = History::open(&session, journaled(&messages), vec![edit(2, &chapter())])
            .expect("it reads");
        assert_eq!(texts(&resumed), texts(&live));
        assert_eq!(resumed.chapter(), 2, "-c goes on in the chapter");
        assert!(resumed.abandon_chapter().is_some());

        let abandoned = History::open(
            &session,
            journaled(&messages),
            vec![
                edit(2, &chapter()),
                edit(4, &ContextEdit::ChapterAbandon { chapter: 2 }),
            ],
        )
        .expect("it reads");
        assert_eq!(texts(&abandoned), ["first", "answer"]);
        assert_eq!(abandoned.chapter(), 1);
    }
}
