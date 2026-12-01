//! The facts a compaction carries over (ADR 0018): what the summary may lose and the model needs
//! at once, kept as data and not as prose. The files it read and changed, the state of its task
//! list, and the decisions of the person.
//!
//! They are read from the messages a compaction replaces, from the calls that succeeded, so a
//! resume that replays the compaction rebuilds them identically.

use std::collections::HashMap;

use serde_json::Value;
use tmrw_context::BYTES_PER_TOKEN;
use tmrw_provider::{ContentBlock, Role, SharedMessage, ToolContent};

/// The most tokens the block of facts takes in the conversation.
const MAX_TOKENS: u64 = 2_000;
/// The files the facts remember, the most recent first.
const MAX_FILES: usize = 50;
/// The characters of a decision, and of a todo, the facts keep.
const MAX_LINE: usize = 300;
/// The prefix of a todo that records a decision rather than a task.
const DECISION_PREFIXES: [&str; 2] = ["Decision:", "Décision:"];
/// Tools that ask the person something: their answer is a decision.
const QUESTION_TOOLS: [&str; 1] = ["AskUserQuestion"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Touch {
    Read,
    Edited,
    Written,
}

impl Touch {
    fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Edited => "edited",
            Self::Written => "written",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Todo {
    /// The id `TaskCreate` gave it; `TodoWrite` gives none.
    id: Option<String>,
    status: String,
    content: String,
}

/// What a conversation must not forget.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct PinnedFacts {
    /// The most recently touched first.
    files: Vec<(String, Touch)>,
    todos: Vec<Todo>,
    decisions: Vec<String>,
}

impl PinnedFacts {
    /// Takes in what `messages` say, in order.
    pub(crate) fn absorb(&mut self, messages: &[SharedMessage]) {
        let mut calls: HashMap<String, (String, Value)> = HashMap::new();
        for message in messages {
            match message.role() {
                Role::Assistant if message.calls_tools() => {
                    for block in message.message().content {
                        if let ContentBlock::ToolUse { id, name, input } = block {
                            calls.insert(id, (name, input));
                        }
                    }
                }
                Role::User if message.has_tool_results() => {
                    for block in message.message().content {
                        let ContentBlock::ToolResult {
                            tool_use_id,
                            content,
                            is_error: false,
                        } = block
                        else {
                            continue;
                        };
                        if let Some((name, input)) = calls.remove(&tool_use_id) {
                            self.learn(&name, &input, &content);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    /// Pins a decision of the person.
    pub(crate) fn pin(&mut self, text: &str) {
        self.decide(text);
    }

    fn learn(&mut self, tool: &str, input: &Value, result: &ToolContent) {
        let path = || {
            ["file_path", "notebook_path"]
                .iter()
                .find_map(|key| input.get(key).and_then(Value::as_str))
        };
        match tool {
            "Read" => {
                if let Some(path) = path().filter(|path| !path.starts_with("output:")) {
                    self.touch(path, Touch::Read);
                }
            }
            "Edit" | "MultiEdit" | "NotebookEdit" => {
                if let Some(path) = path() {
                    self.touch(path, Touch::Edited);
                }
            }
            "Write" => {
                if let Some(path) = path() {
                    self.touch(path, Touch::Written);
                }
            }
            "TodoWrite" => self.todo(input),
            "TaskCreate" => self.task_created(input, &result.text()),
            // A refused update is a result too: it changes nothing.
            "TaskUpdate" if tmrw_tools::TaskUpdate::applied(&result.text()) => {
                self.task_updated(input)
            }
            tool if QUESTION_TOOLS.contains(&tool) => self.decide(&result.text()),
            _ => {}
        }
    }

    fn touch(&mut self, path: &str, touch: Touch) {
        let kept = match self.files.iter().position(|(known, _)| known == path) {
            Some(at) => {
                let (_, before) = self.files.remove(at);
                // Reading what one changed does not undo the change.
                before.max(touch)
            }
            None => touch,
        };
        self.files.insert(0, (path.to_owned(), kept));
        self.files.truncate(MAX_FILES);
    }

    /// The list of the last `TodoWrite`: each call replaces the whole list. The items that record
    /// a decision are kept as decisions, not as tasks.
    fn todo(&mut self, input: &Value) {
        let Some(items) = input.get("todos").and_then(Value::as_array) else {
            return;
        };
        self.todos.clear();
        for item in items {
            let (Some(content), Some(status)) = (
                item.get("content").and_then(Value::as_str),
                item.get("status").and_then(Value::as_str),
            ) else {
                continue;
            };
            match DECISION_PREFIXES
                .iter()
                .find_map(|prefix| content.strip_prefix(prefix))
            {
                Some(decision) => self.decide(decision),
                None => self.todos.push(Todo {
                    id: None,
                    status: status.to_owned(),
                    content: clip(content),
                }),
            }
        }
    }

    /// A task `TaskCreate` added, under the id its result gave (`Task #3 created …`). One that
    /// records a decision is kept as a decision.
    fn task_created(&mut self, input: &Value, result: &str) {
        let Some(subject) = input.get("subject").and_then(Value::as_str) else {
            return;
        };
        if let Some(decision) = DECISION_PREFIXES
            .iter()
            .find_map(|prefix| subject.strip_prefix(prefix))
        {
            self.decide(decision);
            return;
        }
        let id = tmrw_tools::TaskCreate::created_id(result).map(|id| id.to_string());
        self.todos.push(Todo {
            id,
            status: "pending".to_owned(),
            content: clip(subject),
        });
    }

    /// What `TaskUpdate` changed of a task the facts know: its status or subject, or its end.
    fn task_updated(&mut self, input: &Value) {
        let Some(id) = input.get("taskId").and_then(Value::as_str) else {
            return;
        };
        let id = id.trim_start_matches('#');
        let Some(at) = self
            .todos
            .iter()
            .position(|todo| todo.id.as_deref() == Some(id))
        else {
            return;
        };
        match input.get("status").and_then(Value::as_str) {
            Some("deleted") => {
                self.todos.remove(at);
                return;
            }
            Some(status) => self.todos[at].status = status.to_owned(),
            None => {}
        }
        if let Some(subject) = input.get("subject").and_then(Value::as_str) {
            self.todos[at].content = clip(subject);
        }
    }

    fn decide(&mut self, text: &str) {
        let text = clip(text.trim());
        if text.is_empty() || self.decisions.contains(&text) {
            return;
        }
        self.decisions.push(text);
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.files.is_empty() && self.todos.is_empty() && self.decisions.is_empty()
    }

    /// The block the conversation carries after a compaction, `None` when there is nothing to
    /// carry. Decisions come first, then the task list, then the files: what does not fit the
    /// budget is the oldest of the last.
    pub(crate) fn render(&self) -> Option<String> {
        if self.is_empty() {
            return None;
        }
        let budget = (MAX_TOKENS * BYTES_PER_TOKEN) as usize;
        let mut out = String::from("Facts carried over from the conversation before the summary:");
        let mut section = |title: &str, lines: Vec<String>| {
            if lines.is_empty() {
                return;
            }
            let heading = format!("\n\n{title}:");
            if out.len() + heading.len() > budget {
                return;
            }
            out.push_str(&heading);
            for line in lines {
                if out.len() + line.len() + 1 > budget {
                    break;
                }
                out.push('\n');
                out.push_str(&line);
            }
        };
        section(
            "Decisions",
            self.decisions
                .iter()
                .map(|decision| format!("- {decision}"))
                .collect(),
        );
        // The tasks still to do first; then the completed ones, the most recent first, so that
        // the budget drops the oldest of them.
        let open = self.todos.iter().filter(|todo| todo.status != "completed");
        let done = self
            .todos
            .iter()
            .rev()
            .filter(|todo| todo.status == "completed");
        section(
            "Task list",
            open.chain(done)
                .map(|todo| match &todo.id {
                    Some(id) => format!("- [{}] #{id} {}", todo.status, todo.content),
                    None => format!("- [{}] {}", todo.status, todo.content),
                })
                .collect(),
        );
        section(
            "Files",
            self.files
                .iter()
                .map(|(path, touch)| format!("- {path} ({})", touch.as_str()))
                .collect(),
        );
        Some(out)
    }
}

fn clip(text: &str) -> String {
    match text.char_indices().nth(MAX_LINE) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use tmrw_provider::Message;

    use super::*;

    fn call(id: &str, name: &str, input: Value) -> SharedMessage {
        SharedMessage::new(&Message {
            role: Role::Assistant,
            content: vec![ContentBlock::ToolUse {
                id: id.into(),
                name: name.into(),
                input,
            }],
        })
    }

    fn result(id: &str, text: &str, is_error: bool) -> SharedMessage {
        SharedMessage::new(&Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: id.into(),
                content: ToolContent::Text(text.into()),
                is_error,
            }],
        })
    }

    fn facts(rounds: &[(&str, Value, &str, bool)]) -> PinnedFacts {
        let messages = rounds
            .iter()
            .enumerate()
            .flat_map(|(at, (name, input, output, is_error))| {
                let id = format!("c{at}");
                [
                    call(&id, name, input.clone()),
                    result(&id, output, *is_error),
                ]
            })
            .collect::<Vec<_>>();
        let mut facts = PinnedFacts::default();
        facts.absorb(&messages);
        facts
    }

    #[test]
    fn files_are_kept_by_path_the_latest_first_and_a_read_does_not_undo_an_edit() {
        let facts = facts(&[
            ("Read", json!({"file_path": "/a.rs"}), "x", false),
            ("Edit", json!({"file_path": "/b.rs"}), "ok", false),
            ("Read", json!({"file_path": "/b.rs"}), "x", false),
            ("Write", json!({"file_path": "/c.rs"}), "ok", false),
            ("Read", json!({"file_path": "output:3"}), "x", false),
        ]);

        let block = facts.render().unwrap();
        let files = block.split("Files:\n").nth(1).unwrap();
        assert_eq!(files, "- /c.rs (written)\n- /b.rs (edited)\n- /a.rs (read)");
    }

    #[test]
    fn a_failed_call_teaches_nothing() {
        let facts = facts(&[("Edit", json!({"file_path": "/a.rs"}), "no match", true)]);
        assert!(facts.is_empty());
        assert_eq!(facts.render(), None);
    }

    #[test]
    fn the_last_task_list_wins_and_its_decisions_are_kept_apart() {
        let facts = facts(&[
            (
                "TodoWrite",
                json!({"todos": [{"content": "old", "status": "pending", "activeForm": "x"}]}),
                "ok",
                false,
            ),
            (
                "TodoWrite",
                json!({"todos": [
                    {"content": "Run the tests", "status": "in_progress", "activeForm": "x"},
                    {"content": "Decision: keep SQLite", "status": "completed", "activeForm": "x"},
                    {"content": "Décision: no new crate", "status": "completed", "activeForm": "x"},
                ]}),
                "ok",
                false,
            ),
        ]);

        let block = facts.render().unwrap();
        assert!(block.contains("- [in_progress] Run the tests"), "{block}");
        assert!(!block.contains("old"), "{block}");
        assert!(block.contains("- keep SQLite") && block.contains("- no new crate"));
        assert!(block.find("Decisions").unwrap() < block.find("Task list").unwrap());
    }

    #[test]
    fn a_pinned_decision_is_kept_once_and_the_block_stays_in_its_budget() {
        let mut facts = PinnedFacts::default();
        facts.pin("use the journal");
        facts.pin("use the journal");
        for at in 0..MAX_FILES {
            facts.touch(&format!("/{}/{at}", "d".repeat(250)), Touch::Read);
        }

        let block = facts.render().unwrap();
        assert_eq!(block.matches("use the journal").count(), 1);
        assert!(block.len() <= (MAX_TOKENS * BYTES_PER_TOKEN) as usize);
        assert!(block.contains("use the journal"));
    }

    #[test]
    fn the_task_tools_keep_the_list_by_id() {
        let mut facts = PinnedFacts::default();
        facts.absorb(&[
            call(
                "c1",
                "TaskCreate",
                json!({"subject": "Write the parser", "description": "x"}),
            ),
            result(
                "c1",
                "Task #1 created successfully: Write the parser",
                false,
            ),
            call(
                "c2",
                "TaskCreate",
                json!({"subject": "Test it", "description": "y"}),
            ),
            result("c2", "Task #2 created successfully: Test it", false),
            call(
                "c3",
                "TaskCreate",
                json!({"subject": "Decision: no regex", "description": "z"}),
            ),
            result(
                "c3",
                "Task #3 created successfully: Decision: no regex",
                false,
            ),
            call(
                "c4",
                "TaskUpdate",
                json!({"taskId": "1", "status": "completed"}),
            ),
            result("c4", "Updated task #1 status", false),
            call(
                "c5",
                "TaskUpdate",
                json!({"taskId": "2", "status": "deleted"}),
            ),
            result("c5", "Updated task #2 deleted", false),
            call(
                "c6",
                "TaskUpdate",
                json!({"taskId": "1", "status": "pending", "addBlocks": ["9"]}),
            ),
            result("c6", "Task #9 not found", false),
        ]);
        facts.absorb(&[
            call(
                "c7",
                "TaskCreate",
                json!({"subject": "Ship it", "description": "-"}),
            ),
            result("c7", "Task #4 created successfully: Ship it", false),
        ]);
        let text = facts.render().unwrap();
        assert!(
            text.find("#4 Ship it") < text.find("#1 Write the parser"),
            "open tasks come first: {text}"
        );
        assert!(text.contains("- no regex"), "{text}");
        assert!(text.contains("- [completed] #1 Write the parser"), "{text}");
        assert!(!text.contains("Test it"), "{text}");
    }
}
