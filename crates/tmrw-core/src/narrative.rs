//! What a host tells of the work, read from the events and the journal: what a tool call is doing
//! ([`Activity`]), what an edit changed ([`EditDiff`]), what a test run proved ([`TestReport`]) and
//! what a turn did ([`TurnRecap`]). Every host reads them here, so the terminal and the web say the
//! same thing of the same call.

use std::collections::BTreeMap;

use serde_json::Value;
use similar::{ChangeTag, TextDiff};
use tmrw_tools::{Todo, TodoStatus};

/// What a tool call is doing, for the line that explains the wait.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Activity {
    /// A command; `intent` is the description the model gave it.
    Running {
        command: String,
        intent: Option<String>,
    },
    Reading {
        path: String,
    },
    Searching {
        pattern: String,
    },
    Editing {
        path: String,
    },
    Fetching {
        url: String,
    },
    /// A subagent of the kind `agent` works on `task`.
    Delegating {
        agent: String,
        task: String,
    },
    /// Any other tool.
    Using {
        tool: String,
    },
}

impl Activity {
    /// What the call `name` with `input` does.
    pub fn of(name: &str, input: &Value) -> Self {
        let text = |key: &str| {
            input
                .get(key)
                .and_then(Value::as_str)
                .map(first_line)
                .unwrap_or_default()
        };
        match name {
            "Bash" | "PowerShell" => Self::Running {
                command: text("command"),
                intent: Some(text("description")).filter(|intent| !intent.is_empty()),
            },
            "Read" => Self::Reading {
                path: text("file_path"),
            },
            "Grep" | "Glob" => Self::Searching {
                pattern: text("pattern"),
            },
            "Edit" | "MultiEdit" | "Write" => Self::Editing {
                path: text("file_path"),
            },
            "NotebookEdit" => Self::Editing {
                path: text("notebook_path"),
            },
            "WebFetch" => Self::Fetching { url: text("url") },
            "WebSearch" => Self::Searching {
                pattern: text("query"),
            },
            "Task" | "Agent" => Self::Delegating {
                agent: Some(text("subagent_type"))
                    .filter(|agent| !agent.is_empty())
                    .unwrap_or_else(|| "general-purpose".to_owned()),
                task: text("description"),
            },
            _ => Self::Using {
                tool: name.to_owned(),
            },
        }
    }

    /// A read or a search: what a run of them in a row tells in one line.
    pub fn explores(&self) -> bool {
        matches!(self, Self::Reading { .. } | Self::Searching { .. })
    }
}

/// Where the plan of the session stands, from the last list `TodoWrite` wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    done: usize,
    total: usize,
    /// The step in progress, else the next one.
    current: Option<String>,
}

impl Plan {
    /// The plan the call `name` with `input` writes; `None` for another call. An empty list, or
    /// one whose steps are all done, is no plan.
    pub fn of(name: &str, input: &Value) -> Option<Option<Self>> {
        if name != "TodoWrite" {
            return None;
        }
        let todos: Vec<Todo> = input
            .get("todos")
            .and_then(|todos| serde_json::from_value(todos.clone()).ok())
            .unwrap_or_default();
        let done = todos
            .iter()
            .filter(|todo| todo.status == TodoStatus::Completed)
            .count();
        if done == todos.len() {
            return Some(None);
        }
        let current = todos
            .iter()
            .find(|todo| todo.status == TodoStatus::InProgress)
            .map(|todo| todo.active_form.clone())
            .or_else(|| {
                todos
                    .iter()
                    .find(|todo| todo.status == TodoStatus::Pending)
                    .map(|todo| todo.content.clone())
            });
        Some(Some(Self {
            done,
            total: todos.len(),
            current,
        }))
    }

    pub fn done(&self) -> usize {
        self.done
    }

    pub fn total(&self) -> usize {
        self.total
    }

    pub fn current(&self) -> Option<&str> {
        self.current.as_deref()
    }
}

/// Whether a line of a diff was added or removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Added,
    Removed,
}

/// A line an edit added or removed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffLine {
    pub change: Change,
    pub text: String,
}

/// The lines one edit call changes in one file, from what the call asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditDiff {
    path: String,
    lines: Vec<DiffLine>,
    added: usize,
    removed: usize,
}

impl EditDiff {
    /// The diff of the call `name` with `input`; `None` for a call that edits no file.
    pub fn of(name: &str, input: &Value) -> Option<Self> {
        let path = text(input, "file_path")?.to_owned();
        let mut diff = Self {
            path,
            lines: Vec::new(),
            added: 0,
            removed: 0,
        };
        match name {
            "Edit" => diff.replace(
                text(input, "old_string").unwrap_or_default(),
                text(input, "new_string").unwrap_or_default(),
            ),
            "MultiEdit" => {
                for edit in input.get("edits").and_then(Value::as_array)? {
                    diff.replace(
                        text(edit, "old_string").unwrap_or_default(),
                        text(edit, "new_string").unwrap_or_default(),
                    );
                }
            }
            "Write" => diff.replace("", text(input, "content").unwrap_or_default()),
            _ => return None,
        }
        Some(diff)
    }

    fn replace(&mut self, old: &str, new: &str) {
        for change in TextDiff::from_lines(old, new).iter_all_changes() {
            let change = match change.tag() {
                ChangeTag::Equal => continue,
                ChangeTag::Insert => {
                    self.added += 1;
                    DiffLine {
                        change: Change::Added,
                        text: change.value().trim_end_matches(['\n', '\r']).to_owned(),
                    }
                }
                ChangeTag::Delete => {
                    self.removed += 1;
                    DiffLine {
                        change: Change::Removed,
                        text: change.value().trim_end_matches(['\n', '\r']).to_owned(),
                    }
                }
            };
            self.lines.push(change);
        }
    }

    pub fn path(&self) -> &str {
        &self.path
    }

    /// The removed lines of each change, then its added ones.
    pub fn lines(&self) -> &[DiffLine] {
        &self.lines
    }

    pub fn added(&self) -> usize {
        self.added
    }

    pub fn removed(&self) -> usize {
        self.removed
    }
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

/// A test that failed, and where, as `file:line`, when the output says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestFailure {
    pub name: String,
    pub location: Option<String>,
}

/// What the output of a test run says: how many tests passed and failed, and which failed.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TestReport {
    passed: u32,
    failed: u32,
    failures: Vec<TestFailure>,
}

impl TestReport {
    /// Reads the output of `cargo test`, of pytest or of Jest; `None` for an output that is not
    /// one of a test run.
    pub fn read(output: &str) -> Option<Self> {
        let mut report = Self::default();
        let mut found = false;
        let mut current: Option<String> = None;
        for line in output.lines() {
            let line = line.trim();
            if let Some(rest) = line.strip_prefix("test result: ") {
                // cargo: one line per test binary.
                found = true;
                report.passed += count_before(rest, "passed");
                report.failed += count_before(rest, "failed");
            } else if line.starts_with("Tests:") {
                // Jest.
                found = true;
                report.passed += count_before(line, "passed");
                report.failed += count_before(line, "failed");
            } else if line.starts_with('=') && line.ends_with('=') && line.contains(" in ") {
                // pytest's last line: `=== 2 failed, 46 passed in 1.20s ===`.
                let passed = count_before(line, "passed");
                let failed = count_before(line, "failed");
                if passed + failed > 0 {
                    found = true;
                    report.passed += passed;
                    report.failed += failed;
                }
            } else if let Some(name) = line
                .strip_prefix("---- ")
                .and_then(|rest| rest.strip_suffix(" stdout ----"))
            {
                current = Some(name.to_owned());
                report.fail(name, None);
            } else if let Some(at) = line.find("panicked at ") {
                let location = location(&line[at + "panicked at ".len()..]);
                if let (Some(name), Some(location)) = (&current, location) {
                    report.locate(name, location);
                }
            } else if let Some(rest) = line.strip_prefix("FAILED ") {
                // pytest: `FAILED tests/test_date.py::test_gap - AssertionError`.
                let id = rest.split(" - ").next().unwrap_or(rest);
                let (file, name) = id.split_once("::").unwrap_or((id, id));
                report.fail(name, Some(file.to_owned()));
            }
        }
        found.then_some(report)
    }

    fn fail(&mut self, name: &str, location: Option<String>) {
        if !self.failures.iter().any(|failure| failure.name == name) {
            self.failures.push(TestFailure {
                name: name.to_owned(),
                location,
            });
        }
    }

    fn locate(&mut self, name: &str, location: String) {
        if let Some(failure) = self
            .failures
            .iter_mut()
            .find(|failure| failure.name == name && failure.location.is_none())
        {
            failure.location = Some(location);
        }
    }

    pub fn passed(&self) -> u32 {
        self.passed
    }

    pub fn failed(&self) -> u32 {
        self.failed
    }

    pub fn failures(&self) -> &[TestFailure] {
        &self.failures
    }
}

/// The number written right before `word` in `text` (`46 passed`), 0 when there is none.
fn count_before(text: &str, word: &str) -> u32 {
    let mut previous = None;
    for token in text.split(|ch: char| ch.is_whitespace() || ch == ',' || ch == ';') {
        let token = token.trim_matches(|ch: char| ch == '.' || ch == '=');
        if token == word {
            return previous.unwrap_or(0);
        }
        if !token.is_empty() {
            previous = token.parse().ok();
        }
    }
    0
}

/// `path:line` out of `path:line:column:` and what follows.
fn location(text: &str) -> Option<String> {
    let mut parts = text.trim().trim_end_matches(':').splitn(3, ':');
    let path = parts.next().filter(|path| !path.is_empty())?;
    let line = parts.next().filter(|line| line.parse::<u32>().is_ok())?;
    Some(format!("{path}:{line}"))
}

fn first_line(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default()
        .to_owned()
}

/// What a file came to over a turn: the lines its edits added and removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FileChange {
    pub added: usize,
    pub removed: usize,
}

/// What a turn did: the files it changed and what its last test run proved.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TurnRecap {
    files: BTreeMap<String, FileChange>,
    /// Passed and failed, of the last run: an earlier run the turn fixed proves nothing.
    tests: Option<(u32, u32)>,
}

impl TurnRecap {
    /// An edit of the turn succeeded.
    pub fn edited(&mut self, diff: &EditDiff) {
        let file = self.files.entry(diff.path.clone()).or_default();
        file.added += diff.added;
        file.removed += diff.removed;
    }

    /// A test run of the turn ended with `report`.
    pub fn tested(&mut self, report: &TestReport) {
        self.tests = Some((report.passed, report.failed));
    }

    /// The files changed, by path.
    pub fn files(&self) -> impl Iterator<Item = (&str, FileChange)> {
        self.files
            .iter()
            .map(|(path, change)| (path.as_str(), *change))
    }

    pub fn file_count(&self) -> usize {
        self.files.len()
    }

    /// Passed and failed, of the last test run of the turn.
    pub fn tests(&self) -> Option<(u32, u32)> {
        self.tests
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_call_says_what_it_does() {
        assert_eq!(
            Activity::of(
                "Bash",
                &json!({"command": "cargo test -p tmrw-config", "description": "Run the tests"})
            ),
            Activity::Running {
                command: "cargo test -p tmrw-config".into(),
                intent: Some("Run the tests".into())
            }
        );
        assert!(Activity::of("Read", &json!({"file_path": "a.rs"})).explores());
        assert!(Activity::of("Grep", &json!({"pattern": "x"})).explores());
        assert!(!Activity::of("Edit", &json!({"file_path": "a.rs"})).explores());
        assert_eq!(
            Activity::of("Mystery", &json!({})),
            Activity::Using {
                tool: "Mystery".into()
            }
        );
    }

    #[test]
    fn a_todo_list_is_a_plan_until_its_steps_are_done() {
        let todo = |content: &str, status: &str| json!({"content": content, "status": status, "activeForm": format!("{content}ing")});
        let plan = Plan::of(
            "TodoWrite",
            &json!({"todos": [todo("Read", "completed"), todo("Fix", "in_progress"), todo("Test", "pending")]}),
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            (plan.done(), plan.total(), plan.current()),
            (1, 3, Some("Fixing"))
        );
        let over = Plan::of("TodoWrite", &json!({"todos": [todo("Read", "completed")]}));
        assert_eq!(over, Some(None));
        assert_eq!(Plan::of("Read", &json!({})), None);
        assert_eq!(
            Activity::of(
                "Task",
                &json!({"description": "find callers", "subagent_type": "Explore"})
            ),
            Activity::Delegating {
                agent: "Explore".into(),
                task: "find callers".into()
            }
        );
    }

    #[test]
    fn an_edit_counts_its_lines_and_keeps_only_the_changed_ones() {
        let diff = EditDiff::of(
            "Edit",
            &json!({
                "file_path": "src/date.rs",
                "old_string": "a\nlet offset = parse(tz)?;\nb\n",
                "new_string": "a\nlet offset = match parse(tz) {\n    Ok(o) => o,\n};\nb\n",
            }),
        )
        .unwrap();

        assert_eq!((diff.added(), diff.removed()), (3, 1));
        assert_eq!(diff.path(), "src/date.rs");
        assert_eq!(diff.lines()[0].change, Change::Removed);
        assert_eq!(diff.lines()[0].text, "let offset = parse(tz)?;");
        assert!(EditDiff::of("Read", &json!({"file_path": "x"})).is_none());
        let written = EditDiff::of("Write", &json!({"file_path": "n", "content": "1\n2\n"}));
        assert_eq!(written.map(|diff| diff.added()), Some(2));
    }

    #[test]
    fn a_cargo_run_is_counted_and_its_failures_located() {
        let output = "\
running 3 tests
test date::ok ... ok
test date::dst_gap ... FAILED

failures:

---- date::dst_gap stdout ----

thread 'date::dst_gap' panicked at crates/tmrw-config/src/date.rs:141:9:
assertion failed
test result: FAILED. 46 passed; 2 failed; 0 ignored; 0 measured; 0 filtered out
test result: ok. 3 passed; 0 failed; 0 ignored
";
        let report = TestReport::read(output).unwrap();

        assert_eq!((report.passed(), report.failed()), (49, 2));
        assert_eq!(
            report.failures(),
            [TestFailure {
                name: "date::dst_gap".into(),
                location: Some("crates/tmrw-config/src/date.rs:141".into()),
            }]
        );
        assert_eq!(TestReport::read("total 12\ndrwxr-xr-x a"), None);
    }

    #[test]
    fn pytest_and_jest_are_counted() {
        let pytest = "FAILED tests/test_date.py::test_gap - AssertionError\n\
                      ===== 1 failed, 46 passed in 1.20s =====";
        let report = TestReport::read(pytest).unwrap();
        assert_eq!((report.passed(), report.failed()), (46, 1));
        assert_eq!(
            report.failures()[0].location.as_deref(),
            Some("tests/test_date.py")
        );
        let jest = "Tests:       2 failed, 46 passed, 48 total";
        let report = TestReport::read(jest).unwrap();
        assert_eq!((report.passed(), report.failed()), (46, 2));
    }

    #[test]
    fn a_turn_sums_its_edits_by_file_and_keeps_its_last_test_run() {
        let mut recap = TurnRecap::default();
        let edit = |path: &str| {
            EditDiff::of(
                "Edit",
                &json!({"file_path": path, "old_string": "a\n", "new_string": "b\nc\n"}),
            )
            .unwrap()
        };
        recap.edited(&edit("a.rs"));
        recap.edited(&edit("a.rs"));
        recap.edited(&edit("b.rs"));
        recap.tested(&TestReport::read("test result: FAILED. 1 passed; 1 failed").unwrap());
        recap.tested(&TestReport::read("test result: ok. 2 passed; 0 failed").unwrap());

        assert_eq!(recap.file_count(), 2);
        assert_eq!(
            recap.files().next(),
            Some((
                "a.rs",
                FileChange {
                    added: 4,
                    removed: 2
                }
            ))
        );
        assert_eq!(recap.tests(), Some((2, 0)));
    }
}
