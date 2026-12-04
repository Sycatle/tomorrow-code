//! The task list of Claude Code 2.1.330: `TaskCreate`, `TaskGet`, `TaskList` and `TaskUpdate`.
//! Names, schemas, descriptions, result texts and rules are Claude Code's (`specs/tasks.json` holds
//! the specs as it sends them).
//!
//! Each conversation has a board of its own, which its subagents share; the tools find it from
//! the session of the call ([`TaskBoards`]). A resumed session gets its board back from its
//! journal ([`TaskBoards::replay`]).

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use futures::future::BoxFuture;
use serde::Deserialize;
use serde_json::{Map, Value};
use tmrw_provider::ToolSpec;

use crate::task::CALLER;
use crate::{Tool, parse_input};

/// The specs of the four tools, as Claude Code sends them.
const SPECS: &str = include_str!("specs/tasks.json");

fn spec(name: &str) -> ToolSpec {
    static PARSED: OnceLock<Value> = OnceLock::new();
    let specs =
        PARSED.get_or_init(|| serde_json::from_str(SPECS).expect("specs/tasks.json is JSON"));
    ToolSpec {
        defer_loading: false,
        name: name.to_owned(),
        description: specs[name]["description"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
        input_schema: specs[name]["input_schema"].clone(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum TaskStatus {
    Pending,
    InProgress,
    Completed,
}

impl TaskStatus {
    fn name(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::InProgress => "in_progress",
            Self::Completed => "completed",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
struct TaskItem {
    id: u64,
    subject: String,
    description: String,
    active_form: Option<String>,
    status: TaskStatus,
    owner: Option<String>,
    /// In the order they were added, each once.
    blocks: Vec<u64>,
    blocked_by: Vec<u64>,
    metadata: Map<String, Value>,
}

/// The tasks of one conversation and its subagents.
#[derive(Clone, Default)]
struct TaskBoard(Arc<Mutex<Board>>);

#[derive(Default)]
struct Board {
    /// The id of the last task created: ids are never reused, even after a delete.
    last: u64,
    tasks: BTreeMap<u64, TaskItem>,
}

/// The boards of every conversation of the process, by session. A subagent reads the board of
/// the conversation that launched it ([`Self::adopt`]).
#[derive(Clone, Default)]
pub struct TaskBoards(Arc<Mutex<Boards>>);

#[derive(Default)]
struct Boards {
    boards: HashMap<String, TaskBoard>,
    /// The conversation each subagent belongs to.
    parents: HashMap<String, String>,
}

/// A task as the hooks of `TaskCreated` and `TaskCompleted` read it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskSummary {
    pub id: u64,
    pub subject: String,
    pub description: String,
}

/// What `TaskCreate` asks before it keeps a task it created: the `TaskCreated` hooks of Claude
/// Code. `Err` refuses, with the feedback the model reads.
pub trait CreationGate: Send + Sync {
    fn created(&self, task: TaskSummary) -> BoxFuture<'_, Result<(), String>>;
}

/// What `TaskUpdate` asks before it marks a task completed: the `TaskCompleted` hooks of Claude
/// Code. `Err` refuses, with the feedback the model reads.
pub trait CompletionGate: Send + Sync {
    fn completing(&self, task: TaskSummary) -> BoxFuture<'_, Result<(), String>>;
}

impl TaskBoards {
    /// The board of `session`, or of the conversation it is a subagent of; a new one the first
    /// time.
    fn board(&self, session: &str) -> TaskBoard {
        let mut boards = self.lock();
        let mut root = session;
        while let Some(parent) = boards.parents.get(root) {
            root = parent;
        }
        let root = root.to_owned();
        boards.boards.entry(root).or_default().clone()
    }

    /// The tasks of the board of `session`, one line each as Claude Code lists them in its
    /// reminder: `#id. [status] subject`.
    pub fn lines(&self, session: &str) -> Vec<String> {
        let board = self.board(session);
        let board = board.lock();
        board
            .tasks
            .values()
            .map(|task| format!("#{}. [{}] {}", task.id, task.status.name(), task.subject))
            .collect()
    }

    /// `child`, a subagent launched by `parent`, shares its board.
    pub fn adopt(&self, child: &str, parent: &str) {
        if child != parent {
            self.lock()
                .parents
                .insert(child.to_owned(), parent.to_owned());
        }
    }

    /// Rebuilds the board of a resumed `session` from the calls its journal holds: each call
    /// of `TaskCreate` or `TaskUpdate`, with the result it got, in order. A call whose result
    /// says it did nothing changes nothing.
    pub fn replay<'a>(
        &self,
        session: &str,
        calls: impl IntoIterator<Item = (&'a str, &'a Value, &'a str)>,
    ) {
        let board = self.board(session);
        let mut board = board.lock();
        // A conversation that goes on in this process has its board already.
        if board.last > 0 {
            return;
        }
        for (tool, input, result) in calls {
            match tool {
                "TaskCreate" => {
                    let (Some(id), Ok(input)) = (
                        TaskCreate::created_id(result),
                        CreateInput::deserialize(input),
                    ) else {
                        continue;
                    };
                    board.insert(id, input);
                }
                "TaskUpdate" if TaskUpdate::applied(result) => {
                    if let Ok(input) = UpdateInput::deserialize(input)
                        && let Some(id) = task_id(&input.task_id)
                    {
                        let _ = board.update(id, input);
                    }
                }
                _ => {}
            }
        }
    }

    fn of_call(&self) -> TaskBoard {
        let session = CALLER
            .try_with(|caller| caller.session.clone())
            .unwrap_or_default();
        self.board(&session)
    }

    fn lock(&self) -> MutexGuard<'_, Boards> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl TaskBoard {
    fn lock(&self) -> MutexGuard<'_, Board> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Board {
    fn create(&mut self, input: CreateInput) -> &TaskItem {
        let id = self.last + 1;
        self.insert(id, input)
    }

    /// The task `id` that `input` created; the next ids come after it.
    fn insert(&mut self, id: u64, input: CreateInput) -> &TaskItem {
        self.last = self.last.max(id);
        self.tasks.insert(
            id,
            TaskItem {
                id,
                subject: input.subject,
                description: input.description,
                active_form: input.active_form.into_string(),
                status: TaskStatus::Pending,
                owner: None,
                blocks: Vec::new(),
                blocked_by: Vec::new(),
                metadata: input.metadata.into_map().unwrap_or_default(),
            },
        );
        &self.tasks[&id]
    }

    /// Applies `input` to its task, as Claude Code does: the names of the fields it changed, in
    /// Claude Code's order; `None` when there is no such task.
    fn update(&mut self, id: u64, input: UpdateInput) -> Option<Vec<&'static str>> {
        let task = self.tasks.get_mut(&id)?;
        let mut changed = Vec::new();
        if let Some(subject) = input.subject.filter(|subject| *subject != task.subject) {
            task.subject = subject;
            changed.push("subject");
        }
        if let Some(description) = input
            .description
            .filter(|description| *description != task.description)
        {
            task.description = description;
            changed.push("description");
        }
        if let Some(active_form) = input
            .active_form
            .into_string()
            .filter(|active_form| task.active_form.as_ref() != Some(active_form))
        {
            task.active_form = Some(active_form);
            changed.push("activeForm");
        }
        if let Some(owner) = input
            .owner
            .filter(|owner| task.owner.as_ref() != Some(owner))
        {
            task.owner = Some(owner).filter(|owner| !owner.is_empty());
            changed.push("owner");
        }
        if let Some(metadata) = input.metadata.into_map() {
            for (key, value) in metadata {
                match value {
                    Value::Null => task.metadata.remove(&key),
                    value => task.metadata.insert(key, value),
                };
            }
            changed.push("metadata");
        }
        match input.status {
            Some(NewStatus::Deleted) => {
                self.delete(id);
                return Some(vec!["deleted"]);
            }
            Some(status) => {
                if let Some(status) = status.kept().filter(|status| *status != task.status) {
                    task.status = status;
                    changed.push("status");
                }
            }
            None => {}
        }
        // Each dependency not there yet is added; one that names no task is left out.
        if self.link(id, &input.add_blocks, Link::Blocks) {
            changed.push("blocks");
        }
        if self.link(id, &input.add_blocked_by, Link::BlockedBy) {
            changed.push("blockedBy");
        }
        Some(changed)
    }

    /// Removes task `id` and the dependencies on it; its id is not given again.
    fn delete(&mut self, id: u64) {
        self.tasks.remove(&id);
        for task in self.tasks.values_mut() {
            task.blocks.retain(|&other| other != id);
            task.blocked_by.retain(|&other| other != id);
        }
    }

    /// Task `id` as the hooks read it, when it is there and not completed yet.
    fn completable(&self, id: u64) -> Option<TaskSummary> {
        self.tasks
            .get(&id)
            .filter(|task| task.status != TaskStatus::Completed)
            .map(TaskItem::summary)
    }

    /// Adds the dependencies `others` of task `id`, both ways; whether one was new.
    fn link(&mut self, id: u64, others: &[String], link: Link) -> bool {
        let mut added = false;
        for other in others.iter().filter_map(|other| task_id(other)) {
            if other == id || !self.tasks.contains_key(&other) {
                continue;
            }
            let (from, to) = match link {
                Link::Blocks => (id, other),
                Link::BlockedBy => (other, id),
            };
            let blocks = &mut self.tasks.get_mut(&from).expect("checked above").blocks;
            if blocks.contains(&to) {
                continue;
            }
            blocks.push(to);
            self.tasks
                .get_mut(&to)
                .expect("checked above")
                .blocked_by
                .push(from);
            added = true;
        }
        added
    }

    /// The tasks of `ids` that are not completed: what still blocks.
    fn open(&self, ids: &[u64]) -> Vec<u64> {
        ids.iter()
            .copied()
            .filter(|id| {
                self.tasks
                    .get(id)
                    .is_some_and(|task| task.status != TaskStatus::Completed)
            })
            .collect()
    }
}

#[derive(Clone, Copy)]
enum Link {
    Blocks,
    BlockedBy,
}

/// An id as Claude Code takes it: digits only, `#3` names no task.
fn task_id(text: &str) -> Option<u64> {
    text.bytes()
        .all(|byte| byte.is_ascii_digit())
        .then(|| text.parse().ok())
        .flatten()
}

fn numbered(ids: impl IntoIterator<Item = u64>) -> String {
    ids.into_iter()
        .map(|id| format!("#{id}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// An optional field Claude Code ignores when it has the wrong type.
#[derive(Deserialize, Default)]
#[serde(transparent)]
struct Loose(Option<Value>);

impl Loose {
    fn into_string(self) -> Option<String> {
        match self.0 {
            Some(Value::String(text)) => Some(text),
            _ => None,
        }
    }

    fn into_map(self) -> Option<Map<String, Value>> {
        match self.0 {
            Some(Value::Object(map)) => Some(map),
            _ => None,
        }
    }
}

#[derive(Deserialize)]
struct CreateInput {
    subject: String,
    #[serde(default)]
    description: String,
    #[serde(rename = "activeForm", default)]
    active_form: Loose,
    #[serde(default)]
    metadata: Loose,
}

#[derive(Deserialize)]
struct IdInput {
    #[serde(rename = "taskId")]
    task_id: String,
}

#[derive(Deserialize)]
struct UpdateInput {
    #[serde(rename = "taskId")]
    task_id: String,
    subject: Option<String>,
    description: Option<String>,
    #[serde(rename = "activeForm", default)]
    active_form: Loose,
    status: Option<NewStatus>,
    #[serde(rename = "addBlocks", default)]
    add_blocks: Vec<String>,
    #[serde(rename = "addBlockedBy", default)]
    add_blocked_by: Vec<String>,
    owner: Option<String>,
    #[serde(default)]
    metadata: Loose,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum NewStatus {
    Pending,
    InProgress,
    Completed,
    Deleted,
}

impl NewStatus {
    /// The status a task keeps; none for a delete, which removes it.
    fn kept(self) -> Option<TaskStatus> {
        match self {
            Self::Pending => Some(TaskStatus::Pending),
            Self::InProgress => Some(TaskStatus::InProgress),
            Self::Completed => Some(TaskStatus::Completed),
            Self::Deleted => None,
        }
    }
}

/// How a result of `TaskCreate` begins.
const CREATED: &str = "Task #";
/// How a result of `TaskUpdate` that changed the task begins.
const UPDATED: &str = "Updated task #";
/// What Claude Code answers for a task that is not on the board.
const NOT_FOUND: &str = "Task not found";

impl TaskItem {
    fn summary(&self) -> TaskSummary {
        TaskSummary {
            id: self.id,
            subject: self.subject.clone(),
            description: self.description.clone(),
        }
    }
}

/// Adds a task to the board.
pub struct TaskCreate {
    boards: TaskBoards,
    gate: Option<Arc<dyn CreationGate>>,
}

impl TaskCreate {
    pub fn new(boards: TaskBoards) -> Self {
        Self { boards, gate: None }
    }

    /// Asks `gate` before keeping each task: a refused one is deleted, and the call fails with
    /// the feedback, as in Claude Code.
    pub fn gated(mut self, gate: Arc<dyn CreationGate>) -> Self {
        self.gate = Some(gate);
        self
    }

    /// The id a successful result of this tool gave the task it created: the one place that
    /// reads back what [`Tool::call`] writes.
    pub fn created_id(result: &str) -> Option<u64> {
        result
            .strip_prefix(CREATED)?
            .split_once(' ')?
            .0
            .parse()
            .ok()
    }
}

impl Tool for TaskCreate {
    fn spec(&self) -> ToolSpec {
        spec("TaskCreate")
    }

    fn call(&self, input: Value) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async move {
            let input = parse_input::<CreateInput>("TaskCreate", input)?;
            let board = self.boards.of_call();
            let created =
                |id: u64, subject: &str| format!("{CREATED}{id} created successfully: {subject}");
            let Some(gate) = &self.gate else {
                let mut board = board.lock();
                let task = board.create(input);
                return Ok(created(task.id, &task.subject));
            };
            let task = board.lock().create(input).summary();
            let id = task.id;
            let result = created(id, &task.subject);
            if let Err(feedback) = gate.created(task).await {
                board.lock().delete(id);
                return Err(feedback);
            }
            Ok(result)
        })
    }
}

/// Shows one task in full.
pub struct TaskGet {
    boards: TaskBoards,
}

impl TaskGet {
    pub fn new(boards: TaskBoards) -> Self {
        Self { boards }
    }
}

impl Tool for TaskGet {
    fn spec(&self) -> ToolSpec {
        spec("TaskGet")
    }

    fn concurrent(&self) -> bool {
        true
    }

    fn call(&self, input: Value) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async move {
            let input = parse_input::<IdInput>("TaskGet", input)?;
            let board = self.boards.of_call();
            let board = board.lock();
            let Some(task) = task_id(&input.task_id).and_then(|id| board.tasks.get(&id)) else {
                return Ok(NOT_FOUND.into());
            };
            let mut lines = vec![
                format!("Task #{}: {}", task.id, task.subject),
                format!("Status: {}", task.status.name()),
                format!("Description: {}", task.description),
            ];
            if !task.blocked_by.is_empty() {
                lines.push(format!(
                    "Blocked by: {}",
                    numbered(task.blocked_by.iter().copied())
                ));
            }
            if !task.blocks.is_empty() {
                lines.push(format!("Blocks: {}", numbered(task.blocks.iter().copied())));
            }
            Ok(lines.join("\n"))
        })
    }
}

/// Lists the tasks in summary form.
pub struct TaskList {
    boards: TaskBoards,
}

impl TaskList {
    pub fn new(boards: TaskBoards) -> Self {
        Self { boards }
    }
}

impl Tool for TaskList {
    fn spec(&self) -> ToolSpec {
        spec("TaskList")
    }

    fn concurrent(&self) -> bool {
        true
    }

    fn call(&self, _input: Value) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async move {
            let board = self.boards.of_call();
            let board = board.lock();
            if board.tasks.is_empty() {
                return Ok("No tasks found".into());
            }
            let lines = board
                .tasks
                .values()
                .map(|task| {
                    let owner = task
                        .owner
                        .as_ref()
                        .map(|owner| format!(" ({owner})"))
                        .unwrap_or_default();
                    let open = board.open(&task.blocked_by);
                    let blocked = match open.is_empty() {
                        true => String::new(),
                        false => format!(" [blocked by {}]", numbered(open)),
                    };
                    format!(
                        "#{} [{}] {}{owner}{blocked}",
                        task.id,
                        task.status.name(),
                        task.subject
                    )
                })
                .collect::<Vec<_>>();
            Ok(lines.join("\n"))
        })
    }
}

/// Changes a task: its fields, status, owner, dependencies, or deletes it.
pub struct TaskUpdate {
    boards: TaskBoards,
    gate: Option<Arc<dyn CompletionGate>>,
}

impl TaskUpdate {
    pub fn new(boards: TaskBoards) -> Self {
        Self { boards, gate: None }
    }

    /// Asks `gate` before marking a task completed: a refusal leaves the task as it was, and
    /// the result is the feedback, as in Claude Code.
    pub fn gated(mut self, gate: Arc<dyn CompletionGate>) -> Self {
        self.gate = Some(gate);
        self
    }

    /// Whether a result of this tool says the update was made, rather than refused.
    pub fn applied(result: &str) -> bool {
        result.starts_with(UPDATED)
    }
}

impl Tool for TaskUpdate {
    fn spec(&self) -> ToolSpec {
        spec("TaskUpdate")
    }

    fn call(&self, input: Value) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async move {
            let input = parse_input::<UpdateInput>("TaskUpdate", input)?;
            let Some(id) = task_id(&input.task_id) else {
                return Ok(NOT_FOUND.into());
            };
            let board = self.boards.of_call();
            if let Some(gate) = &self.gate
                && input.status == Some(NewStatus::Completed)
            {
                let completing = board.lock().completable(id);
                if let Some(task) = completing
                    && let Err(feedback) = gate.completing(task).await
                {
                    return Ok(feedback);
                }
            }
            // Like Claude Code, a task that is not there is a result, not an error.
            let changed = board.lock().update(id, input);
            Ok(match changed {
                Some(changed) => format!("{UPDATED}{id} {}", changed.join(", ")),
                None => NOT_FOUND.into(),
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn the_specs_are_claude_codes() {
        for name in ["TaskCreate", "TaskGet", "TaskList", "TaskUpdate"] {
            let spec = spec(name);
            assert!(spec.description.starts_with("Use this tool to"), "{name}");
            assert_eq!(spec.input_schema["type"], "object", "{name}");
        }
        assert_eq!(
            spec("TaskCreate").input_schema["required"],
            json!(["subject", "description"])
        );
        assert_eq!(
            spec("TaskUpdate").input_schema["required"],
            json!(["taskId"])
        );
    }

    #[test]
    fn an_id_is_digits_only() {
        assert_eq!(task_id("12"), Some(12));
        assert_eq!(task_id("#12"), None);
        assert_eq!(task_id(" 12"), None);
    }
}
