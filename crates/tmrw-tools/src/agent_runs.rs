//! How a subagent's run ended, as the journal keeps it beside its transcript, and the background
//! subagents that `TaskStop` reaches by agent ID or by name, as in Claude Code 2.1.330.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use serde::{Deserialize, Serialize};
use tokio::sync::Notify;

/// Who stopped a subagent before it finished.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StoppedBy {
    /// A person, who stopped every background task.
    Person,
    /// The model, with `TaskStop`.
    TaskStop,
    /// The run that launched it ended first: its turn was interrupted, or it was stopped itself.
    Parent,
    /// The process that ran it exited first.
    ProcessExit,
}

/// How the run of a subagent ended. A subagent whose journal holds none never ended in the
/// process that ran it: that process was killed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum SubagentEnd {
    /// It finished its task with a report.
    Completed,
    Stopped {
        by: StoppedBy,
    },
    /// It made the model calls its `maxTurns` allows, or the session's limit.
    MaxTurns,
    /// An error of the model's API ended it.
    Error {
        message: String,
    },
}

impl SubagentEnd {
    /// The name of the status, as the journal files it.
    pub fn status(&self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Stopped { .. } => "stopped",
            Self::MaxTurns => "max_turns",
            Self::Error { .. } => "error",
        }
    }
}

/// Who stopped a run that is dropped before its end: set by whoever stops it, read by the run as
/// it is dropped. A run dropped with nobody saying why went with the run that launched it.
#[derive(Clone, Default)]
pub struct StopCause(Arc<OnceLock<StoppedBy>>);

impl StopCause {
    /// The first cause set is the one kept.
    pub(crate) fn set(&self, by: StoppedBy) {
        let _ = self.0.set(by);
    }

    pub fn stopped_by(&self) -> StoppedBy {
        self.0.get().copied().unwrap_or(StoppedBy::Parent)
    }
}

/// What a background subagent watches to end when it is stopped on its own.
#[derive(Default)]
pub(crate) struct AgentStop {
    by: OnceLock<StoppedBy>,
    wake: Notify,
}

impl AgentStop {
    fn stop(&self, by: StoppedBy) {
        if self.by.set(by).is_ok() {
            // A permit: a run that is not waiting yet finds it.
            self.wake.notify_one();
        }
    }

    /// Resolves once the subagent is stopped, with who stopped it.
    pub(crate) async fn requested(&self) -> StoppedBy {
        loop {
            if let Some(by) = self.by.get() {
                return *by;
            }
            self.wake.notified().await;
        }
    }
}

struct AgentRun {
    /// The name the call gave it, if any.
    name: Option<String>,
    description: String,
    /// The session that launched it.
    launcher: String,
    stop: Arc<AgentStop>,
}

/// The background subagents of a session tree that run, by agent ID.
#[derive(Default)]
pub(crate) struct AgentRuns(Mutex<HashMap<String, AgentRun>>);

impl AgentRuns {
    /// `id` runs in the background for `launcher`, until [`Self::delist`].
    pub(crate) fn enlist(
        &self,
        id: &str,
        name: Option<String>,
        description: &str,
        launcher: &str,
    ) -> Arc<AgentStop> {
        let stop = Arc::new(AgentStop::default());
        let run = AgentRun {
            name,
            description: description.to_owned(),
            launcher: launcher.to_owned(),
            stop: stop.clone(),
        };
        self.lock().insert(id.to_owned(), run);
        stop
    }

    pub(crate) fn delist(&self, id: &str) {
        self.lock().remove(id);
    }

    /// Stops the subagent whose agent ID or name is `key`, and with it the background subagents it
    /// launched, at every depth. `None` when no running subagent answers to `key`; else the result
    /// of `TaskStop`.
    pub(crate) fn stop(&self, key: &str) -> Option<Result<String, String>> {
        let runs = self.lock();
        let id = match runs.get_key_value(key) {
            Some((id, _)) => id.clone(),
            None => {
                let named = runs
                    .iter()
                    .filter(|(_, run)| run.name.as_deref() == Some(key))
                    .map(|(id, _)| id.clone())
                    .collect::<Vec<_>>();
                match named.as_slice() {
                    [] => return None,
                    [id] => id.clone(),
                    _ => {
                        return Some(Err(format!(
                            "Several background agents are named '{key}': {}. Pass the agent \
                             ID instead.",
                            sorted(named).join(", ")
                        )));
                    }
                }
            }
        };
        let run = &runs[&id];
        run.stop.stop(StoppedBy::TaskStop);
        let mut launchers = vec![id.clone()];
        while let Some(launcher) = launchers.pop() {
            for (child, run) in runs.iter().filter(|(_, run)| run.launcher == launcher) {
                run.stop.stop(StoppedBy::Parent);
                launchers.push(child.clone());
            }
        }
        Some(Ok(format!(
            "Successfully stopped task: {id} ({})",
            runs[&id].description
        )))
    }

    /// Whether the subagent `id` runs in the background.
    pub(crate) fn runs(&self, id: &str) -> bool {
        self.lock().contains_key(id)
    }

    /// The running subagents, by agent ID, each with its name if it has one.
    pub(crate) fn listed(&self) -> Vec<String> {
        sorted(
            self.lock()
                .iter()
                .map(|(id, run)| match &run.name {
                    Some(name) => format!("{id} ({name})"),
                    None => id.clone(),
                })
                .collect(),
        )
    }

    /// The background subagents that run, as Claude Code's `background_tasks` of `Stop` lists
    /// them.
    pub(crate) fn in_flight(&self) -> Vec<serde_json::Value> {
        let mut tasks = self
            .lock()
            .iter()
            .map(|(id, run)| {
                serde_json::json!({
                    "id": id,
                    "type": "subagent",
                    "status": "running",
                    "description": crate::shell::clip(&run.description),
                })
            })
            .collect::<Vec<_>>();
        tasks.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
        tasks
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<String, AgentRun>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn sorted(mut items: Vec<String>) -> Vec<String> {
    items.sort();
    items
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_end_is_filed_under_its_status() {
        let stopped = SubagentEnd::Stopped {
            by: StoppedBy::TaskStop,
        };
        assert_eq!(
            serde_json::to_value(&stopped).unwrap(),
            serde_json::json!({"status": "stopped", "by": "task_stop"})
        );
        assert_eq!(stopped.status(), "stopped");
        let error = SubagentEnd::Error {
            message: "overloaded".into(),
        };
        let json = serde_json::to_string(&error).unwrap();
        assert_eq!(serde_json::from_str::<SubagentEnd>(&json).unwrap(), error);
    }

    #[test]
    fn a_run_dropped_with_no_cause_went_with_its_parent() {
        let cause = StopCause::default();
        assert_eq!(cause.stopped_by(), StoppedBy::Parent);
        cause.set(StoppedBy::TaskStop);
        cause.set(StoppedBy::Person);
        assert_eq!(cause.clone().stopped_by(), StoppedBy::TaskStop);
    }

    #[tokio::test]
    async fn a_stop_by_id_or_name_reaches_the_agent_and_those_it_launched() {
        let runs = AgentRuns::default();
        let parent = runs.enlist("a1", Some("scout".into()), "dig", "main");
        let child = runs.enlist("a2", None, "dig deeper", "a1");
        let grandchild = runs.enlist("a3", None, "dig deepest", "a2");
        let other = runs.enlist("a4", None, "elsewhere", "main");

        assert_eq!(runs.stop("nobody"), None);
        assert_eq!(
            runs.stop("scout"),
            Some(Ok("Successfully stopped task: a1 (dig)".into()))
        );

        assert_eq!(parent.requested().await, StoppedBy::TaskStop);
        assert_eq!(child.requested().await, StoppedBy::Parent);
        assert_eq!(grandchild.requested().await, StoppedBy::Parent);
        assert!(other.by.get().is_none(), "a sibling runs on");
        assert_eq!(runs.listed(), ["a1 (scout)", "a2", "a3", "a4"]);
        runs.delist("a2");
        assert_eq!(
            runs.stop("a4"),
            Some(Ok("Successfully stopped task: a4 (elsewhere)".into()))
        );
    }

    #[test]
    fn a_name_two_agents_share_asks_for_the_id() {
        let runs = AgentRuns::default();
        runs.enlist("a2", Some("scout".into()), "one", "main");
        runs.enlist("a1", Some("scout".into()), "two", "main");

        assert_eq!(
            runs.stop("scout"),
            Some(Err(
                "Several background agents are named 'scout': a1, a2. Pass the agent ID instead."
                    .into()
            ))
        );
    }
}
