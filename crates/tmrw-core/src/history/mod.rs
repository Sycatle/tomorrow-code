//! The conversation a session sends to the model (#58): the journal repaired message by message
//! (ADR 0003, `repair`), kept as the bytes each message was serialized to once.
//!
//! A session adds each message with [`History::record`] and takes a request's messages with
//! [`History::request`]: handles of the shared bytes, however long the conversation, and the
//! results that close it when it ends on unanswered calls.
//!
//! The journal keeps every message whole. What the session sends is a projection of it: the
//! context edits of the journal (masked outputs, compactions, see [`ContextEdit`]) replayed over
//! the messages, in the order they were made.

mod chapters;
mod facts;
mod projection;
mod repair;

use std::fmt;

use tmrw_context::BYTES_PER_TOKEN;
use tmrw_provider::{
    CacheTurn, ContentBlock, Effort, Message, Recorded, Role, SharedMessage, Transcript,
};

use crate::{ContextEdit, JournaledEdit, Recalled, SessionId};
pub(crate) use chapters::Abandoned;
pub use chapters::StaleAbandon;
use facts::PinnedFacts;
pub(crate) use projection::MaskPlan;
pub use repair::INTERRUPTED;

/// A message as the journal holds it: its role and its blocks as the JSON text it was stored
/// with. Nothing is checked here; [`History::open`] reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JournaledMessage {
    pub role: Role,
    pub json: String,
}

/// What a journal row that cannot be read is.
#[derive(Debug, Clone, Copy)]
enum Row {
    Message,
    Edit,
}

/// Why a journal row stops the resume.
#[derive(Debug)]
enum Cause {
    /// It does not read.
    Unreadable(serde_json::Error),
    /// It reads, and does not apply to the conversation the rows before it make.
    Stale(StaleAbandon),
}

/// A journal row that cannot be read or applied, which stops the session from resuming: dropping
/// it would resume a conversation the user never had.
#[derive(Debug)]
pub struct HistoryError {
    session: String,
    row: Row,
    /// Position in the rows of its kind in the journal of the session, counted from 1.
    rank: usize,
    cause: Cause,
}

impl fmt::Display for HistoryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let row = match self.row {
            Row::Message => "message",
            Row::Edit => "context edit",
        };
        let (session, rank) = (&self.session, self.rank);
        match &self.cause {
            Cause::Unreadable(error) => write!(
                f,
                "session {session}: {row} {rank} of the journal cannot be read: {error}"
            ),
            Cause::Stale(stale) => write!(
                f,
                "session {session}: {row} {rank} of the journal does not apply: {stale}"
            ),
        }
    }
}

impl std::error::Error for HistoryError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match &self.cause {
            Cause::Unreadable(error) => Some(error),
            Cause::Stale(stale) => Some(stale),
        }
    }
}

/// The journal of a session, read and checked: what [`crate::Core::open`] starts from. A client
/// reads it before it starts anything else, so that a journal it cannot read stops the run first.
#[derive(Default)]
pub struct ResumedHistory {
    history: History,
    /// What the prompt cache did on the calls the session made before it stopped.
    cache_turns: Vec<CacheTurn>,
}

impl ResumedHistory {
    /// The history of `session` as it was when it stopped: its messages, and the context edits
    /// (`edits`, in the order they were made) applied where they were made, so that the
    /// conversation is the one the model last saw.
    ///
    /// # Errors
    /// The first message that is not an array of known content blocks, or the first edit that
    /// does not read.
    pub fn replay(
        session: &SessionId,
        journaled: Vec<JournaledMessage>,
        edits: Vec<JournaledEdit>,
    ) -> Result<Self, HistoryError> {
        History::open(session, journaled, edits).map(|history| Self {
            history,
            cache_turns: Vec::new(),
        })
    }

    /// With the cache turns the journal holds of the session, so that its first call is not
    /// taken for the first of the conversation.
    #[must_use]
    pub fn with_cache_turns(mut self, cache_turns: Vec<CacheTurn>) -> Self {
        self.cache_turns = cache_turns;
        self
    }

    /// How a session that opens on this history starts: a new conversation, or one that goes on.
    pub fn start(&self) -> crate::SessionStart {
        match self.history.is_empty() {
            true => crate::SessionStart::Startup,
            false => crate::SessionStart::Resume,
        }
    }

    pub(crate) fn into_parts(self) -> (History, Vec<CacheTurn>) {
        (self.history, self.cache_turns)
    }
}

/// A conversation valid for the API but for its closing results, which only a request adds. The
/// journal keeps the messages as they were produced; this is what they make once repaired and
/// edited.
#[derive(Default)]
pub(crate) struct History {
    transcript: Transcript,
    /// The bytes of the view a request sends, kept as the messages are added: the size of the
    /// conversation costs nothing to ask. A message that holds the summary the API wrote at its
    /// threshold restarts the count, the API ignoring what precedes it.
    bytes: u64,
    /// What a compaction carries over of the messages it replaces.
    facts: PinnedFacts,
    /// The effort the last system message of the view put in force, if one did: what a session
    /// that resumes starts from. A summary of the API ignores the messages before it, and resets it.
    noticed: Option<Effort>,
    /// The chapters opened so far (ADR 0018): the conversation is in chapter `opened + 1`.
    opened: u32,
    /// The chapter the conversation is in, while `/full` can still undo it.
    open: Option<chapters::OpenChapter>,
}

impl History {
    /// The history of the messages of `session` as the journal holds them, in order, with the
    /// `edits` made along the way: each one applies once the number of messages it follows has
    /// been added.
    ///
    /// # Errors
    /// The first message that is not an array of known content blocks, or the first edit that
    /// does not read or does not apply.
    pub(crate) fn open(
        session: &SessionId,
        journaled: Vec<JournaledMessage>,
        edits: Vec<JournaledEdit>,
    ) -> Result<Self, HistoryError> {
        let error = |row, rank, cause| HistoryError {
            session: session.0.clone(),
            row,
            rank,
            cause,
        };
        let mut edits = edits
            .into_iter()
            .enumerate()
            .map(|(at, edit)| {
                serde_json::from_str::<ContextEdit>(&edit.json)
                    .map(|parsed| (at + 1, edit.after_messages, parsed))
                    .map_err(|source| error(Row::Edit, at + 1, Cause::Unreadable(source)))
            })
            .collect::<Result<std::collections::VecDeque<_>, _>>()?;
        let mut history = Self::default();
        let apply = |history: &mut Self, (rank, _, edit): (usize, usize, ContextEdit)| {
            history
                .apply(&edit)
                .map_err(|stale| error(Row::Edit, rank, Cause::Stale(stale)))
        };
        for (at, row) in journaled.into_iter().enumerate() {
            while edits.front().is_some_and(|(_, after, _)| *after <= at) {
                if let Some(edit) = edits.pop_front() {
                    apply(&mut history, edit)?;
                }
            }
            let recorded = Recorded::parse(row.role, row.json)
                .map_err(|source| error(Row::Message, at + 1, Cause::Unreadable(source)))?;
            history.fold(recorded);
        }
        for edit in edits {
            apply(&mut history, edit)?;
        }
        Ok(history)
    }

    /// The history of a fork: `transcript` as it is, its bytes kept.
    pub(crate) fn forked(transcript: &Transcript) -> Self {
        let mut history = Self::default();
        for message in transcript.messages() {
            history.push(message);
        }
        history
    }

    /// The conversation as it is now, without the results a request closes it with.
    pub(crate) fn transcript(&self) -> Transcript {
        self.transcript.clone()
    }

    fn push(&mut self, message: SharedMessage) {
        self.bytes = match message.has_summary() {
            true => size(&message),
            false => self.bytes + size(&message),
        };
        self.transcript.push(message);
    }

    fn replace_last(&mut self, message: SharedMessage) {
        let replaced = self.transcript.last().map_or(0, size);
        self.bytes = match message.has_summary() {
            true => size(&message),
            false => self.bytes - replaced + size(&message),
        };
        self.transcript.replace_last(message);
    }

    /// The number of messages of the conversation.
    pub(crate) fn len(&self) -> usize {
        self.transcript.len()
    }

    /// The effort the system messages of the view put in force, if any did.
    pub(crate) fn noticed(&self) -> Option<Effort> {
        self.noticed
    }

    /// The bytes of the view a request sends: the messages from the last summary of the API on,
    /// or all of them when it wrote none. What the model is counted on, not what the journal holds.
    pub(crate) fn bytes(&self) -> u64 {
        self.bytes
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
            Some(closing) => self.transcript.closed_with(closing),
            None => self.transcript.clone(),
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.transcript.is_empty()
    }

    /// Whether the first message opens with a project context message: the conversation started
    /// with one, and a resume goes on with it. Reads the first message once, at the start.
    pub(crate) fn opens_with_context(&self) -> bool {
        self.frozen_context().is_some()
    }

    /// The bytes of the project context the first message opens with, which a long-lived entry
    /// of the cache holds: 0 without one.
    pub(crate) fn frozen_bytes(&self) -> u64 {
        self.frozen_context().map_or(0, |text| text.len() as u64)
    }

    fn frozen_context(&self) -> Option<String> {
        let first = self.transcript.first()?;
        if first.role() != Role::User {
            return None;
        }
        match first.message().content.into_iter().next() {
            Some(ContentBlock::Text { text, .. })
                if tmrw_context::Instructions::is_context(&text) =>
            {
                Some(text)
            }
            _ => None,
        }
    }

    /// What the conversation holds of its prompts and of what the model was told apart from
    /// them, in order: what reminders take up again when it is resumed. The project context and
    /// the environment are no prompt.
    pub(crate) fn recalled(&self) -> Vec<Recalled> {
        const OPEN: &str = "<system-reminder>\n";
        const CLOSE: &str = "\n</system-reminder>";
        let mut recalled = Vec::new();
        for message in self.transcript.messages() {
            let role = message.role();
            let results = message.has_tool_results();
            for block in message.message().content {
                let ContentBlock::Text { text, .. } = block else {
                    continue;
                };
                if role == Role::System {
                    recalled.push(Recalled::Notice(text));
                } else if let Some(inner) = text.strip_prefix(OPEN) {
                    let inner = inner.strip_suffix(CLOSE).unwrap_or(inner);
                    recalled.push(Recalled::Notice(inner.to_owned()));
                } else if role == Role::User
                    && !results
                    && !tmrw_context::Instructions::is_context(&text)
                    && !tmrw_context::Environment::is_environment(&text)
                {
                    recalled.push(Recalled::Prompt);
                }
            }
        }
        recalled
    }

    /// The messages of a request that asks `message` after the conversation, as a session that
    /// had recorded it would: the history is not changed.
    pub(crate) fn request_after(&self, message: Message) -> Transcript {
        let mut asked = Self {
            transcript: self.transcript.clone(),
            bytes: self.bytes,
            facts: PinnedFacts::default(),
            noticed: self.noticed,
            opened: self.opened,
            open: None,
        };
        asked.fold(Recorded::new(message));
        asked.request()
    }

    /// The conversation as a model hook reads it: each message with its role, its text, its
    /// calls and its results, the oldest first. The most recent end of a long one: the start goes.
    pub(crate) fn transcript_text(&self) -> String {
        const KEPT: usize = 200_000;
        let mut text = String::new();
        for message in self.transcript.messages() {
            let message = message.message();
            let role = match message.role {
                Role::User => "User",
                Role::Assistant => "Assistant",
                Role::System => "System",
            };
            for block in &message.content {
                let line = match block {
                    ContentBlock::Text { text, .. } => text.clone(),
                    ContentBlock::ToolUse { name, input, .. } => format!("[called {name} {input}]"),
                    ContentBlock::ToolResult { content, .. } => {
                        format!("[result] {}", content.text())
                    }
                    _ => continue,
                };
                text.push_str(role);
                text.push_str(": ");
                text.push_str(&line);
                text.push_str("\n\n");
            }
        }
        match text.char_indices().rev().nth(KEPT) {
            Some((at, _)) => text.split_off(at),
            None => text,
        }
    }

    /// The text of the last assistant message, its text blocks joined by newlines.
    pub(crate) fn last_text(&self) -> String {
        self.transcript
            .last_matching(|message| message.role() == Role::Assistant)
            .map(|message| {
                message
                    .message()
                    .content
                    .iter()
                    .filter_map(|block| match block {
                        ContentBlock::Text { text, .. } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default()
    }
}

impl History {
    /// How many images the conversation holds, in prompts and in tool results.
    pub(crate) fn image_count(&self) -> u64 {
        self.transcript
            .messages()
            .iter()
            .map(SharedMessage::image_count)
            .sum()
    }
}

/// What an image weighs in a request, in tokens: the API counts it by its pixels, about this much
/// for a large one, whatever the length of its base64 text.
pub(crate) const IMAGE_TOKENS: u64 = 1_600;

/// What an image weighs in the size of the conversation, in bytes.
pub(crate) const IMAGE_BYTES: u64 = IMAGE_TOKENS * BYTES_PER_TOKEN;

/// The bytes a message weighs in a request, an image counting for [`IMAGE_BYTES`] and not for its
/// text: a few megabytes of base64 would otherwise look like a conversation past the window.
fn size(message: &SharedMessage) -> u64 {
    let text = message.content_json().len() as u64 - message.image_data_len();
    text + message.image_count() * IMAGE_BYTES
}

impl crate::hooked::Conversation for History {
    fn last_text(&self) -> String {
        History::last_text(self)
    }

    fn transcript(&self) -> String {
        self.transcript_text()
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
            content: vec![ContentBlock::text(text)],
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
        let history = History::open(&session(), vec![row(Role::User, legacy)], Vec::new()).unwrap();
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
        let request = History::open(&session(), rows, Vec::new())
            .unwrap()
            .request();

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
        let request = History::open(&session(), rows, Vec::new())
            .unwrap()
            .request();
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
        let error = History::open(&session(), rows, Vec::new())
            .err()
            .expect("an error");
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
        let error = History::open(&session(), rows, Vec::new())
            .err()
            .expect("an error");
        let message = error.to_string();
        assert!(message.contains("message 2"), "{message}");
        assert!(message.contains("hologram"), "{message}");
    }

    #[test]
    fn the_edits_of_the_journal_apply_where_they_were_made() {
        /// A session and the journal it writes.
        #[derive(Default)]
        struct Live {
            history: History,
            messages: Vec<JournaledMessage>,
            edits: Vec<JournaledEdit>,
        }
        impl Live {
            fn record(&mut self, message: Message) {
                self.messages.push(journaled(&message));
                self.history.record(message);
            }

            fn edit(&mut self, edit: &ContextEdit) {
                self.history.apply(edit).unwrap();
                self.edits.push(JournaledEdit {
                    after_messages: self.messages.len(),
                    json: serde_json::to_string(edit).unwrap(),
                });
            }
        }

        let mut live = Live::default();
        live.record(text(Role::User, "go"));
        for at in 0..5 {
            let id = format!("c{at}");
            live.record(call(&id));
            live.record(Message {
                role: Role::User,
                content: vec![ContentBlock::ToolResult {
                    tool_use_id: id,
                    content: ToolContent::Text("x".repeat(3_000)),
                    is_error: false,
                }],
            });
        }
        let upto = live.history.mask_plan().expect("a plan").upto;
        live.edit(&ContextEdit::Mask { upto });
        live.record(text(Role::Assistant, "done"));
        live.edit(&ContextEdit::Pin {
            text: "the answer is 42".into(),
        });
        live.edit(&ContextEdit::Compact {
            summary: "the summary".into(),
            kept: 0,
            trigger: crate::CompactTrigger::Auto,
            tokens_before: 1,
            tokens_after: 1,
        });
        live.record(text(Role::User, "next"));

        // Replayed one edit short, the resume is not the live conversation: the edits count.
        let Live {
            history,
            messages,
            mut edits,
        } = live;
        let resumed = History::open(&session(), messages.clone(), edits.clone()).unwrap();
        assert_eq!(resumed.request(), history.request());
        assert!(
            resumed.request()[0]
                .content_json()
                .contains("the answer is 42"),
            "the fact is replayed with the compaction that carries it"
        );
        assert_eq!(resumed.bytes(), history.bytes());
        edits.pop();
        let short = History::open(&session(), messages, edits).unwrap();
        assert_ne!(short.request(), history.request());
    }

    #[test]
    fn an_edit_that_does_not_read_stops_the_resume_and_says_which() {
        let edits = vec![JournaledEdit {
            after_messages: 0,
            json: r#"{"type":"shrink"}"#.into(),
        }];
        let error = History::open(&session(), Vec::new(), edits)
            .err()
            .expect("an error");
        assert!(error.to_string().contains("context edit 1"), "{error}");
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
            content: vec![ContentBlock::text("one"), ContentBlock::text("two")],
        });
        assert_eq!(history.last_text(), "one\ntwo");
    }

    fn summary(text: &str) -> Message {
        Message {
            role: Role::Assistant,
            content: vec![
                ContentBlock::Compaction {
                    content: Some("the summary".into()),
                },
                ContentBlock::text(text),
            ],
        }
    }

    #[test]
    fn the_size_counts_the_view_from_the_last_summary_of_the_api() {
        let mut history = History::default();
        history.record(text(Role::User, &"a".repeat(4_000)));
        history.record(text(Role::Assistant, &"b".repeat(4_000)));
        let whole = history.bytes();
        history.record(text(Role::User, "more"));
        history.record(summary("on"));
        let view: u64 = history.request().iter().skip(3).map(size).sum();
        assert_eq!(history.bytes(), view);
        assert!(history.bytes() < whole, "the summary restarts the count");
        history.record(text(Role::User, "next"));
        let view: u64 = history.request().iter().skip(3).map(size).sum();
        assert_eq!(history.bytes(), view, "what follows it adds up");
    }

    #[test]
    fn a_resume_counts_the_same_view_as_the_session() {
        let mut live = Vec::new();
        let mut history = History::default();
        for message in [
            text(Role::User, &"a".repeat(4_000)),
            text(Role::Assistant, "b"),
            text(Role::User, "more"),
            summary("on"),
            text(Role::User, "next"),
        ] {
            live.push(journaled(&message));
            history.record(message);
        }
        let resumed = History::open(&session(), live, Vec::new()).unwrap();
        assert_eq!(resumed.bytes(), history.bytes());
        assert!(resumed.bytes() < 4_000);
    }

    fn effort(effort: Effort) -> Message {
        Message {
            role: Role::System,
            content: vec![ContentBlock::MessageOptions {
                clear_at: None,
                effort: Some(effort),
            }],
        }
    }

    #[test]
    fn the_effort_in_force_is_the_last_one_a_system_message_set_since_the_last_summary() {
        let mut history = History::default();
        assert_eq!(history.noticed(), None);
        history.record(effort(Effort::Low));
        assert!(history.is_empty(), "nothing precedes it: it goes");
        history.record(text(Role::User, "go"));
        history.record(text(Role::Assistant, "ok"));
        history.record(effort(Effort::Low));
        history.record(effort(Effort::High));
        assert_eq!(history.noticed(), Some(Effort::High));
        assert_eq!(history.len(), 4);
        history.record(text(Role::User, "next"));
        history.record(summary("on"));
        assert_eq!(
            history.noticed(),
            None,
            "the API ignores what precedes the summary"
        );
    }

    #[test]
    fn the_blocks_of_a_system_message_belong_to_that_role_and_its_options_come_first() {
        let mut history = History::default();
        history.record(text(Role::User, "go"));
        history.record(text(Role::Assistant, "ok"));
        let options = ContentBlock::MessageOptions {
            clear_at: None,
            effort: Some(Effort::High),
        };
        let note = ContentBlock::text("note");
        // A user message loses them, and is left out when nothing else is in it.
        history.record(Message {
            role: Role::User,
            content: vec![options.clone()],
        });
        history.record(Message {
            role: Role::User,
            content: vec![options.clone(), note.clone()],
        });
        let request = history.request();
        assert_eq!(request.len(), 3);
        assert!(request.iter().all(|message| !message.holds_system_blocks()));
        // Options after a block, or twice, make no message.
        for content in [
            vec![note.clone(), options.clone()],
            vec![options.clone(), options.clone()],
        ] {
            history.record(Message {
                role: Role::System,
                content,
            });
        }
        assert_eq!(history.len(), 3);
        history.record(Message {
            role: Role::System,
            content: vec![options, note],
        });
        assert_eq!(history.len(), 4);
    }
}
