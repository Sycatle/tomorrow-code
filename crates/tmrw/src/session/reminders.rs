//! What the session tells the model after each step: the reminders of plan mode, those of the
//! instruction files, the skills that join the session, the names of the deferred tools that
//! have joined, then the new diagnostics of the language servers.

use std::path::PathBuf;

use serde_json::Value;
use tmrw_context::{Changes, Nested};
use tmrw_core::{Recalled, Reminders, Step};
use tmrw_provider::ContentBlock;
use tmrw_tools::{DeferredAnnouncer, LspDiagnostics, Skills, TaskBoards};

use super::hooks::InstructionsHeard;
use super::permissions::Permissions;

/// The files the calls of the model touch, those it reads or writes,
/// once their call succeeded.
#[derive(Default)]
struct Touched {
    /// The files the calls of the last message touch, by call.
    calls: Vec<(String, PathBuf)>,
    /// The files the calls that succeeded touched, not taken yet.
    files: Vec<PathBuf>,
}

impl Touched {
    fn called(&mut self, id: &str, tool: &str, input: &Value) {
        let key = match tool {
            "Read" | "Edit" | "Write" | "MultiEdit" => "file_path",
            "NotebookEdit" => "notebook_path",
            _ => return,
        };
        if let Some(path) = input.get(key).and_then(Value::as_str) {
            self.calls.push((id.to_owned(), PathBuf::from(path)));
        }
    }

    /// A call whose result is an error touched nothing.
    fn answered(&mut self, results: &[ContentBlock]) {
        for (id, path) in std::mem::take(&mut self.calls) {
            let succeeded = results.iter().any(|block| {
                matches!(block, ContentBlock::ToolResult { tool_use_id, is_error: false, .. }
                    if **tool_use_id == *id)
            });
            if succeeded {
                self.files.push(path);
            }
        }
    }

    fn take(&mut self) -> Vec<PathBuf> {
        std::mem::take(&mut self.files)
    }
}

/// The instruction files the session meets as it runs: those under the files the model reads or
/// writes, and the changes to those of the context message, told after the next prompt.
pub struct InstructionReminders {
    nested: Nested,
    changes: Changes,
    touched: Touched,
    /// `InstructionsLoaded` hooks, and the conversation they hear of; none when none listens.
    heard: Option<(InstructionsHeard, String)>,
}

impl InstructionReminders {
    /// The reminders of a conversation whose past is `past`: what it delivered is not delivered
    /// again, and an instruction file changed since it was told is told after the next prompt.
    pub fn new(
        mut nested: Nested,
        mut changes: Changes,
        past: &[Recalled],
        heard: Option<(InstructionsHeard, String)>,
    ) -> Self {
        for recalled in past {
            if let Recalled::Notice(text) = recalled {
                nested.recall(text);
                changes.recall(text);
            }
        }
        // What changed in a file delivered on demand is told as a change, not delivered again.
        for path in changes.delivered_paths() {
            nested.delivered(path);
        }
        Self {
            nested,
            changes,
            touched: Touched::default(),
            heard,
        }
    }
}

impl Reminders for InstructionReminders {
    fn after(&mut self, step: Step<'_>) -> Option<String> {
        let mut parts = Vec::new();
        if let Step::Prompt(_) = step {
            parts.extend(self.changes.check());
        }
        for file in self.touched.take() {
            if let Some(text) = self.nested.read(&file) {
                self.changes.follow(&text);
                parts.push(text);
            }
        }
        let loads = self.nested.take_loads();
        if let Some((heard, session)) = &self.heard
            && !loads.is_empty()
        {
            heard.lazily(session, loads);
        }
        (!parts.is_empty()).then(|| parts.join("\n\n"))
    }

    fn summarized(&mut self) {
        self.nested.forget();
        if let Some((heard, session)) = &self.heard {
            heard.compacted(session);
        }
    }

    fn called(&mut self, id: &str, tool: &str, input: &Value) {
        self.touched.called(id, tool, input);
    }

    fn answered(&mut self, results: &[ContentBlock]) {
        self.touched.answered(results);
    }
}

/// The skills that join the session as the model touches files, as in Claude Code: those whose
/// `paths` match a file, and those of the `skills` folders of the subfolders of the working
/// directory. Those that grant tools or add hooks need approval, as the others do.
pub struct SkillReminders {
    skills: Skills,
    cwd: PathBuf,
    permissions: Permissions,
    touched: Touched,
}

impl SkillReminders {
    /// The reminders of a conversation whose past is `past`: the skills it was told of are
    /// available again.
    pub fn new(skills: Skills, cwd: PathBuf, permissions: Permissions, past: &[Recalled]) -> Self {
        for recalled in past {
            if let Recalled::Notice(text) = recalled {
                skills.recall(text, &cwd);
            }
        }
        Self {
            skills,
            cwd,
            permissions,
            touched: Touched::default(),
        }
    }
}

impl Reminders for SkillReminders {
    fn after(&mut self, _: Step<'_>) -> Option<String> {
        let parts = self
            .touched
            .take()
            .into_iter()
            .filter_map(|file| {
                let arrived = self.skills.touched(&file, &self.cwd);
                self.permissions.gate_skills(arrived.gated());
                arrived.reminder()
            })
            .chain(self.skills.untold())
            .collect::<Vec<_>>();
        (!parts.is_empty()).then(|| parts.join("\n\n"))
    }

    fn called(&mut self, id: &str, tool: &str, input: &Value) {
        self.touched.called(id, tool, input);
    }

    fn answered(&mut self, results: &[ContentBlock]) {
        self.touched.answered(results);
    }
}

/// The deferred tools the model can load with `ToolSearch`, named as they join, after a prompt
/// or the results of a call.
pub struct DeferredReminders(DeferredAnnouncer);

impl DeferredReminders {
    /// The reminders of a conversation whose past is `past`: a tool it was told of is not told
    /// again.
    pub fn new(mut announcer: DeferredAnnouncer, past: &[Recalled]) -> Self {
        for recalled in past {
            if let Recalled::Notice(text) = recalled {
                announcer.recall(text);
            }
        }
        Self(announcer)
    }
}

impl Reminders for DeferredReminders {
    fn after(&mut self, _step: Step<'_>) -> Option<String> {
        self.0.news()
    }

    fn summarized(&mut self) {
        self.0.forget();
    }
}

/// The note of a session nobody is at, told once with the first prompt: no one can answer a
/// question now, so the model decides and goes on.
pub struct UnattendedReminders {
    told: bool,
}

const UNATTENDED: &str = "Nobody is at the screen and no one can answer questions in this \
session. Do not wait for an answer: make the reasonable choice, state your assumptions in your \
reply and carry on.";

impl UnattendedReminders {
    /// The reminders of a conversation whose past is `past`, told again by none that holds the
    /// note already.
    pub fn new(past: &[Recalled]) -> Self {
        let told = past
            .iter()
            .any(|item| matches!(item, Recalled::Notice(text) if text.starts_with(UNATTENDED)));
        Self { told }
    }
}

impl Reminders for UnattendedReminders {
    fn after(&mut self, step: Step<'_>) -> Option<String> {
        if self.told || !matches!(step, Step::Prompt(_)) {
            return None;
        }
        self.told = true;
        Some(UNATTENDED.to_owned())
    }

    fn summarized(&mut self) {
        self.told = false;
    }
}

/// The diagnostics the language servers publish, told after each step as Claude Code tells them;
/// the edit tools show the files they write to the servers.
pub struct LspReminders {
    diagnostics: LspDiagnostics,
}

impl LspReminders {
    pub fn new(diagnostics: LspDiagnostics) -> Self {
        Self { diagnostics }
    }
}

impl Reminders for LspReminders {
    fn after(&mut self, _step: Step<'_>) -> Option<String> {
        self.diagnostics.take()
    }
}

/// What of a selection in the IDE the model reads, as Claude Code cuts it.
const SELECTION_CHARS: usize = 2000;

/// The text selected in the IDE, told with the next prompt as Claude Code tells it, once per
/// selection.
pub struct IdeReminders {
    channels: tmrw_mcp::Channels,
    told: Option<tmrw_mcp::IdeSelection>,
}

impl IdeReminders {
    pub fn new(channels: tmrw_mcp::Channels) -> Self {
        Self {
            channels,
            told: None,
        }
    }
}

impl Reminders for IdeReminders {
    fn after(&mut self, step: Step<'_>) -> Option<String> {
        if !matches!(step, Step::Prompt(_)) {
            return None;
        }
        let selection = self.channels.ide_selection()?;
        if self.told.as_ref() == Some(&selection) {
            return None;
        }
        let text = match selection.text.char_indices().nth(SELECTION_CHARS) {
            Some((cut, _)) => format!("{}\n... (truncated)", &selection.text[..cut]),
            None => selection.text.clone(),
        };
        let told = format!(
            "The user selected the lines {} to {} from {}:\n{text}\nThis may or may not be \
             related to the current task.",
            selection.first, selection.last, selection.file
        );
        self.told = Some(selection);
        Some(told)
    }
}

/// Model messages without a task call, and since the last reminder, before the next one: the
/// `TURNS_SINCE_WRITE` and `TURNS_BETWEEN_REMINDERS` of Claude Code 2.1.330.
const TASK_TURNS: u32 = 10;

const TASK_REMINDER: &str = "The task tools haven't been used recently. If you're working on \
tasks that would benefit from tracking progress, consider using TaskCreate to add new tasks and \
TaskUpdate to update task status (set to in_progress when starting, completed when done). Also \
consider cleaning up the task list if it has become stale. Only use these if relevant to the \
current work. This is just a gentle reminder - ignore if not applicable.";

/// The reminder of Claude Code 2.1.330 when the task tools have not been called for ten
/// messages of the model, with the tasks of the board.
pub struct TaskReminders {
    boards: TaskBoards,
    session: String,
    /// Messages of the model since a task call, and since the last reminder.
    since_use: u32,
    since_reminder: u32,
    /// Whether the model's last message called `TaskCreate` or `TaskUpdate`.
    used: bool,
    /// Whether the model has answered yet: the first prompt follows no message of it.
    started: bool,
}

impl TaskReminders {
    /// A resumed conversation counts from its resumption.
    pub fn new(boards: TaskBoards, session: String, past: &[Recalled]) -> Self {
        Self {
            boards,
            session,
            since_use: 0,
            since_reminder: 0,
            used: false,
            started: !past.is_empty(),
        }
    }
}

impl Reminders for TaskReminders {
    fn after(&mut self, _step: Step<'_>) -> Option<String> {
        if !std::mem::replace(&mut self.started, true) {
            return None;
        }
        self.since_reminder += 1;
        self.since_use = match std::mem::take(&mut self.used) {
            true => 0,
            false => self.since_use + 1,
        };
        if self.since_use < TASK_TURNS || self.since_reminder < TASK_TURNS {
            return None;
        }
        self.since_reminder = 0;
        let tasks = self.boards.lines(&self.session);
        Some(match tasks.is_empty() {
            true => TASK_REMINDER.to_owned(),
            false => format!(
                "{TASK_REMINDER}\n\nHere are the existing tasks:\n{}",
                tasks.join("\n")
            ),
        })
    }

    fn called(&mut self, _id: &str, tool: &str, _input: &Value) {
        if matches!(tool, "TaskCreate" | "TaskUpdate") {
            self.used = true;
        }
    }
}

/// Reminders one after the other, in one system message.
pub struct Chained(pub Vec<Box<dyn Reminders>>);

impl Reminders for Chained {
    fn after(&mut self, step: Step<'_>) -> Option<String> {
        let parts = self
            .0
            .iter_mut()
            .filter_map(|reminders| reminders.after(step))
            .collect::<Vec<_>>();
        (!parts.is_empty()).then(|| parts.join("\n\n"))
    }

    fn called(&mut self, id: &str, tool: &str, input: &Value) {
        for reminders in &mut self.0 {
            reminders.called(id, tool, input);
        }
    }

    fn answered(&mut self, results: &[ContentBlock]) {
        for reminders in &mut self.0 {
            reminders.answered(results);
        }
    }

    fn summarized(&mut self) {
        for reminders in &mut self.0 {
            reminders.summarized();
        }
    }
}
