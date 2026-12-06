//! The work of the session that runs in the background: the subagents and the commands the model
//! launched with `run_in_background`, as `/tasks` (alias `/bashes`) lists them and the pile over
//! the input counts them. A task is known from the result of the call that launched it, which
//! names its id (`agentId: …`, `with ID: …`), and ends on the [`Event::BackgroundResult`] of
//! that id or on [`Event::BackgroundStopped`].

use std::collections::HashMap;
use std::time::{Duration, Instant};

use serde_json::Value;
use tmrw_core::Event;

/// How long a task that ended stays in the pile before it folds into the story.
const LINGER: Duration = Duration::from_secs(5);

/// How long an agent that runs stays quiet before it counts as stuck.
const QUIET: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Agent,
    Command,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Ending {
    Done,
    Failed,
    Stopped,
}

/// How a task fares, as its line shows it: at work, stuck (waiting for a permission, or quiet
/// for a minute), stopped or failed, or done.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Health {
    Working,
    Stuck,
    Down,
    Done,
}

#[derive(Debug, Clone)]
pub(crate) struct Task {
    pub id: String,
    pub kind: Kind,
    /// The agent's type, or the command.
    pub name: String,
    /// What the task does: the description of the call.
    pub label: String,
    /// The model and the effort the call asked for; the session's when `None`.
    pub model: Option<String>,
    pub effort: Option<String>,
    started: Instant,
    ended: Option<(Instant, Ending)>,
    /// What the task reported when it ended.
    pub report: String,
    /// What an agent is doing, in human words, and the tool of its last call.
    doing: Option<(String, String)>,
    /// When the task last showed a sign of life.
    seen: Instant,
    /// The permission request the agent waits on, by its id, until it goes on.
    asking: Option<String>,
}

impl Task {
    /// How long it ran, or runs.
    pub fn ran(&self) -> Duration {
        self.ended
            .map_or_else(Instant::now, |(at, _)| at)
            .duration_since(self.started)
    }

    pub fn ending(&self) -> Option<Ending> {
        self.ended.map(|(_, ending)| ending)
    }

    /// What it is doing now: the title of its current action, or what it was launched for.
    pub fn doing(&self) -> &str {
        self.doing
            .as_ref()
            .map_or(self.label.as_str(), |(title, _)| title.as_str())
    }

    /// The tool of its last call.
    pub fn last_tool(&self) -> Option<&str> {
        self.doing.as_ref().map(|(_, tool)| tool.as_str())
    }

    pub fn health(&self) -> Health {
        match self.ending() {
            Some(Ending::Done) => Health::Done,
            Some(_) => Health::Down,
            None if self.asking.is_some() || self.seen.elapsed() >= QUIET => Health::Stuck,
            None => Health::Working,
        }
    }

    /// The model and effort, as `/tasks` says them.
    pub fn runs_on(&self) -> String {
        match (&self.model, &self.effort) {
            (Some(model), Some(effort)) => format!("{model} · {effort}"),
            (Some(model), None) => model.clone(),
            (None, Some(effort)) => format!("inherit · {effort}"),
            (None, None) => "inherit".to_owned(),
        }
    }

    fn of(name: &str, input: &Value) -> Option<Self> {
        let text = |key: &str| input.get(key).and_then(Value::as_str).map(str::to_owned);
        let (kind, name, label) = match name {
            "Task" | "Agent" => {
                if input.get("run_in_background").and_then(Value::as_bool) == Some(false) {
                    return None;
                }
                let agent = text("subagent_type")
                    .filter(|agent| !agent.is_empty())
                    .unwrap_or_else(|| "general-purpose".to_owned());
                (Kind::Agent, agent, text("description").unwrap_or_default())
            }
            "Bash" => {
                if input.get("run_in_background").and_then(Value::as_bool) != Some(true) {
                    return None;
                }
                let command = text("command").unwrap_or_default();
                let label = text("description").unwrap_or_else(|| command.clone());
                (Kind::Command, command, label)
            }
            _ => return None,
        };
        Some(Self {
            id: String::new(),
            kind,
            name,
            label,
            model: text("model"),
            effort: text("effort"),
            started: Instant::now(),
            ended: None,
            report: String::new(),
            doing: None,
            seen: Instant::now(),
            asking: None,
        })
    }
}

/// The background tasks of the session, in the order they started.
#[derive(Debug, Default)]
pub(crate) struct Tasks {
    /// The calls that may launch one, by call id, until their result names it.
    launching: HashMap<String, Task>,
    tasks: Vec<Task>,
}

impl Tasks {
    pub fn apply(&mut self, event: &Event) {
        match event {
            Event::ToolCall {
                id, name, input, ..
            } => {
                if let Some(task) = Task::of(name, input) {
                    self.launching.insert(id.clone(), task);
                }
            }
            Event::ToolResult {
                id,
                content,
                is_error,
                ..
            } => {
                let Some(mut task) = self.launching.remove(id) else {
                    return;
                };
                if *is_error {
                    return;
                }
                if let Some(launched) = launched_id(&content.text()) {
                    task.id = launched;
                    self.tasks.push(task);
                }
            }
            Event::BackgroundResult {
                id,
                content,
                is_error,
                ..
            } => {
                if let Some(task) = self
                    .tasks
                    .iter_mut()
                    .find(|task| task.ended.is_none() && task.id == *id)
                {
                    let ending = if *is_error {
                        Ending::Failed
                    } else {
                        Ending::Done
                    };
                    task.ended = Some((Instant::now(), ending));
                    task.report = content.text();
                }
            }
            Event::SubagentActivity {
                id, title, tool, ..
            } => {
                if let Some(task) = self
                    .tasks
                    .iter_mut()
                    .find(|task| task.ended.is_none() && task.id == *id)
                {
                    task.doing = Some((title.clone(), tool.clone()));
                    task.seen = Instant::now();
                    task.asking = None;
                }
            }
            Event::PermissionRequest {
                id,
                agent: Some(agent),
                ..
            } => {
                if let Some(task) = self
                    .tasks
                    .iter_mut()
                    .find(|task| task.ended.is_none() && task.id == *agent)
                {
                    task.asking = Some(id.clone());
                }
            }
            Event::PermissionWithdrawn { id, .. } => {
                for task in &mut self.tasks {
                    if task.asking.as_ref() == Some(id) {
                        task.asking = None;
                    }
                }
            }
            Event::BackgroundStopped { .. } => {
                let now = Instant::now();
                for task in self.tasks.iter_mut().filter(|task| task.ended.is_none()) {
                    task.ended = Some((now, Ending::Stopped));
                }
            }
            _ => {}
        }
    }

    /// The tasks of the runs before this one, found in the messages of the journal: none of them
    /// runs any more, and the report of those that finished is the result they left.
    pub fn replay(&mut self, messages: &[tmrw_provider::Message]) {
        use tmrw_provider::{ContentBlock, Role};
        for message in messages {
            for block in &message.content {
                match (message.role, block) {
                    (Role::Assistant, ContentBlock::ToolUse { id, name, input }) => {
                        if let Some(task) = Task::of(name, input) {
                            self.launching.insert(id.clone(), task);
                        }
                    }
                    (
                        Role::User,
                        ContentBlock::ToolResult {
                            tool_use_id,
                            content,
                            is_error: false,
                        },
                    ) => {
                        if let Some(mut task) = self.launching.remove(tool_use_id)
                            && let Some(id) = launched_id(&content.text())
                        {
                            task.id = id;
                            task.ended = Some((task.started, Ending::Stopped));
                            self.tasks.push(task);
                        }
                    }
                    _ => {}
                }
            }
        }
        self.launching.clear();
    }

    pub fn all(&self) -> &[Task] {
        &self.tasks
    }

    pub fn running(&self) -> impl Iterator<Item = &Task> {
        self.tasks.iter().filter(|task| task.ended.is_none())
    }

    /// The first subagent that runs, which ↓ from an empty input opens.
    pub fn first_running_agent(&self) -> Option<&Task> {
        self.running()
            .find(|task| task.kind == Kind::Agent && !task.id.is_empty())
    }

    /// The agents the pile shows, which Ctrl+T lists and Enter opens.
    pub fn agents_in_pile(&self) -> impl Iterator<Item = &Task> {
        self.in_pile()
            .filter(|task| task.kind == Kind::Agent && !task.id.is_empty())
    }

    /// A chore of the screen itself (`/project clone`) that runs in the background: its line in
    /// the pile until [`Self::end_chore`].
    pub fn start_chore(&mut self, id: String, name: &str, label: &str) {
        let now = Instant::now();
        self.tasks.push(Task {
            id,
            kind: Kind::Command,
            name: name.to_owned(),
            label: label.to_owned(),
            model: None,
            effort: None,
            started: now,
            ended: None,
            report: String::new(),
            doing: None,
            seen: now,
            asking: None,
        });
    }

    pub fn end_chore(&mut self, id: &str, ok: bool, report: String) {
        if let Some(task) = self
            .tasks
            .iter_mut()
            .find(|task| task.ended.is_none() && task.id == id)
        {
            let ending = if ok { Ending::Done } else { Ending::Failed };
            task.ended = Some((Instant::now(), ending));
            task.report = report;
        }
    }

    /// What the pile over the input shows: the tasks that run, and those that ended a few
    /// seconds ago, with their outcome.
    pub fn in_pile(&self) -> impl Iterator<Item = &Task> {
        self.tasks.iter().filter(|task| match task.ended {
            None => true,
            Some((at, _)) => at.elapsed() < LINGER,
        })
    }
}

/// The id a background launch names in its result.
fn launched_id(text: &str) -> Option<String> {
    ["agentId: ", "with ID: "].iter().find_map(|marker| {
        let rest = &text[text.find(marker)? + marker.len()..];
        let id: String = rest
            .chars()
            .take_while(|ch| !ch.is_whitespace() && !matches!(ch, '.' | ',' | ')'))
            .collect();
        (!id.is_empty()).then_some(id)
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_background_launch_runs_until_its_result_comes() {
        let mut tasks = Tasks::default();
        let session_id = tmrw_core::SessionId("s".into());
        tasks.apply(&Event::ToolCall {
            session_id: session_id.clone(),
            id: "c1".into(),
            name: "Agent".into(),
            input: json!({"description": "scan", "subagent_type": "Explore", "model": "haiku"}),
        });
        tasks.apply(&Event::ToolResult {
            session_id: session_id.clone(),
            id: "c1".into(),
            content: "Async agent launched.\nagentId: a1 (internal ID)".into(),
            is_error: false,
            refusal: None,
            masked: 0,
        });
        assert_eq!(tasks.running().count(), 1);
        assert_eq!(tasks.all()[0].runs_on(), "haiku");
        tasks.apply(&Event::BackgroundResult {
            session_id,
            id: "a1".into(),
            content: "found".into(),
            is_error: false,
        });
        assert_eq!(tasks.running().count(), 0);
        assert_eq!(tasks.all()[0].ending(), Some(Ending::Done));
        assert_eq!(tasks.in_pile().count(), 1);
    }

    #[test]
    fn an_agent_that_asks_for_a_permission_is_stuck_at_once() {
        let mut tasks = Tasks::default();
        let session_id = tmrw_core::SessionId("s".into());
        tasks.apply(&Event::ToolCall {
            session_id: session_id.clone(),
            id: "c1".into(),
            name: "Agent".into(),
            input: json!({"description": "scan"}),
        });
        tasks.apply(&Event::ToolResult {
            session_id: session_id.clone(),
            id: "c1".into(),
            content: "agentId: a1".into(),
            is_error: false,
            refusal: None,
            masked: 0,
        });
        let ask = |agent: &str| Event::PermissionRequest {
            session_id: session_id.clone(),
            id: "perm-1".into(),
            question: tmrw_core::Question {
                tool: "Bash".into(),
                agent: Some("Explore".into()),
                topic: tmrw_core::Topic::Call {
                    summary: "ls".into(),
                    reason: "r".into(),
                    rule: None,
                    caution: None,
                },
            },
            call: None,
            agent: Some(agent.into()),
        };
        tasks.apply(&ask("other"));
        assert_eq!(tasks.all()[0].health(), Health::Working);
        tasks.apply(&ask("a1"));
        assert_eq!(tasks.all()[0].health(), Health::Stuck);
        tasks.apply(&Event::PermissionWithdrawn {
            session_id: session_id.clone(),
            id: "perm-1".into(),
        });
        assert_eq!(tasks.all()[0].health(), Health::Working);
        tasks.apply(&ask("a1"));
        tasks.apply(&Event::SubagentActivity {
            session_id,
            id: "a1".into(),
            title: "Listing".into(),
            tool: "Bash".into(),
        });
        assert_eq!(tasks.all()[0].health(), Health::Working);
    }
}
