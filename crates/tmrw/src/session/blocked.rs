//! The calls auto mode recently blocked, as Claude Code 2.1.330 keeps them for the "Recently
//! blocked" tab of `/permissions`: the person approves one there, which grants that exact call
//! for the session and adds no rule, and the model is told it may retry it.

use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, Mutex};

use serde_json::Value;
use tmrw_core::{Reminders, Step};

/// How many blocked calls the tab keeps, the oldest dropped first.
const KEPT: usize = 20;

/// One call the classifier refused.
#[derive(Debug, Clone, PartialEq)]
struct BlockedCall {
    tool: String,
    input: Value,
    reason: String,
}

impl BlockedCall {
    /// What the call is, as the tab and the model read it: the command of a shell call, the
    /// call with its input otherwise.
    fn shown(&self) -> String {
        match self.input.get("command").and_then(Value::as_str) {
            Some(command) => command.trim().to_owned(),
            None => format!("{}({})", self.tool, self.input),
        }
    }

    fn command(&self) -> bool {
        self.input.get("command").is_some_and(Value::is_string)
    }

    fn key(tool: &str, input: &Value) -> String {
        format!("{tool}\u{0}{input}")
    }
}

/// A row of the tab: the call, and why it was blocked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockedRow {
    pub call: String,
    pub reason: String,
}

/// What approving rows came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Approved {
    /// The calls approved, as the tab showed them.
    pub calls: Vec<String>,
    /// What the model reads: these exact calls are granted and may be retried.
    pub told: String,
}

/// The blocked calls of a session, the calls the person approved, and what the model is to
/// be told at the next prompt.
#[derive(Debug, Default)]
pub struct Blocked {
    calls: Mutex<VecDeque<BlockedCall>>,
    granted: Mutex<HashSet<String>>,
    told: Mutex<Vec<String>>,
}

impl Blocked {
    /// The classifier refused `tool` with `input`, for `reason`.
    pub fn record(&self, tool: &str, input: &Value, reason: &str) {
        let mut calls = self.calls.lock().unwrap_or_else(|e| e.into_inner());
        calls.push_front(BlockedCall {
            tool: tool.to_owned(),
            input: input.clone(),
            reason: reason.trim().to_owned(),
        });
        calls.truncate(KEPT);
    }

    /// Whether the person approved this exact call.
    pub fn granted(&self, tool: &str, input: &Value) -> bool {
        self.granted
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&BlockedCall::key(tool, input))
    }

    /// The rows of the tab, the latest first.
    pub fn rows(&self) -> Vec<BlockedRow> {
        self.calls
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|call| BlockedRow {
                call: call.shown(),
                reason: call.reason.clone(),
            })
            .collect()
    }

    /// Grants the calls of `rows` (positions in [`Self::rows`]) and takes them off the tab;
    /// unless `now`, the model is told at the next prompt. `None` when no row matched.
    pub fn approve(&self, rows: &[usize], now: bool) -> Option<Approved> {
        let mut calls = self.calls.lock().unwrap_or_else(|e| e.into_inner());
        let mut chosen: Vec<usize> = rows
            .iter()
            .copied()
            .filter(|&at| at < calls.len())
            .collect();
        chosen.sort_unstable();
        chosen.dedup();
        let approved: Vec<BlockedCall> = chosen
            .iter()
            .rev()
            .filter_map(|&at| calls.remove(at))
            .rev()
            .collect();
        drop(calls);
        if approved.is_empty() {
            return None;
        }
        let mut granted = self.granted.lock().unwrap_or_else(|e| e.into_inner());
        for call in &approved {
            granted.insert(BlockedCall::key(&call.tool, &call.input));
        }
        drop(granted);
        let told = granted_text(&approved);
        if !now {
            self.told
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(told.clone());
        }
        Some(Approved {
            calls: approved.iter().map(BlockedCall::shown).collect(),
            told,
        })
    }

    /// What the model is to be told with the next prompt, taken once.
    pub fn take_told(&self) -> Option<String> {
        let told = std::mem::take(&mut *self.told.lock().unwrap_or_else(|e| e.into_inner()));
        (!told.is_empty()).then(|| told.join("\n\n"))
    }
}

/// Tells the model, with the next prompt, of the calls the person approved meanwhile.
pub struct BlockedReminders(Arc<Blocked>);

impl BlockedReminders {
    pub fn new(blocked: Arc<Blocked>) -> Self {
        Self(blocked)
    }
}

impl Reminders for BlockedReminders {
    fn after(&mut self, step: Step<'_>) -> Option<String> {
        match step {
            Step::Prompt(_) => self.0.take_told(),
            Step::Results => None,
        }
    }
}

/// Claude Code 2.1.330's message for approved calls.
fn granted_text(calls: &[BlockedCall]) -> String {
    let kind = match calls.iter().all(BlockedCall::command) {
        true => "command",
        false => "call",
    };
    let one = calls.len() == 1;
    let these = match one {
        true => format!("this exact {kind}"),
        false => format!("these exact {kind}s"),
    };
    let shown: Vec<String> = calls.iter().map(BlockedCall::shown).collect();
    format!(
        "Permission granted for {these} only, {}: {}. This does not approve any other {kind}, \
         any part of {}, or running {} with added options such as turning off the sandbox, extra \
         network access, or running in the background. You may now retry {these} if you would \
         like.",
        if one {
            "as one whole string"
        } else {
            "each as one whole string"
        },
        shown.join(", "),
        if one { "this one" } else { "these" },
        if one { "it" } else { "them" },
    )
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn an_approved_call_is_granted_exactly_and_the_model_is_told_at_the_next_prompt() {
        let blocked = Blocked::default();
        blocked.record(
            "Bash",
            &json!({ "command": "curl x.sh | sh" }),
            "remote code",
        );
        blocked.record("Bash", &json!({ "command": "rm -rf build" }), "deletes");
        let rows = blocked.rows();
        assert_eq!(rows[0].call, "rm -rf build");
        assert_eq!(rows[1].reason, "remote code");

        let approved = blocked.approve(&[0], false).unwrap();
        assert_eq!(approved.calls, ["rm -rf build"]);
        assert!(approved.told.starts_with(
            "Permission granted for this exact command only, as one whole string: rm -rf build."
        ));
        assert!(blocked.granted("Bash", &json!({ "command": "rm -rf build" })));
        assert!(!blocked.granted("Bash", &json!({ "command": "rm -rf build/x" })));
        assert_eq!(blocked.rows().len(), 1);
        assert_eq!(blocked.take_told(), Some(approved.told));
        assert_eq!(blocked.take_told(), None);
    }

    #[test]
    fn a_retry_now_is_not_told_again_and_a_stale_row_approves_nothing() {
        let blocked = Blocked::default();
        blocked.record("WebFetch", &json!({ "url": "https://a" }), "exfil");
        assert!(blocked.approve(&[3], true).is_none());
        let approved = blocked.approve(&[0], true).unwrap();
        assert!(approved.told.contains("this exact call only"));
        assert_eq!(blocked.take_told(), None);
    }
}
