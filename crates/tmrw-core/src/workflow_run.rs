//! A workflow run in the engine (P4-4e): every `agent()` of the script is a fresh subagent, its
//! result is journaled by position, and a run that resumes another reads the positional cache
//! as Claude Code does: reuse up to the first call that failed, changed, was added, removed,
//! reordered or never started. A call refused by the quota, or still running at the stop, runs
//! again without cutting the reuse that follows.

use std::sync::Mutex;
use std::sync::PoisonError;
use std::sync::atomic::{AtomicU32, Ordering};

use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tmrw_repl::AgentRunner;

/// How a call of `agent()` ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallStatus {
    Done,
    Failed,
    /// The quota refused it.
    Refused,
    /// It was running when the run stopped.
    Interrupted,
}

/// One `agent()` call of a run, as the journal keeps it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordedCall {
    /// Its rank among the calls of the script, from 0, in the order the script made them.
    pub position: u32,
    /// The options the script gave, as text: a changed call has another one.
    pub fingerprint: String,
    pub status: CallStatus,
    /// The result when it is done, the error otherwise.
    pub outcome: Value,
}

/// Where the calls of a run are journaled.
pub trait CallLog: Sync {
    fn record(&self, call: &RecordedCall);
}

/// Why a subagent did not return a result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchFailure {
    pub status: CallStatus,
    pub message: String,
}

/// What starts a new subagent, with the budget of the parent and the adaptive concurrency of
/// the task graph.
pub trait AgentLauncher: Sync {
    fn launch(&self, options: Value) -> BoxFuture<'_, Result<Value, LaunchFailure>>;
}

/// The [`AgentRunner`] of a workflow run: positional cache, journal, launcher.
pub struct WorkflowRunner<'a> {
    launcher: &'a dyn AgentLauncher,
    log: &'a dyn CallLog,
    /// The calls of the run being resumed, by position; empty for a new run.
    prior: Vec<RecordedCall>,
    next: AtomicU32,
    /// The position from which nothing is read from the cache any more.
    cut: Mutex<bool>,
    phases: Mutex<Vec<String>>,
}

impl<'a> WorkflowRunner<'a> {
    pub fn new(
        launcher: &'a dyn AgentLauncher,
        log: &'a dyn CallLog,
        prior: Vec<RecordedCall>,
    ) -> Self {
        Self {
            launcher,
            log,
            prior,
            next: AtomicU32::new(0),
            cut: Mutex::new(false),
            phases: Mutex::new(Vec::new()),
        }
    }

    /// The phases the script entered, in order.
    pub fn phases(&self) -> Vec<String> {
        self.phases
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The result kept at `position` when the call is the same and the reuse is not cut.
    fn cached(&self, position: u32, fingerprint: &str) -> Option<Value> {
        let mut cut = self.cut.lock().unwrap_or_else(PoisonError::into_inner);
        if *cut {
            return None;
        }
        let kept = self.prior.iter().find(|call| call.position == position);
        match kept {
            Some(call) if call.status == CallStatus::Done && call.fingerprint == fingerprint => {
                Some(call.outcome.clone())
            }
            Some(call) if matches!(call.status, CallStatus::Refused | CallStatus::Interrupted) => {
                None
            }
            _ => {
                *cut = true;
                None
            }
        }
    }
}

impl AgentRunner for WorkflowRunner<'_> {
    fn agent(&self, options: Value) -> BoxFuture<'_, Result<Value, String>> {
        let position = self.next.fetch_add(1, Ordering::SeqCst);
        let fingerprint = options.to_string();
        let cached = self.cached(position, &fingerprint);
        Box::pin(async move {
            if let Some(result) = cached {
                self.log.record(&RecordedCall {
                    position,
                    fingerprint,
                    status: CallStatus::Done,
                    outcome: result.clone(),
                });
                return Ok(result);
            }
            let (status, outcome, answer) = match self.launcher.launch(options).await {
                Ok(result) => (CallStatus::Done, result.clone(), Ok(result)),
                Err(failure) => (
                    failure.status,
                    Value::String(failure.message.clone()),
                    Err(failure.message),
                ),
            };
            self.log.record(&RecordedCall {
                position,
                fingerprint,
                status,
                outcome,
            });
            answer
        })
    }

    fn phase(&self, title: String) {
        self.phases
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(title);
    }
}
