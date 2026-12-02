//! What the conversation shows: the entries the core's events and the journal's messages make,
//! one after the other. The model of the screen, with no knowledge of the terminal.

use std::time::Duration;

use serde_json::Value;
use tmrw_core::{Autocompact, ContextChange, Event};
use tmrw_provider::{ContentBlock, Message, Role, ToolContent, Usage};

use crate::shell::ShellOutput;

/// How a tool call stands. A call the turn left behind (interrupted, failed) is `Cancelled`, never
/// left running.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolState {
    Running,
    /// Holds the one-line summary of the result.
    Done(String),
    /// Holds the first line of the error.
    Failed(String),
    /// The policy refused the call; holds the refusal as the model received it. A replayed
    /// journal does not record the refusal, so it shows there as `Failed`.
    Denied(String),
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolCall {
    id: String,
    name: String,
    summary: String,
    state: ToolState,
}

impl ToolCall {
    fn new(id: &str, name: &str, input: &Value) -> Self {
        Self {
            id: id.to_owned(),
            name: name.to_owned(),
            summary: summarize_input(name, input),
            state: ToolState::Running,
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// The main argument of the call on one line: the command, the path, the pattern.
    pub fn summary(&self) -> &str {
        &self.summary
    }

    pub fn state(&self) -> &ToolState {
        &self.state
    }

    fn finish(&mut self, text: &str, is_error: bool, denied: bool) {
        self.state = match (is_error, denied) {
            (true, true) => ToolState::Denied(text.trim().to_owned()),
            (true, false) => ToolState::Failed(first_line(text)),
            (false, _) => ToolState::Done(summarize_output(text)),
        };
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Info,
    Warning,
    Error,
}

/// What a turn used, shown when it ends.
#[derive(Debug, Clone, PartialEq)]
pub struct TurnSummary {
    pub usage: Usage,
    pub cost: Option<f64>,
    pub elapsed: Option<Duration>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Entry {
    User(String),
    Assistant(String),
    /// Folded: the thought is not kept, only its size.
    Thinking {
        chars: usize,
    },
    Tool(ToolCall),
    Notice {
        level: Level,
        text: String,
    },
    TurnEnd(TurnSummary),
    /// The conversation goes on from a summary prepared while the person was away (ADR 0018):
    /// chapter `chapter` begins. `opaque`: the provider wrote it, and nobody can read it.
    Chapter {
        chapter: u32,
        tokens_before: u64,
        tokens_after: u64,
        opaque: bool,
    },
    /// A `!` command the user ran; `output` is `None` while it runs.
    Command {
        command: String,
        output: Option<ShellOutput>,
    },
}

/// The entry the next delta continues.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Open {
    Nothing,
    Text,
    Thinking,
}

#[derive(Debug)]
pub struct Conversation {
    model: String,
    entries: Vec<Entry>,
    /// One per entry: how many times it changed, so a view can tell what it drew is stale.
    revisions: Vec<u64>,
    open: Open,
    /// The message being received came as deltas: its complete form adds nothing.
    streamed: bool,
}

impl Conversation {
    /// `model` prices the turns.
    pub fn new(model: &str) -> Self {
        Self {
            model: model.to_owned(),
            entries: Vec::new(),
            revisions: Vec::new(),
            open: Open::Nothing,
            streamed: false,
        }
    }

    /// The turns from now on are priced for `model`.
    pub fn use_model(&mut self, model: &str) {
        model.clone_into(&mut self.model);
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// How many times the entry `at` changed since it was added.
    pub fn revision(&self, at: usize) -> u64 {
        self.revisions[at]
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// What the user typed.
    pub fn say(&mut self, text: String) {
        self.push(Entry::User(text));
    }

    pub fn notice(&mut self, level: Level, text: impl Into<String>) {
        self.push(Entry::Notice {
            level,
            text: text.into(),
        });
    }

    /// The user runs `command` with `!`.
    pub fn run_command(&mut self, command: &str) {
        self.push(Entry::Command {
            command: command.to_owned(),
            output: None,
        });
    }

    /// The command that runs came to `output`.
    pub fn finish_command(&mut self, output: ShellOutput) {
        let running =
            self.entries
                .iter_mut()
                .enumerate()
                .rev()
                .find_map(|(at, entry)| match entry {
                    Entry::Command { output, .. } if output.is_none() => Some((at, output)),
                    _ => None,
                });
        if let Some((at, slot)) = running {
            *slot = Some(output);
            self.touch(at);
        }
    }

    /// Shows the messages of a journaled session, as they were exchanged. A call whose result
    /// the journal lacks (the process was killed) shows as cancelled.
    pub fn replay(&mut self, messages: &[Message]) {
        for message in messages {
            match message.role {
                Role::User => self.replay_user(&message.content),
                Role::Assistant => self.add_assistant_blocks(&message.content, true),
                // Said to the model, not to the person: nothing to show.
                Role::System => {}
            }
        }
        self.cancel_running();
    }

    fn replay_user(&mut self, blocks: &[ContentBlock]) {
        for block in blocks {
            match block {
                ContentBlock::Text { text } => self.say(text.clone()),
                ContentBlock::Image { source } => self.say(format!("[{}]", source.media_type())),
                ContentBlock::ToolResult {
                    tool_use_id,
                    content,
                    is_error,
                } => self.finish_tool(tool_use_id, content, *is_error, false),
                _ => {}
            }
        }
    }

    /// Takes one event of the core. `elapsed` is how long the turn ran, for the event that ends it.
    pub fn apply(&mut self, event: &Event, elapsed: Option<Duration>) {
        match event {
            Event::TextDelta { text, .. } => self.stream(Open::Text, text),
            Event::ThinkingDelta { text, .. } => self.stream(Open::Thinking, text),
            Event::AssistantMessage { message, .. } => {
                if !self.streamed {
                    self.add_assistant_blocks(&message.content, false);
                }
                self.open = Open::Nothing;
                self.streamed = false;
            }
            Event::ToolCall {
                id, name, input, ..
            } => {
                self.push(Entry::Tool(ToolCall::new(id, name, input)));
            }
            Event::ToolResult {
                id,
                content,
                is_error,
                denied,
                ..
            } => self.finish_tool(id, content, *is_error, *denied),
            Event::TurnEnd { usage, .. } => {
                self.close_turn();
                self.push(Entry::TurnEnd(TurnSummary {
                    usage: *usage,
                    cost: usage.cost_usd(&self.model),
                    elapsed,
                }));
            }
            Event::BackgroundResult {
                content, is_error, ..
            } => {
                let level = if *is_error {
                    Level::Warning
                } else {
                    Level::Info
                };
                let report = first_line(&content.text());
                self.notice(level, format!("A background agent finished: {report}"));
            }
            Event::ModelFallback { fallback, .. } => self.notice(
                Level::Warning,
                format!(
                    "{} is busy or unavailable: {} answers this request",
                    fallback.from, fallback.to
                ),
            ),
            Event::AccountSwitch { switch, .. } => self.notice(
                Level::Warning,
                format!(
                    "account '{}' of {}: {}; switching to '{}'",
                    switch.from, switch.provider, switch.reason, switch.to
                ),
            ),
            Event::Compacted {
                tokens_before,
                tokens_after,
                ..
            } => self.notice(
                Level::Info,
                format!("Conversation compacted: {tokens_before} tokens down to {tokens_after}"),
            ),
            Event::Chapter {
                chapter,
                tokens_before,
                tokens_after,
                opaque,
                ..
            } => self.push(Entry::Chapter {
                chapter: *chapter,
                tokens_before: *tokens_before,
                tokens_after: *tokens_after,
                opaque: *opaque,
            }),
            Event::ChapterAbandoned { chapter, .. } => self.notice(
                Level::Info,
                format!(
                    "Back to the full history: chapter {chapter} is undone, the turn is redone."
                ),
            ),
            Event::CompactionFailed { message, .. } => self.notice(
                Level::Warning,
                format!(
                    "The conversation could not be compacted, going on with it as it is: {message}"
                ),
            ),
            // The deltas show the message as it comes, `AssistantMessage` once it is whole.
            Event::MessageStart { .. } | Event::BlockDone { .. } => {}
            // The summary of a turn counts the calls of the conversation, not of its subagents.
            Event::SubagentUsage { .. } => {}
            // The dialog shows it, not the conversation.
            Event::PermissionRequest { .. } => {}
            // `/context` shows them, in a pager.
            Event::CacheTurn { .. } | Event::Context { .. } | Event::ContextDecision { .. } => {}
            Event::ContextChanged { change, .. } => match change {
                ContextChange::Autocompact { setting, quality } => self.notice(
                    Level::Info,
                    match setting {
                        Autocompact::Off => "Autocompact off: only the ceiling of the window \
                                             compacts."
                            .to_owned(),
                        _ => {
                            format!("Autocompact on: the quality zone starts at {quality} tokens.")
                        }
                    },
                ),
                ContextChange::Pinned { text } => self.notice(
                    Level::Info,
                    format!(
                        "Pinned, a compaction will carry it over: {}",
                        first_line(text)
                    ),
                ),
            },
            Event::Interrupted { .. } => {
                self.close_turn();
                self.notice(Level::Info, "Interrupted");
            }
            // The prompt never reached the model: it ends like an error.
            Event::PromptStopped { message, .. } => {
                self.close_turn();
                self.notice(Level::Error, message.clone());
            }
            Event::HookWarning { message, .. } => self.notice(Level::Warning, message.clone()),
            Event::Error { kind, message, .. } => {
                self.close_turn();
                self.notice(Level::Error, format!("{kind:?}: {message}"));
            }
        }
    }

    fn push(&mut self, entry: Entry) {
        self.open = Open::Nothing;
        self.entries.push(entry);
        self.revisions.push(0);
    }

    fn touch(&mut self, at: usize) {
        self.revisions[at] += 1;
    }

    fn stream(&mut self, kind: Open, text: &str) {
        self.streamed = true;
        let last = self.entries.len().saturating_sub(1);
        match (self.open == kind, self.entries.last_mut(), kind) {
            (true, Some(Entry::Assistant(shown)), Open::Text) => {
                shown.push_str(text);
                self.touch(last);
            }
            (true, Some(Entry::Thinking { chars }), Open::Thinking) => {
                *chars += text.chars().count();
                self.touch(last);
            }
            (_, _, Open::Text) => self.push(Entry::Assistant(text.to_owned())),
            (_, _, _) => self.push(Entry::Thinking {
                chars: text.chars().count(),
            }),
        }
        self.open = kind;
    }

    fn add_assistant_blocks(&mut self, blocks: &[ContentBlock], with_tool_calls: bool) {
        for block in blocks {
            match block {
                ContentBlock::Text { text } => self.push(Entry::Assistant(text.clone())),
                ContentBlock::Thinking { thinking, .. } => self.push(Entry::Thinking {
                    chars: thinking.chars().count(),
                }),
                ContentBlock::ToolUse { id, name, input } if with_tool_calls => {
                    self.push(Entry::Tool(ToolCall::new(id, name, input)));
                }
                ContentBlock::ServerToolUse { id, name, input } => {
                    let mut call = ToolCall::new(id, name, input);
                    call.state = ToolState::Done("run by the API".into());
                    self.push(Entry::Tool(call));
                }
                _ => {}
            }
        }
    }

    fn finish_tool(&mut self, id: &str, content: &ToolContent, is_error: bool, denied: bool) {
        let found = self
            .entries
            .iter_mut()
            .enumerate()
            .rev()
            .find_map(|(at, entry)| match entry {
                Entry::Tool(call) if call.id == id => Some((at, call)),
                _ => None,
            });
        if let Some((at, call)) = found {
            call.finish(&content.text(), is_error, denied);
            self.touch(at);
        }
    }

    /// The turn is over: nothing it started still runs.
    fn close_turn(&mut self) {
        self.open = Open::Nothing;
        self.streamed = false;
        self.cancel_running();
    }

    fn cancel_running(&mut self) {
        for (at, entry) in self.entries.iter_mut().enumerate() {
            if let Entry::Tool(call) = entry
                && call.state == ToolState::Running
            {
                call.state = ToolState::Cancelled;
                self.revisions[at] += 1;
            }
        }
    }
}

/// The main argument of a call, on one line.
fn summarize_input(name: &str, input: &Value) -> String {
    let key = match name {
        "Bash" => "command",
        "Read" | "Write" | "Edit" => "file_path",
        "NotebookEdit" => "notebook_path",
        "Grep" | "Glob" => "pattern",
        "WebFetch" => "url",
        "WebSearch" => "query",
        "Task" => "description",
        "Skill" => "skill",
        _ => "",
    };
    let chosen = input.get(key).and_then(Value::as_str).or_else(|| {
        input
            .as_object()?
            .values()
            .find_map(|value| value.as_str().filter(|text| !text.trim().is_empty()))
    });
    chosen.map(first_line).unwrap_or_default()
}

/// The result of a call on one line: the line itself when there is one, else how many.
fn summarize_output(text: &str) -> String {
    match text.lines().filter(|line| !line.trim().is_empty()).count() {
        0 => "no output".to_owned(),
        1 => first_line(text),
        count => format!("{count} lines"),
    }
}

fn first_line(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default()
        .to_owned()
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use tmrw_core::SessionId;
    use tmrw_provider::{ErrorKind, StopReason};

    use super::*;

    fn session() -> SessionId {
        SessionId("s".into())
    }

    fn text(text: &str) -> Event {
        Event::TextDelta {
            session_id: session(),
            text: text.into(),
        }
    }

    fn call(id: &str, name: &str, input: Value) -> Event {
        Event::ToolCall {
            session_id: session(),
            id: id.into(),
            name: name.into(),
            input,
        }
    }

    fn result(id: &str, content: &str, is_error: bool) -> Event {
        Event::ToolResult {
            session_id: session(),
            id: id.into(),
            content: content.into(),
            is_error,
            denied: false,
        }
    }

    fn refusal(id: &str, content: &str) -> Event {
        Event::ToolResult {
            session_id: session(),
            id: id.into(),
            content: content.into(),
            is_error: true,
            denied: true,
        }
    }

    fn message(blocks: Vec<ContentBlock>) -> Event {
        Event::AssistantMessage {
            session_id: session(),
            message: Message {
                role: Role::Assistant,
                content: blocks,
            },
            usage: Usage::default(),
            stop_reason: StopReason::EndTurn,
            api_ms: 1,
        }
    }

    fn tool(conversation: &Conversation, at: usize) -> &ToolCall {
        match &conversation.entries()[at] {
            Entry::Tool(call) => call,
            other => panic!("not a tool call: {other:?}"),
        }
    }

    #[test]
    fn deltas_grow_one_entry_and_a_tool_call_closes_it() {
        let mut conversation = Conversation::new("m");
        for event in [
            text("Hel"),
            text("lo"),
            message(vec![ContentBlock::Text {
                text: "Hello".into(),
            }]),
            call("a", "Bash", json!({"command": "ls -la\nmore"})),
            result("a", "one\ntwo\nthree", false),
            text("Done"),
        ] {
            conversation.apply(&event, None);
        }

        let entries = conversation.entries();
        assert_eq!(entries.len(), 3, "{entries:?}");
        assert_eq!(entries[0], Entry::Assistant("Hello".into()));
        assert_eq!(tool(&conversation, 1).summary(), "ls -la");
        assert_eq!(
            tool(&conversation, 1).state(),
            &ToolState::Done("3 lines".into())
        );
        assert_eq!(entries[2], Entry::Assistant("Done".into()));
    }

    #[test]
    fn a_chapter_is_a_separator_and_its_undoing_a_notice() {
        let mut conversation = Conversation::new("m");
        conversation.apply(
            &Event::Chapter {
                session_id: session(),
                chapter: 2,
                tokens_before: 150_000,
                tokens_after: 9_000,
                opaque: false,
            },
            None,
        );
        conversation.apply(
            &Event::ChapterAbandoned {
                session_id: session(),
                chapter: 2,
            },
            None,
        );
        let entries = conversation.entries();
        assert_eq!(
            entries[0],
            Entry::Chapter {
                chapter: 2,
                tokens_before: 150_000,
                tokens_after: 9_000,
                opaque: false,
            }
        );
        assert!(matches!(
            &entries[1],
            Entry::Notice { level: Level::Info, text } if text.contains("full history")
        ));
    }

    #[test]
    fn a_message_that_was_not_streamed_is_shown_from_its_blocks() {
        let mut conversation = Conversation::new("m");
        conversation.apply(
            &message(vec![
                ContentBlock::Thinking {
                    thinking: "hmm".into(),
                    signature: String::new(),
                },
                ContentBlock::Text { text: "Hi".into() },
                ContentBlock::ToolUse {
                    id: "a".into(),
                    name: "Read".into(),
                    input: json!({}),
                },
            ]),
            None,
        );

        assert_eq!(
            conversation.entries(),
            [Entry::Thinking { chars: 3 }, Entry::Assistant("Hi".into())],
            "the tool call comes with its own event"
        );
    }

    #[test]
    fn a_refused_call_is_denied_and_an_error_is_failed() {
        let mut conversation = Conversation::new("m");
        conversation.apply(&call("a", "Bash", json!({"command": "rm x"})), None);
        conversation.apply(&call("b", "Read", json!({"file_path": "/nope"})), None);
        conversation.apply(
            &refusal("a", "Bash needs approval, and tmrw cannot ask."),
            None,
        );
        conversation.apply(&result("b", "No such file\nat all", true), None);

        assert_eq!(
            tool(&conversation, 0).state(),
            &ToolState::Denied("Bash needs approval, and tmrw cannot ask.".into())
        );
        assert_eq!(
            tool(&conversation, 1).state(),
            &ToolState::Failed("No such file".into())
        );
    }

    #[test]
    fn the_end_of_a_turn_carries_the_usage_and_the_cost() {
        let mut conversation = Conversation::new("claude-sonnet-4-5");
        let usage = Usage {
            input_tokens: 1_000_000,
            output_tokens: 0,
            ..Usage::default()
        };
        conversation.apply(
            &Event::TurnEnd {
                session_id: session(),
                stop_reason: StopReason::EndTurn,
                usage,
            },
            Some(Duration::from_secs(3)),
        );

        let Entry::TurnEnd(summary) = &conversation.entries()[0] else {
            panic!("no summary")
        };
        assert_eq!(summary.usage, usage);
        assert!(summary.cost.is_some_and(|cost| cost > 0.0));
        assert_eq!(summary.elapsed, Some(Duration::from_secs(3)));
    }

    #[test]
    fn an_interrupted_turn_leaves_no_call_running() {
        let mut conversation = Conversation::new("m");
        conversation.apply(&call("a", "Bash", json!({"command": "sleep 9"})), None);
        conversation.apply(
            &Event::Interrupted {
                session_id: session(),
            },
            None,
        );
        conversation.apply(
            &Event::Error {
                session_id: session(),
                kind: ErrorKind::Network,
                message: "boom".into(),
            },
            None,
        );

        assert_eq!(tool(&conversation, 0).state(), &ToolState::Cancelled);
        assert!(matches!(
            &conversation.entries()[1],
            Entry::Notice { level: Level::Info, text } if text == "Interrupted"
        ));
        assert!(matches!(
            &conversation.entries()[2],
            Entry::Notice { level: Level::Error, text } if text.contains("boom")
        ));
    }

    #[test]
    fn an_entry_changes_its_revision_only_when_it_changes() {
        let mut conversation = Conversation::new("m");
        conversation.apply(&text("Hel"), None);
        conversation.apply(&call("a", "Bash", json!({"command": "ls"})), None);
        let before = (conversation.revision(0), conversation.revision(1));

        conversation.apply(&result("a", "ok", false), None);

        assert_eq!(
            conversation.revision(0),
            before.0,
            "the text did not change"
        );
        assert_ne!(conversation.revision(1), before.1);
        conversation.apply(&text("lo"), None);
        assert_eq!(
            conversation.entries().len(),
            3,
            "a new entry after the call"
        );
        assert_eq!(conversation.revision(2), 0);
    }

    #[test]
    fn a_replayed_session_pairs_the_calls_with_their_results() {
        let user = |blocks| Message {
            role: Role::User,
            content: blocks,
        };
        let assistant = |blocks| Message {
            role: Role::Assistant,
            content: blocks,
        };
        let use_of = |id: &str| ContentBlock::ToolUse {
            id: id.into(),
            name: "Bash".into(),
            input: json!({"command": id}),
        };
        let mut conversation = Conversation::new("m");

        conversation.replay(&[
            user(vec![ContentBlock::Text { text: "go".into() }]),
            assistant(vec![use_of("a"), use_of("b")]),
            user(vec![ContentBlock::ToolResult {
                tool_use_id: "a".into(),
                content: "ok".into(),
                is_error: false,
            }]),
        ]);

        assert_eq!(conversation.entries()[0], Entry::User("go".into()));
        assert_eq!(
            tool(&conversation, 1).state(),
            &ToolState::Done("ok".into())
        );
        assert_eq!(
            tool(&conversation, 2).state(),
            &ToolState::Cancelled,
            "no result in the journal"
        );
    }
}
