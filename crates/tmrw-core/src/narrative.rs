//! What a host tells of the work, read from the events and the journal: what a tool call is doing
//! ([`Activity`]), what an edit changed ([`EditDiff`]), what a test run proved ([`TestReport`]) and
//! what a turn did ([`TurnRecap`]). Every host reads them here, so the terminal and the web say the
//! same thing of the same call.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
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

/// Where a step of the plan stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepState {
    Done,
    Running,
    Pending,
}

/// One step of the plan, as its detailed list (Ctrl+T) shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanStep {
    /// What the step does; while it runs, in the words of its progress.
    text: String,
    state: StepState,
    /// Unix seconds: when it began, while it runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    since: Option<u64>,
    /// Seconds it took, once done, when its start was seen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    took: Option<u64>,
    /// The kind of subagent the step went to, when it was delegated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    agent: Option<String>,
}

impl PlanStep {
    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn state(&self) -> StepState {
        self.state
    }

    /// Unix seconds: when the step began, while it runs.
    pub fn since(&self) -> Option<u64> {
        self.since
    }

    /// Seconds the step took, once done.
    pub fn took(&self) -> Option<u64> {
        self.took
    }

    /// The kind of subagent the step went to.
    pub fn agent(&self) -> Option<&str> {
        self.agent.as_deref()
    }
}

/// Times the steps of the plan of a session and names the subagent each delegated step went to:
/// a step begins when `TodoWrite` marks it in progress and ends when it marks it completed; a
/// `Task` call made while a step is in progress delegates it. A step is known by its text: two
/// steps of the same text share their times, and a step the list no longer holds is forgotten.
#[derive(Debug, Default)]
pub(crate) struct PlanClock {
    todos: Vec<Todo>,
    /// Unix seconds each step began, by its text.
    began: BTreeMap<String, u64>,
    /// Seconds each done step took, by its text.
    took: BTreeMap<String, u64>,
    /// The subagent of each delegated step, by its text.
    agents: BTreeMap<String, String>,
}

impl PlanClock {
    /// Whether no list was ever written.
    pub(crate) fn is_empty(&self) -> bool {
        self.todos.is_empty()
    }

    /// The steps after the call `name` with `input` at `now` (Unix seconds), when it changes them.
    pub(crate) fn called(&mut self, name: &str, input: &Value, now: u64) -> Option<Vec<PlanStep>> {
        match name {
            "TodoWrite" => {
                let todos: Vec<Todo> = input
                    .get("todos")
                    .and_then(|todos| serde_json::from_value(todos.clone()).ok())?;
                for todo in &todos {
                    match todo.status {
                        TodoStatus::InProgress => {
                            self.began.entry(todo.content.clone()).or_insert(now);
                        }
                        TodoStatus::Completed => {
                            if let Some(began) = self.began.get(&todo.content) {
                                self.took
                                    .entry(todo.content.clone())
                                    .or_insert(now.saturating_sub(*began));
                            }
                        }
                        TodoStatus::Pending => {}
                    }
                }
                let kept = |text: &String| todos.iter().any(|todo| &todo.content == text);
                self.began.retain(|text, _| kept(text));
                self.took.retain(|text, _| kept(text));
                self.agents.retain(|text, _| kept(text));
                self.todos = todos;
            }
            "Task" | "Agent" => {
                let Activity::Delegating { agent, .. } = Activity::of(name, input) else {
                    return None;
                };
                let running = self
                    .todos
                    .iter()
                    .find(|todo| todo.status == TodoStatus::InProgress)?;
                self.agents.insert(running.content.clone(), agent);
            }
            _ => return None,
        }
        Some(self.steps())
    }

    fn steps(&self) -> Vec<PlanStep> {
        self.todos
            .iter()
            .map(|todo| {
                let (state, text) = match todo.status {
                    TodoStatus::Completed => (StepState::Done, &todo.content),
                    TodoStatus::InProgress => (StepState::Running, &todo.active_form),
                    TodoStatus::Pending => (StepState::Pending, &todo.content),
                };
                PlanStep {
                    text: text.clone(),
                    state,
                    since: (state == StepState::Running)
                        .then(|| self.began.get(&todo.content).copied())
                        .flatten(),
                    took: (state == StepState::Done)
                        .then(|| self.took.get(&todo.content).copied())
                        .flatten(),
                    agent: self.agents.get(&todo.content).cloned(),
                }
            })
            .collect()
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
    /// Its line in the file as the edit found it (removed) or leaves it (added), when known.
    pub number: Option<usize>,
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
        Self::of_in(name, input, None)
    }

    /// Like [`Self::of`], with the lines numbered from the `before` text of the file.
    pub fn of_in(name: &str, input: &Value, before: Option<&str>) -> Option<Self> {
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
                before,
            ),
            "MultiEdit" => {
                for edit in input.get("edits").and_then(Value::as_array)? {
                    diff.replace(
                        text(edit, "old_string").unwrap_or_default(),
                        text(edit, "new_string").unwrap_or_default(),
                        before,
                    );
                }
            }
            "Write" => diff.replace("", text(input, "content").unwrap_or_default(), Some("")),
            _ => return None,
        }
        Some(diff)
    }

    fn replace(&mut self, old: &str, new: &str, before: Option<&str>) {
        let first = before.and_then(|file| match old.is_empty() {
            true => Some(0),
            false => file.find(old).map(|at| file[..at].matches('\n').count()),
        });
        for change in TextDiff::from_lines(old, new).iter_all_changes() {
            let change = match change.tag() {
                ChangeTag::Equal => continue,
                ChangeTag::Insert => {
                    self.added += 1;
                    DiffLine {
                        change: Change::Added,
                        text: change.value().trim_end_matches(['\n', '\r']).to_owned(),
                        number: first
                            .zip(change.new_index())
                            .map(|(first, at)| first + at + 1),
                    }
                }
                ChangeTag::Delete => {
                    self.removed += 1;
                    DiffLine {
                        change: Change::Removed,
                        text: change.value().trim_end_matches(['\n', '\r']).to_owned(),
                        number: first
                            .zip(change.old_index())
                            .map(|(first, at)| first + at + 1),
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
    /// Reads the output of `cargo test`, `cargo nextest`, pytest, Jest, Vitest or `go test`;
    /// `None` for an output that is not one of a test run.
    pub fn read(output: &str) -> Option<Self> {
        let mut reading = Reading::default();
        for line in output.lines() {
            reading.line(line.trim());
        }
        reading.found.then_some(reading.report)
    }

    fn count(&mut self, line: &str) {
        self.passed += count_before(line, "passed");
        self.failed += count_before(line, "failed");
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

/// A test output read line by line: each runner's lines are told apart by their shape.
#[derive(Default)]
struct Reading<'a> {
    report: TestReport,
    /// A line counted tests: the output is one of a test run.
    found: bool,
    /// The failed test whose output follows (cargo, nextest), whose panic says where.
    current: Option<&'a str>,
    /// `go test`: where the test that runs logged last, before its `--- FAIL`.
    logged: Option<&'a str>,
}

impl<'a> Reading<'a> {
    /// The first runner whose shape the line has takes it: cargo's `panicked at` serves nextest
    /// too, and Go's `--- FAIL: ` goes before pytest's `FAILED `.
    fn line(&mut self, line: &'a str) {
        let _ = self.cargo(line)
            || self.nextest(line)
            || self.go(line)
            || self.pytest(line)
            || self.jest_or_vitest(line);
    }

    /// `test result: FAILED. 46 passed; 2 failed`, one per test binary, then each failure's
    /// output (`---- name stdout ----`) with its panic.
    fn cargo(&mut self, line: &'a str) -> bool {
        if let Some(rest) = line.strip_prefix("test result: ") {
            self.found = true;
            self.report.count(rest);
        } else if let Some(name) = line
            .strip_prefix("---- ")
            .and_then(|rest| rest.strip_suffix(" stdout ----"))
        {
            self.current = Some(name);
            self.report.fail(name, None);
        } else if let Some(at) = line.find("panicked at ") {
            let location = location(&line[at + "panicked at ".len()..]);
            if let (Some(name), Some(location)) = (self.current, location) {
                self.report.locate(name, location);
            }
        } else {
            return false;
        }
        true
    }

    /// `Summary [ 0.12s] 48 tests run: 46 passed, 2 failed, 0 skipped`, each failure as
    /// `FAIL [ 0.00s] crate module::name`, its output under `--- STDERR: crate module::name ---`.
    fn nextest(&mut self, line: &'a str) -> bool {
        if line.starts_with("Summary [") && line.contains(" tests run: ") {
            self.found = true;
            self.report.count(line);
        } else if let Some(rest) = line.strip_prefix("FAIL [") {
            let Some((_, name)) = rest.rsplit_once(' ') else {
                return false;
            };
            self.report.fail(name, None);
        } else if let Some(rest) = line
            .strip_prefix("--- STDERR:")
            .or_else(|| line.strip_prefix("--- STDOUT:"))
        {
            let Some((_, name)) = rest.trim_end_matches(" ---").trim().rsplit_once(' ') else {
                return false;
            };
            self.current = Some(name);
        } else {
            return false;
        }
        true
    }

    /// `--- PASS: TestName (0.00s)` and `--- FAIL: TestName (0.00s)`, the log of a test as
    /// `date_test.go:14: message`, before its result with `-v`, after it without.
    fn go(&mut self, line: &'a str) -> bool {
        if line.starts_with("=== RUN") {
            self.logged = None;
            self.current = None;
        } else if let Some(rest) = line.strip_prefix("--- PASS: ") {
            self.found = true;
            // A subtest (`TestX/case`) counts in its parent's result.
            if !subtest(rest) {
                self.report.passed += 1;
            }
            self.current = None;
        } else if let Some(rest) = line.strip_prefix("--- FAIL: ") {
            self.found = true;
            if !subtest(rest) {
                self.report.failed += 1;
                let name = rest.split(' ').next().unwrap_or(rest);
                self.report
                    .fail(name, self.logged.take().and_then(location));
                self.current = Some(name);
            }
        } else if go_log(line) {
            match self.current {
                Some(name) => {
                    if let Some(at) = location(line) {
                        self.report.locate(name, at);
                    }
                }
                None => self.logged = Some(line),
            }
        } else {
            return false;
        }
        true
    }

    /// pytest's last line, `=== 2 failed, 46 passed in 1.20s ===`, and each failure as
    /// `FAILED tests/test_date.py::test_gap - AssertionError`.
    fn pytest(&mut self, line: &'a str) -> bool {
        if line.starts_with('=') && line.ends_with('=') && line.contains(" in ") {
            let (passed, failed) = (count_before(line, "passed"), count_before(line, "failed"));
            if passed + failed > 0 {
                self.found = true;
                self.report.passed += passed;
                self.report.failed += failed;
            }
        } else if let Some(rest) = line.strip_prefix("FAILED ") {
            let id = rest.split(" - ").next().unwrap_or(rest);
            let (file, name) = id.split_once("::").unwrap_or((id, id));
            self.report.fail(name, Some(file.to_owned()));
        } else {
            return false;
        }
        true
    }

    /// Jest's `Tests:       2 failed, 46 passed, 48 total`, Vitest's
    /// `Tests  2 failed | 46 passed (48)` and its failures, `FAIL  src/date.test.ts > dates > gap`.
    fn jest_or_vitest(&mut self, line: &'a str) -> bool {
        if line.starts_with("Tests:") || line.starts_with("Tests  ") {
            let (passed, failed) = (count_before(line, "passed"), count_before(line, "failed"));
            self.found |= passed + failed > 0;
            self.report.passed += passed;
            self.report.failed += failed;
        } else if let Some((file, name)) = line
            .strip_prefix("FAIL ")
            .and_then(|rest| rest.trim_start().split_once(" > "))
        {
            self.report.fail(name, Some(file.to_owned()));
        } else {
            return false;
        }
        true
    }
}

/// `TestX/case (0.00s)`: a subtest of `go test`.
fn subtest(result: &str) -> bool {
    result
        .split(' ')
        .next()
        .is_some_and(|name| name.contains('/'))
}

/// `date_test.go:14: message`: what a Go test logged, and where.
fn go_log(line: &str) -> bool {
    let mut parts = line.splitn(3, ':');
    parts.next().is_some_and(|file| file.ends_with(".go"))
        && parts
            .next()
            .is_some_and(|line| !line.is_empty() && line.bytes().all(|byte| byte.is_ascii_digit()))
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
    fn a_nextest_run_is_counted_and_its_failures_located() {
        let output = "\
    Starting 48 tests across 2 binaries
        PASS [   0.004s] tmrw-config date::ok
        FAIL [   0.006s] tmrw-config date::dst_gap
--- STDOUT:              tmrw-config date::dst_gap ---

running 1 test
--- STDERR:              tmrw-config date::dst_gap ---
thread 'date::dst_gap' panicked at crates/tmrw-config/src/date.rs:141:9:
assertion failed
------------
     Summary [   0.120s] 48 tests run: 46 passed, 2 failed, 0 skipped
";
        let report = TestReport::read(output).unwrap();
        assert_eq!((report.passed(), report.failed()), (46, 2));
        assert_eq!(
            report.failures(),
            [TestFailure {
                name: "date::dst_gap".into(),
                location: Some("crates/tmrw-config/src/date.rs:141".into()),
            }]
        );
    }

    #[test]
    fn a_vitest_run_is_counted_with_its_failures() {
        let output = "\
 FAIL  src/date.test.ts > dates > keeps the gap
AssertionError: expected 1 to be 2
 Test Files  1 failed | 3 passed (4)
      Tests  2 failed | 46 passed (48)
";
        let report = TestReport::read(output).unwrap();
        assert_eq!((report.passed(), report.failed()), (46, 2));
        assert_eq!(
            report.failures(),
            [TestFailure {
                name: "dates > keeps the gap".into(),
                location: Some("src/date.test.ts".into()),
            }]
        );
        assert_eq!(
            TestReport::read("FAIL src/date.test.js\nTests:       1 failed, 1 total")
                .unwrap()
                .failures(),
            [],
            "a Jest file is not a test"
        );
    }

    #[test]
    fn a_go_run_is_counted_and_located_with_or_without_v() {
        let verbose = "\
=== RUN   TestOk
--- PASS: TestOk (0.00s)
=== RUN   TestGap
=== RUN   TestGap/winter
    date_test.go:14: expected 2, got 1
    --- FAIL: TestGap/winter (0.00s)
--- FAIL: TestGap (0.00s)
FAIL
FAIL\texample.com/date\t0.012s
";
        let report = TestReport::read(verbose).unwrap();
        assert_eq!((report.passed(), report.failed()), (1, 1));
        assert_eq!(
            report.failures(),
            [TestFailure {
                name: "TestGap".into(),
                location: Some("date_test.go:14".into()),
            }]
        );
        let quiet = "--- FAIL: TestGap (0.00s)\n    date_test.go:14: expected 2, got 1\nFAIL\n";
        let report = TestReport::read(quiet).unwrap();
        assert_eq!((report.passed(), report.failed()), (0, 1));
        assert_eq!(
            report.failures()[0].location.as_deref(),
            Some("date_test.go:14")
        );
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

    #[test]
    fn the_plan_clock_times_the_done_steps_and_names_the_agent_of_a_delegated_one() {
        let todos = |first: &str, second: &str| {
            json!({"todos": [
                {"content": "Find the crash", "activeForm": "Finding the crash", "status": first},
                {"content": "Fix offsets", "activeForm": "Fixing offsets", "status": second},
            ]})
        };
        let mut clock = PlanClock::default();
        clock.called("TodoWrite", &todos("in_progress", "pending"), 100);
        clock.called("TodoWrite", &todos("completed", "in_progress"), 280);
        let steps = clock
            .called(
                "Task",
                &json!({"subagent_type": "tests", "description": "d"}),
                300,
            )
            .unwrap();

        assert_eq!(steps[0].state(), StepState::Done);
        assert_eq!(steps[0].took(), Some(180));
        assert_eq!(
            (steps[1].text(), steps[1].since(), steps[1].agent()),
            ("Fixing offsets", Some(280), Some("tests"))
        );
        assert_eq!(clock.called("Read", &json!({}), 400), None);
    }
}
