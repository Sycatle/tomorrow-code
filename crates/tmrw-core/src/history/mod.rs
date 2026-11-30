//! The conversation a session sends to the model (#58): the journal repaired message by message
//! (ADR 0003, `repair`), kept as the bytes each message was serialized to once.
//!
//! A session adds each message with [`History::record`] and takes a request's messages with
//! [`History::request`]: handles of the shared bytes, however long the conversation, and the
//! results that close it when it ends on unanswered calls.

mod repair;

use std::fmt;

use tmrw_provider::{ContentBlock, Message, Recorded, Role, SharedMessage, Transcript};

use crate::SessionId;
pub use repair::INTERRUPTED;

/// A message as the journal holds it: its role and its blocks as the JSON text it was stored
/// with. Nothing is checked here; [`History::open`] reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JournaledMessage {
    pub role: Role,
    pub json: String,
}

/// A journal message that cannot be read, which stops the session from resuming: dropping it
/// would resume a conversation the user never had.
#[derive(Debug)]
pub struct HistoryError {
    session: String,
    /// Position in the journal of the session, counted from 1.
    rank: usize,
    source: serde_json::Error,
}

impl fmt::Display for HistoryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "session {}: message {} of the journal cannot be read: {}",
            self.session, self.rank, self.source
        )
    }
}

impl std::error::Error for HistoryError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}

/// The journal of a session, read and checked: what [`crate::Core::open`] starts from. A client
/// reads it before it starts anything else, so that a journal it cannot read stops the run first.
#[derive(Default)]
pub struct ResumedHistory(History);

impl ResumedHistory {
    /// The history of `session` from the messages the journal holds for it, in order.
    ///
    /// # Errors
    /// The first message that is not an array of known content blocks.
    pub fn parse(
        session: &SessionId,
        journaled: Vec<JournaledMessage>,
    ) -> Result<Self, HistoryError> {
        History::open(session, journaled).map(Self)
    }

    pub(crate) fn into_history(self) -> History {
        self.0
    }
}

/// A conversation valid for the API but for its closing results, which only a request adds. The
/// journal keeps the messages as they were produced; this is what they make once repaired.
#[derive(Default)]
pub(crate) struct History(Transcript);

impl History {
    /// The history of the messages of `session` as the journal holds them, in order.
    ///
    /// # Errors
    /// The first message that is not an array of known content blocks.
    pub(crate) fn open(
        session: &SessionId,
        journaled: Vec<JournaledMessage>,
    ) -> Result<Self, HistoryError> {
        let mut history = Self::default();
        for (at, row) in journaled.into_iter().enumerate() {
            let recorded = Recorded::parse(row.role, row.json).map_err(|source| HistoryError {
                session: session.0.clone(),
                rank: at + 1,
                source,
            })?;
            history.fold(recorded);
        }
        Ok(history)
    }

    /// Adds `message` and returns its bytes, which the journal writes as they are. A message the
    /// repair leaves as it is keeps them in the history, so both share them.
    pub(crate) fn record(&mut self, message: Message) -> SharedMessage {
        let recorded = Recorded::new(message);
        let shared = recorded.shared().clone();
        self.fold(recorded);
        shared
    }

    /// The messages of a request: the history, then the interrupted results of the calls it ends
    /// on, if any. A handle on the history as it is now, whatever it becomes; it costs the same
    /// however long the conversation is.
    pub(crate) fn request(&self) -> Transcript {
        match self.closing() {
            Some(closing) => self.0.closed_with(closing),
            None => self.0.clone(),
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Whether the first message opens with a project context message: the conversation started
    /// with one, and a resume goes on with it. Reads the first message once, at the start.
    pub(crate) fn opens_with_context(&self) -> bool {
        self.0.first().is_some_and(|first| {
            first.role() == Role::User
                && matches!(
                    first.message().content.first(),
                    Some(ContentBlock::Text { text }) if tmrw_context::Instructions::is_context(text)
                )
        })
    }

    /// The text of the last assistant message, its text blocks joined by newlines.
    pub(crate) fn last_text(&self) -> String {
        self.0
            .last_matching(|message| message.role() == Role::Assistant)
            .map(|message| {
                message
                    .message()
                    .content
                    .iter()
                    .filter_map(|block| match block {
                        ContentBlock::Text { text } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use tmrw_provider::ToolContent;

    use super::*;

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

    fn row(role: Role, json: &str) -> JournaledMessage {
        JournaledMessage {
            role,
            json: json.to_owned(),
        }
    }

    fn journaled(message: &Message) -> JournaledMessage {
        row(message.role, SharedMessage::new(message).content_json())
    }

    fn session() -> SessionId {
        SessionId("s1".into())
    }

    /// Whether both handles point at the same bytes, not at equal ones.
    fn same_bytes(a: &SharedMessage, b: &SharedMessage) -> bool {
        std::ptr::eq(a.content_json(), b.content_json())
    }

    #[test]
    fn a_recorded_message_keeps_its_bytes_in_the_requests() {
        let mut history = History::default();
        let recorded = [
            history.record(text(Role::User, "go")),
            history.record(call("a")),
            history.record(result("a")),
            history.record(text(Role::Assistant, "done")),
        ];
        let request = history.request();
        assert_eq!(request.len(), recorded.len());
        for (sent, journaled) in request.iter().zip(&recorded) {
            assert!(same_bytes(sent, journaled), "{sent:?} was serialized again");
        }
        assert!(same_bytes(&history.request()[1], &request[1]));
    }

    #[test]
    fn the_journaled_bytes_are_kept_as_they_are() {
        // Key order and spacing of a row written before #58: not canonical, and not rewritten.
        let legacy = r#"[ {"type":"text", "text":"hi"} ]"#;
        let history = History::open(&session(), vec![row(Role::User, legacy)]).unwrap();
        let request = history.request();
        assert_eq!(request.len(), 1);
        assert_eq!(request[0].content_json(), legacy);
    }

    #[test]
    fn spaced_rows_are_repaired_and_merged_like_any_other() {
        let rows = vec![
            row(Role::User, "[ {\"type\":\"text\",\"text\":\"go\"} ]"),
            row(
                Role::Assistant,
                "[\n{\"type\": \"tool_use\", \"id\": \"a\", \"name\": \"Bash\", \"input\": {}}\n]",
            ),
            row(Role::User, "[ {\"type\":\"text\",\"text\":\"again\"} ]"),
        ];
        let request = History::open(&session(), rows).unwrap().request();

        assert_eq!(request.len(), 3);
        let last = request[2].message();
        assert_eq!(last.role, Role::User);
        assert_eq!(
            last.content.len(),
            2,
            "the interrupted call, then the prompt"
        );
        assert!(matches!(
            &last.content[0],
            ContentBlock::ToolResult { tool_use_id, is_error: true, .. } if tool_use_id == "a"
        ));
    }

    #[test]
    fn a_request_closes_calls_that_the_history_leaves_open() {
        let mut history = History::default();
        history.record(text(Role::User, "go"));
        history.record(call("a"));
        let request = history.request();
        assert_eq!(request.len(), 3);
        assert_eq!(request[2].role(), Role::User);
        assert!(request[2].content_json().contains("a"));
        assert_eq!(history.request(), request, "asking changes nothing");

        history.record(result("a"));
        assert_eq!(history.request().len(), 3);
        assert!(
            history.request()[2]
                .content_json()
                .contains(r#""is_error":false"#)
        );
    }

    #[test]
    fn opening_repairs_the_journal() {
        let journal = [
            text(Role::User, "go"),
            text(Role::User, "again"),
            text(Role::Assistant, "  "),
        ];
        let rows = journal.iter().map(journaled).collect();
        let request = History::open(&session(), rows).unwrap().request();
        assert_eq!(request.len(), 1);
        assert_eq!(request[0].message().content.len(), 2);
    }

    #[test]
    fn a_row_that_does_not_parse_stops_the_resume_and_says_which() {
        let rows = vec![
            journaled(&text(Role::User, "go")),
            journaled(&text(Role::Assistant, "ok")),
            row(Role::User, "not json"),
        ];
        let error = History::open(&session(), rows).err().expect("an error");
        let message = error.to_string();
        assert!(message.contains("s1"), "{message}");
        assert!(message.contains("message 3"), "{message}");
    }

    #[test]
    fn a_block_of_an_unknown_type_stops_the_resume_and_says_which() {
        let rows = vec![
            journaled(&text(Role::User, "go")),
            row(Role::Assistant, r#"[{"type":"hologram","depth":3}]"#),
        ];
        let error = History::open(&session(), rows).err().expect("an error");
        let message = error.to_string();
        assert!(message.contains("message 2"), "{message}");
        assert!(message.contains("hologram"), "{message}");
    }

    #[test]
    fn the_last_text_is_the_one_of_the_last_assistant_message() {
        let mut history = History::default();
        assert_eq!(history.last_text(), "");
        history.record(text(Role::User, "go"));
        history.record(text(Role::Assistant, "first"));
        history.record(text(Role::User, "more"));
        history.record(Message {
            role: Role::Assistant,
            content: vec![
                ContentBlock::Text { text: "one".into() },
                ContentBlock::Text { text: "two".into() },
            ],
        });
        assert_eq!(history.last_text(), "one\ntwo");
    }
}
