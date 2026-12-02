//! The facts a compaction carries over (ADR 0018): what the summary may lose and the model needs
//! at once, kept as data and not as prose. The files it read and changed, the state of its task
//! list, the decisions of the person, and the skills the model loaded, whose rules still apply.
//!
//! They are read from the messages a compaction replaces, from the calls that succeeded, so a
//! resume that replays the compaction rebuilds them identically.

use std::collections::HashMap;

use serde_json::Value;
use tmrw_context::BYTES_PER_TOKEN;
use tmrw_provider::{ContentBlock, Role, SharedMessage, ToolContent};
use tmrw_tools::LoadedSkill;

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
/// The most tokens of one skill carried over, and of all of them, as Claude Code.
const SKILL_TOKENS: u64 = 5_000;
const SKILLS_TOKENS: u64 = 25_000;
const SKILLS_OPENING: &str = "The following skills were invoked EARLIER in this session (before \
the conversation was compacted), not on the current turn. They are shown here for context only so \
you remain aware of their guidelines.
IMPORTANT: Do NOT re-execute these skills or perform their one-time setup actions (e.g., \
scheduling, creating files) again. Any request or argument text embedded in the skill bodies below \
\u{2014} for example under a \"## User Request\" or \"## Input\" heading \u{2014} was captured when that \
skill was first invoked. It is NOT the user's current message and NOT a new request: do not act on \
it as if it were live. Only continue to apply ongoing behavioral guidelines from these skills where \
still relevant.";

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
    /// The skills `Skill` loaded, the most recently loaded first, each once.
    skills: Vec<LoadedSkill>,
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
            "Skill" => self.skill_loaded(result),
            _ => {}
        }
    }

    /// A skill `Skill` loaded: one loaded again moves to the front with its new text.
    fn skill_loaded(&mut self, result: &ToolContent) {
        let Some(loaded) = LoadedSkill::of(result) else {
            return;
        };
        self.skills.retain(|known| known.name != loaded.name);
        self.skills.insert(0, loaded);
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

    fn has_facts(&self) -> bool {
        !(self.files.is_empty() && self.todos.is_empty() && self.decisions.is_empty())
    }

    /// The blocks the conversation carries after a compaction: the facts, then the skills.
    pub(crate) fn carried(&self) -> impl Iterator<Item = String> {
        self.render().into_iter().chain(self.render_skills())
    }

    /// The skills loaded before the compaction, in Claude Code's words: each cut to
    /// [`SKILL_TOKENS`], [`SKILLS_TOKENS`] in all, the most recent first. Those cut or left out
    /// are named, to load again before the work they cover.
    fn render_skills(&self) -> Option<String> {
        if self.skills.is_empty() {
            return None;
        }
        let (each, mut left) = (
            (SKILL_TOKENS * BYTES_PER_TOKEN) as usize,
            (SKILLS_TOKENS * BYTES_PER_TOKEN) as usize,
        );
        let mut shown = Vec::new();
        let mut reload = Vec::new();
        for skill in &self.skills {
            let room = each.min(left);
            if room == 0 {
                reload.push(skill.name.as_str());
                continue;
            }
            let cut = cut_at(&skill.instructions, room);
            if cut.len() < skill.instructions.len() {
                reload.push(skill.name.as_str());
            }
            left -= cut.len();
            shown.push(format!("### Skill: {}\n{cut}", skill.name));
        }
        let mut text = format!("<system-reminder>\n{SKILLS_OPENING}\n{}", shown.join("\n"));
        if !reload.is_empty() {
            text.push_str(&format!(
                "\nThe text of these skills was cut short or left out to save room, and the \
                 missing rules still apply: {}. Before your next step on work that one of them \
                 covers, call the Skill tool with its name. Treat that as a reload, not a new run: \
                 do not repeat work that is already done.",
                reload.join(", ")
            ));
        }
        text.push_str("\n</system-reminder>");
        Some(text)
    }

    /// The block the conversation carries after a compaction, `None` when there is nothing to
    /// carry. Decisions come first, then the task list, then the files: what does not fit the
    /// budget is the oldest of the last.
    pub(crate) fn render(&self) -> Option<String> {
        if !self.has_facts() {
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

/// The longest start of `text` of at most `bytes` bytes that ends on a character.
fn cut_at(text: &str, bytes: usize) -> &str {
    if text.len() <= bytes {
        return text;
    }
    let mut end = bytes;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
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

    fn skill(id: &str, name: &str, body: &str) -> [SharedMessage; 2] {
        [
            call(id, "Skill", json!({"skill": name})),
            SharedMessage::new(&Message {
                role: Role::User,
                content: vec![ContentBlock::ToolResult {
                    tool_use_id: id.into(),
                    content: ToolContent::Blocks(vec![
                        tmrw_provider::ResultBlock::Text {
                            text: format!("Launching skill: {name}"),
                        },
                        tmrw_provider::ResultBlock::Text { text: body.into() },
                    ]),
                    is_error: false,
                }],
            }),
        ]
    }

    #[test]
    fn the_skills_loaded_come_back_after_the_facts_the_latest_first_and_cut_to_their_budget() {
        let mut facts = PinnedFacts::default();
        let long = "r".repeat((SKILL_TOKENS * BYTES_PER_TOKEN) as usize + 10);
        facts.absorb(&skill("c1", "review", "Old rules."));
        facts.absorb(&skill("c2", "deploy", &long));
        facts.absorb(&skill("c3", "review", "Check the ADR."));
        // A skill that ran in a subagent answered in text: nothing to carry.
        facts.absorb(&[
            call("c4", "Skill", json!({"skill": "forked"})),
            result("c4", "Done.", false),
        ]);

        let carried = facts.carried().collect::<Vec<_>>();
        assert_eq!(carried.len(), 1, "no other fact: the skills alone");
        let block = &carried[0];
        assert!(block.starts_with("<system-reminder>\nThe following skills were invoked EARLIER"));
        assert!(block.ends_with("\n</system-reminder>"));
        let review = block.find("### Skill: review\nCheck the ADR.").unwrap();
        assert!(review < block.find("### Skill: deploy\n").unwrap());
        assert!(!block.contains("Old rules."));
        assert!(!block.contains("forked"));
        assert!(
            block.contains("the missing rules still apply: deploy."),
            "{block}"
        );
        assert!(block.len() < long.len() + 2_000);
    }

    #[test]
    fn past_the_total_budget_the_oldest_skills_are_only_named() {
        let mut facts = PinnedFacts::default();
        let body = "s".repeat((SKILL_TOKENS * BYTES_PER_TOKEN) as usize);
        for at in 0..6 {
            facts.absorb(&skill(&format!("c{at}"), &format!("s{at}"), &body));
        }
        let block = facts.render_skills().unwrap();
        assert_eq!(block.matches("### Skill: ").count(), 5);
        assert!(!block.contains("### Skill: s0\n"));
        assert!(block.contains("still apply: s0."), "{block}");
    }

    #[test]
    fn a_failed_call_teaches_nothing() {
        let facts = facts(&[("Edit", json!({"file_path": "/a.rs"}), "no match", true)]);
        assert_eq!(facts.carried().count(), 0);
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
