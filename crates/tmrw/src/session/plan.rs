//! Which session a run starts or resumes. Reading is all [`SessionPlan::resolve`] does: a client
//! can show the past of the session before anything else of the session is wired.

use clap::ValueEnum;
use tmrw_context::{Environment, Instructions};
use tmrw_core::{JournaledEdit, JournaledMessage, ResumedHistory, SessionId};
use tmrw_provider::{ContentBlock, Message, Role, SharedMessage};
use tmrw_store::{Journal, Writer};

use tmrw_tools::TaskBoards;

use super::switcher::Opening;
use super::{Env, uuid};
use crate::cli::PermissionMode;
use crate::options::{RunOptions, SessionChoice};

/// The session to start or resume, and what the journal holds of it.
pub struct SessionPlan {
    id: String,
    cwd: String,
    journal: Journal,
    /// The messages of the resumed session, as the journal holds them; none for a new one.
    rows: Vec<JournaledMessage>,
    /// The context edits of the resumed session, in the order they were made.
    edits: Vec<JournaledEdit>,
    /// The permission mode the resumed session was last in, if it recorded one this version knows.
    left_mode: Option<PermissionMode>,
    /// The name `--name` gives the session, recorded once it opens.
    name: Option<String>,
    /// The session this one branches from (`--fork-session`), recorded once it opens.
    forked_from: Option<String>,
    /// The notifications of the background subagents whose end the resumed session never heard
    /// of, which it reads once it opens.
    unheard: Vec<String>,
}

fn open_journal(path: &std::path::Path) -> Result<Journal, String> {
    Journal::open(path).map_err(|error| format!("cannot open the journal: {error}"))
}

fn store_error(error: tmrw_store::Error) -> String {
    format!("cannot read the journal: {error}")
}

/// The mode `id` was last in, as [`SessionPlan::left_mode`] gives it.
fn left_mode(journal: &Journal, id: &str) -> Result<Option<PermissionMode>, String> {
    let mode = journal.permission_mode(id).map_err(store_error)?;
    Ok(mode.and_then(|mode| PermissionMode::from_str(&mode, false).ok()))
}

/// What a plan becomes once the session is opened in the journal.
pub(super) struct Opened {
    pub id: String,
    /// The sessions write through it from here on, the subagents included.
    pub writer: Writer,
    pub history: ResumedHistory,
}

impl SessionPlan {
    /// Opens the journal and resolves the session id: `--resume`, `--continue`, `--session-id` or
    /// a new one. Resuming keeps the session id, as Claude Code. Nothing is written. This is the
    /// plan of `-p`, which has no list to pick from: `--resume` needs a session.
    ///
    /// # Errors
    /// A message for the user: the journal cannot be read, or the session asked for is missing,
    /// unknown or already in use.
    pub fn resolve(options: &RunOptions, env: &Env) -> Result<Self, String> {
        if options.session() == &SessionChoice::Resume(String::new()) {
            return Err(
                "--resume requires a valid session ID when used with --print. \
                 Usage: tmrw -p --resume <session-id>"
                    .into(),
            );
        }
        Self::from_flags(options, env, open_journal(&env.journal)?)
            .map(|plan| plan.with_name(options.name()))
    }

    /// The session gets `name` once it opens.
    pub(super) fn with_name(mut self, name: Option<&str>) -> Self {
        self.name = name.map(str::to_owned);
        self
    }

    /// The session `term` names: its id, or part of its name in the sessions of `cwd`.
    fn lookup(journal: &Journal, cwd: &str, term: &str) -> Result<Option<String>, String> {
        if journal.has_session(term).map_err(store_error)? {
            return Ok(Some(term.to_owned()));
        }
        journal.session_named(cwd, term).map_err(store_error)
    }

    /// The plan of the terminal client: as [`Self::resolve`], except that a `--resume` without a
    /// session, or with a word that is no session of the journal, starts a new session and gives
    /// the search to pick a session with (empty for none).
    ///
    /// # Errors
    /// As [`Self::resolve`].
    pub fn resolve_or_pick(
        options: &RunOptions,
        env: &Env,
    ) -> Result<(Self, Option<String>), String> {
        let journal = open_journal(&env.journal)?;
        let cwd = env.cwd.to_string_lossy();
        let search = match options.session() {
            SessionChoice::Resume(term)
                if term.is_empty() || Self::lookup(&journal, &cwd, term)?.is_none() =>
            {
                Some(term.clone())
            }
            _ => None,
        };
        let plan = match search {
            Some(_) => Self::fresh(journal, env, None)?,
            None => Self::from_flags(options, env, journal)?,
        };
        Ok((plan.with_name(options.name()), search))
    }

    fn from_flags(options: &RunOptions, env: &Env, journal: Journal) -> Result<Self, String> {
        let cwd = env.cwd.to_string_lossy().into_owned();
        let id = match options.session() {
            SessionChoice::Resume(term) => Self::lookup(&journal, &cwd, term)?
                .ok_or_else(|| format!("No conversation found with session ID: {term}"))?,
            SessionChoice::FromPr(pr) => journal
                .session_for_pr(pr)
                .map_err(store_error)?
                .ok_or_else(|| format!("No session found linked to PR {pr}"))?,
            SessionChoice::Continue => journal
                .latest_session(&cwd)
                .map_err(store_error)?
                .ok_or("No conversation found to continue")?,
            SessionChoice::New(id) => return Self::fresh(journal, env, id.as_deref()),
        };
        let rows = journal.messages(&id).map_err(store_error)?;
        let edits = journal.context_edits(&id).map_err(store_error)?;
        let left_mode = left_mode(&journal, &id)?;
        let unheard = unheard_agents(&journal, &rows);
        // `--fork-session`: the conversation goes on in a branch; the resumed one stays.
        let (id, forked_from) = match options.fork() {
            None => (id, None),
            Some(fork) => {
                let fork = fork.map_or_else(uuid, str::to_owned);
                if journal.has_session(&fork).map_err(store_error)? {
                    return Err(format!("Session ID {fork} is already in use."));
                }
                (fork, Some(id))
            }
        };
        Ok(Self {
            id,
            cwd,
            journal,
            rows,
            edits,
            left_mode,
            name: None,
            forked_from,
            unheard,
        })
    }

    /// A new session, with the id `--session-id` gives it if any.
    fn fresh(journal: Journal, env: &Env, id: Option<&str>) -> Result<Self, String> {
        let id = id.map_or_else(uuid, str::to_owned);
        if journal.has_session(&id).map_err(store_error)? {
            return Err(format!("Session ID {id} is already in use."));
        }
        Ok(Self {
            id,
            cwd: env.cwd.to_string_lossy().into_owned(),
            journal,
            rows: Vec::new(),
            edits: Vec::new(),
            left_mode: None,
            name: None,
            forked_from: None,
            unheard: Vec::new(),
        })
    }

    /// A session for a client that is already running: `id` resumed, or a new session. Nothing is
    /// written.
    ///
    /// # Errors
    /// A message for the user: the journal cannot be read, or the session is unknown.
    pub(super) fn for_switch(
        journal: &std::path::Path,
        cwd: &str,
        id: Option<&str>,
    ) -> Result<Self, String> {
        let journal =
            Journal::open(journal).map_err(|error| format!("cannot open the journal: {error}"))?;
        let store_error = |error: tmrw_store::Error| format!("cannot read the journal: {error}");
        let Some(id) = id else {
            return Ok(Self {
                id: uuid(),
                cwd: cwd.to_owned(),
                journal,
                rows: Vec::new(),
                edits: Vec::new(),
                left_mode: None,
                name: None,
                forked_from: None,
                unheard: Vec::new(),
            });
        };
        let id = Self::lookup(&journal, cwd, id)?
            .ok_or_else(|| format!("No conversation found with session ID: {id}"))?;
        let rows = journal.messages(&id).map_err(store_error)?;
        let edits = journal.context_edits(&id).map_err(store_error)?;
        let left_mode = left_mode(&journal, &id)?;
        let unheard = unheard_agents(&journal, &rows);
        Ok(Self {
            id,
            cwd: cwd.to_owned(),
            journal,
            rows,
            edits,
            left_mode,
            name: None,
            forked_from: None,
            unheard,
        })
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    /// The call a `PreToolUse` hook deferred that the resumed session ends on, unanswered: the
    /// last one its journal holds, when the last message is the one that made it.
    pub fn deferred_call(&self) -> Option<tmrw_core::DeferredCall> {
        let id = self.forked_from.as_deref().unwrap_or(&self.id);
        let last = self.rows.last().filter(|row| row.role == Role::Assistant)?;
        let content = serde_json::from_str::<Vec<ContentBlock>>(&last.json).ok()?;
        let call = self
            .journal
            .security_events(id)
            .ok()?
            .into_iter()
            .rev()
            .find_map(|event| match event {
                tmrw_core::SecurityEvent::Deferred(call) => Some(call),
                _ => None,
            })?;
        content
            .iter()
            .any(|block| matches!(block, ContentBlock::ToolUse { id, .. } if *id == call.tool_use_id))
            .then_some(call)
    }

    /// The permission mode the resumed session was left in; `None` for a new session, or one
    /// journaled before the modes were, or whose mode this version does not know.
    pub fn left_mode(&self) -> Option<PermissionMode> {
        self.left_mode
    }

    /// Whether the session goes on from a past, and whether that past was in Code Mode, as the
    /// versions of its prompt say. `None` for a new session.
    pub fn past_code_mode(&self) -> Result<Option<bool>, String> {
        if self.rows.is_empty() {
            return Ok(None);
        }
        let versions = self
            .journal
            .prompt_versions(&self.id)
            .map_err(store_error)?;
        Ok(Some(super::code_mode::was_on(&versions)))
    }

    /// The messages of the resumed session without the context message and the notices the
    /// host gave the model, which the user never wrote; empty for a new session. A row that
    /// cannot be read stops the resume right after, in [`ResumedHistory::replay`], so it is
    /// skipped here.
    pub fn past(&self) -> Vec<Message> {
        self.rows
            .iter()
            .filter_map(|row| {
                let content = serde_json::from_str::<Vec<ContentBlock>>(&row.json).ok()?;
                let context = matches!(
                    content.first(),
                    Some(ContentBlock::Text { text, .. })
                        if Instructions::is_context(text) || Environment::is_environment(text)
                );
                let notice = row.role == Role::System
                    || !content.is_empty()
                        && content.iter().all(|block| {
                            matches!(block, ContentBlock::Text { text, .. }
                            if text.starts_with("<system-reminder>"))
                        });
                if context || notice {
                    return None;
                }
                Some(Message {
                    role: row.role,
                    content,
                })
            })
            .collect()
    }

    /// Where the session writes its working directory: in the environment block when it is new
    /// or its journal opens with one, at the end of the system prompt when it was journaled
    /// before the block existed, so that its prefix stays what the cache holds.
    pub(super) fn opening(&self) -> Opening {
        let Some(first) = self.rows.first() else {
            return Opening::Environment;
        };
        let has_environment = serde_json::from_str::<Vec<ContentBlock>>(&first.json)
            .is_ok_and(|content| {
                content.iter().any(|block| {
                    matches!(block, ContentBlock::Text { text, .. } if Environment::is_environment(text))
                })
            });
        match has_environment {
            true => Opening::Environment,
            false => Opening::SystemSuffix,
        }
    }

    /// Records the session in the journal under `account` and starts the writer the session uses.
    pub(super) fn open(self, env: &Env, boards: &TaskBoards) -> Result<Opened, String> {
        let (id, history) = self.begin(env.account.as_deref(), boards)?;
        let writer = Writer::start(&env.journal)
            .map_err(|error| format!("cannot open the journal: {error}"))?;
        Ok(Opened {
            id,
            writer,
            history,
        })
    }

    /// Records the session in the journal under `account`, for a client whose writer already
    /// runs. Returns the id and the history the session starts from. The task board of a resumed
    /// session is rebuilt in `boards` from every call its journal holds, compacted away or not.
    pub(super) fn begin(
        self,
        account: Option<&str>,
        boards: &TaskBoards,
    ) -> Result<(String, ResumedHistory), String> {
        let Self {
            id,
            cwd,
            journal,
            mut rows,
            edits,
            name,
            forked_from,
            unheard,
            ..
        } = self;
        let unheard = (!unheard.is_empty()).then(|| {
            SharedMessage::new(&Message {
                role: Role::User,
                content: unheard.into_iter().map(ContentBlock::text).collect(),
            })
        });
        if let Some(message) = &unheard {
            rows.push(JournaledMessage {
                role: Role::User,
                json: message.content_json().to_owned(),
            });
        }
        let calls = task_calls(&rows);
        boards.replay(
            &id,
            calls
                .iter()
                .map(|(tool, input, result)| (tool.as_str(), input, result.as_str())),
        );
        // Before anything is written: a journal that cannot be read leaves no trace.
        let history = ResumedHistory::replay(&SessionId(id.clone()), rows, edits)
            .map_err(|error| format!("cannot read the journal: {error}"))?;
        let cache_turns = journal
            .cache_turns(&id)
            .map_err(|error| format!("cannot read the journal: {error}"))?;
        let history = history.with_cache_turns(cache_turns);
        match &forked_from {
            Some(from) => journal.open_fork(&id, from, &cwd, account, None),
            None => journal.open_session_as(&id, &cwd, account),
        }
        .map_err(|error| format!("cannot write the journal: {error}"))?;
        if let Some(message) = &unheard {
            journal
                .append(&id, message)
                .map_err(|error| format!("cannot write the journal: {error}"))?;
        }
        if let Some(name) = name {
            journal
                .record_title(&id, tmrw_store::TitleKind::Custom, name.trim())
                .map_err(|error| format!("cannot write the journal: {error}"))?;
        }
        Ok((id, history))
    }
}

/// The notifications of the background subagents launched in `rows` that never reached the
/// session: the process that ran them ended before they did, or before their report reached it.
/// Those still running in this process, under a session switched away from, are left out.
fn unheard_agents(journal: &Journal, rows: &[JournaledMessage]) -> Vec<String> {
    let mut described = std::collections::HashMap::new();
    let mut launched = Vec::new();
    let mut heard = std::collections::HashSet::new();
    for row in rows {
        let Ok(blocks) = serde_json::from_str::<Vec<ContentBlock>>(&row.json) else {
            continue;
        };
        for block in blocks {
            let text = match block {
                ContentBlock::ToolUse { id, input, .. } => {
                    if let Some(description) = input["description"].as_str() {
                        described.insert(id, description.to_owned());
                    }
                    continue;
                }
                ContentBlock::ToolResult {
                    tool_use_id,
                    content,
                    is_error: false,
                } => {
                    let text = content.text();
                    let agent = text
                        .starts_with("Async agent launched")
                        .then(|| text.split_once("agentId: "))
                        .flatten()
                        .and_then(|(_, rest)| rest.split_whitespace().next());
                    if let Some(agent) = agent {
                        let description = described.get(&tool_use_id).cloned().unwrap_or_default();
                        launched.push((agent.to_owned(), description));
                    }
                    text
                }
                ContentBlock::Text { text, .. } => text,
                _ => continue,
            };
            for rest in text.split("<task-id>").skip(1) {
                if let Some((id, _)) = rest.split_once("</task-id>") {
                    heard.insert(id.to_owned());
                }
            }
        }
    }
    launched
        .into_iter()
        .filter(|(agent, _)| !heard.contains(agent) && !tmrw_core::subagent_runs(agent))
        .map(|(agent, description)| {
            let end = journal.subagent_end(&agent).ok().flatten();
            tmrw_tools::Finished::unheard_agent(&agent, &description, end.as_ref())
        })
        .collect()
}

/// The calls of the task tools in `rows`, with the text of the result each one got, in order.
/// A call that failed, or that has no result, is left out.
/// The tasks of the list of `session` that are not completed, one line each (`#id. [status]
/// subject`), read back from its journal.
pub(crate) fn open_tasks(journal: &Journal, session: &str) -> Vec<String> {
    let Ok(rows) = journal.messages(session) else {
        return Vec::new();
    };
    let calls = task_calls(&rows);
    let boards = TaskBoards::default();
    boards.replay(
        session,
        calls
            .iter()
            .map(|(tool, input, result)| (tool.as_str(), input, result.as_str())),
    );
    boards
        .lines(session)
        .into_iter()
        .filter(|line| !line.contains("[completed]"))
        .collect()
}

fn task_calls(rows: &[JournaledMessage]) -> Vec<(String, serde_json::Value, String)> {
    let mut asked = std::collections::HashMap::new();
    let mut calls = Vec::new();
    for row in rows {
        let Ok(blocks) = serde_json::from_str::<Vec<ContentBlock>>(&row.json) else {
            continue;
        };
        for block in blocks {
            match block {
                ContentBlock::ToolUse { id, name, input }
                    if matches!(name.as_str(), "TaskCreate" | "TaskUpdate") =>
                {
                    asked.insert(id, (name, input));
                }
                ContentBlock::ToolResult {
                    tool_use_id,
                    content,
                    is_error: false,
                } => {
                    if let Some((name, input)) = asked.remove(&tool_use_id) {
                        calls.push((name, input, content.text()));
                    }
                }
                _ => {}
            }
        }
    }
    calls
}

#[cfg(test)]
mod open_tasks_tests {
    use super::*;
    use serde_json::json;

    fn call(journal: &Journal, id: &str, tool: &str, input: serde_json::Value, result: &str) {
        let message = |role, block| {
            SharedMessage::new(&Message {
                role,
                content: vec![block],
            })
        };
        let use_ = ContentBlock::ToolUse {
            id: id.into(),
            name: tool.into(),
            input,
        };
        let done = ContentBlock::ToolResult {
            tool_use_id: id.into(),
            content: result.into(),
            is_error: false,
        };
        journal
            .append("s1", &message(Role::Assistant, use_))
            .unwrap();
        journal.append("s1", &message(Role::User, done)).unwrap();
    }

    #[test]
    fn the_open_tasks_of_a_session_are_read_back_from_its_journal() {
        let dir = tempfile::tempdir().unwrap();
        let journal = Journal::open(dir.path().join("journal.db")).unwrap();
        journal.open_session("s1", "/p").unwrap();
        let create = |subject: &str| json!({"subject": subject, "description": subject});
        call(
            &journal,
            "t1",
            "TaskCreate",
            create("Écrire"),
            "Task #1 created successfully: Écrire",
        );
        call(
            &journal,
            "t2",
            "TaskCreate",
            create("Livrer"),
            "Task #2 created successfully: Livrer",
        );
        call(
            &journal,
            "t3",
            "TaskUpdate",
            json!({"taskId": "1", "status": "completed"}),
            "Updated task #1 status",
        );
        assert_eq!(open_tasks(&journal, "s1"), ["#2. [pending] Livrer"]);
        assert!(open_tasks(&journal, "absent").is_empty());
    }

    #[test]
    fn background_agents_whose_end_never_reached_the_session_are_told_on_resume() {
        let dir = tempfile::tempdir().unwrap();
        let journal = Journal::open(dir.path().join("journal.db")).unwrap();
        journal.open_session("s1", "/p").unwrap();
        let launched = |agent: &str| {
            format!("Async agent launched successfully.\nagentId: {agent} (internal ID)")
        };
        for (call_id, agent) in [("t1", "a1"), ("t2", "a2"), ("t3", "a3")] {
            call(
                &journal,
                call_id,
                "Agent",
                json!({"description": agent}),
                &launched(agent),
            );
        }
        let heard = Message {
            role: Role::User,
            content: vec![ContentBlock::text(
                "<task-notification>\n<task-id>a3</task-id>\n</task-notification>",
            )],
        };
        journal.append("s1", &SharedMessage::new(&heard)).unwrap();
        journal.open_child_session("a1", "s1", "/p").unwrap();
        journal
            .record_subagent_end(
                "a1",
                &tmrw_tools::SubagentEnd::Stopped {
                    by: tmrw_tools::StoppedBy::Parent,
                },
            )
            .unwrap();

        let rows = journal.messages("s1").unwrap();
        let unheard = unheard_agents(&journal, &rows);
        assert_eq!(unheard.len(), 2, "{unheard:?}");
        assert!(unheard[0].contains("<task-id>a1</task-id>\n<status>killed</status>"));
        assert!(unheard[0].contains("Agent \"a1\" was stopped when the session's process ended"));
        // No end in the journal: the process was killed before it recorded one.
        assert!(unheard[1].contains("<task-id>a2</task-id>\n<status>killed</status>"));
    }
    #[test]
    fn a_session_reopened_by_a_switch_is_told_once_of_the_agents_it_never_heard_end() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal.db");
        let journal = Journal::open(&path).unwrap();
        journal.open_session("s1", "/p").unwrap();
        call(
            &journal,
            "t1",
            "Agent",
            json!({"description": "Chercher"}),
            "Async agent launched successfully.\nagentId: a1 (internal ID)",
        );

        let boards = TaskBoards::default();
        for _ in 0..2 {
            SessionPlan::for_switch(&path, "/p", Some("s1"))
                .unwrap()
                .begin(None, &boards)
                .unwrap();
        }

        let told = journal
            .messages("s1")
            .unwrap()
            .iter()
            .filter(|row| row.json.contains("<task-id>a1</task-id>"))
            .count();
        assert_eq!(told, 1);
    }
}
