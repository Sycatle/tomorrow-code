//! What the Router learns from (ADR 0014): how each step of a session ended, journaled with the
//! cell it counts in, and the decisions of the Router with their calculation.
//!
//! A cell is a (type of step, model, effort); a step succeeds when it ends without an interrupt,
//! an error or a cancel, and with its proofs green when it has some. A rewind or a failed proof
//! that follows takes the success of the step it judges back: the journal counts it a failure.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tmrw_provider::Effort;

/// The five types of step the effort and the Router key on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepKind {
    Plan,
    FirstAttempt,
    ToolLoop,
    /// After a step that failed.
    Debug,
    /// Proof and review.
    Proof,
}

impl StepKind {
    pub fn as_str(self) -> &'static str {
        match self {
            StepKind::Plan => "plan",
            StepKind::FirstAttempt => "first_attempt",
            StepKind::ToolLoop => "tool_loop",
            StepKind::Debug => "debug",
            StepKind::Proof => "proof",
        }
    }
}

/// How a step ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepEnd {
    Done,
    Interrupted,
    Error,
    /// The session closed under it.
    Cancelled,
    /// The step that ended done was taken back by a rewind.
    Rewound,
    /// The proofs of the step that ended done failed.
    ProofsFailed,
}

impl StepEnd {
    pub fn as_str(self) -> &'static str {
        match self {
            StepEnd::Done => "done",
            StepEnd::Interrupted => "interrupted",
            StepEnd::Error => "error",
            StepEnd::Cancelled => "cancelled",
            StepEnd::Rewound => "rewound",
            StepEnd::ProofsFailed => "proofs_failed",
        }
    }

    /// What the end adds to the successes and the failures of its cell: a rewind or a failed
    /// proof turns the success of the step it judges into a failure.
    pub fn tally(self) -> (i64, i64) {
        match self {
            StepEnd::Done => (1, 0),
            StepEnd::Interrupted | StepEnd::Error | StepEnd::Cancelled => (0, 1),
            StepEnd::Rewound | StepEnd::ProofsFailed => (-1, 1),
        }
    }
}

/// Where the P(success) of a pair (model, effort) is counted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouteCell {
    pub step: StepKind,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<Effort>,
}

/// The successes and failures counted in a cell, kept for good.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CellTally {
    pub cell: RouteCell,
    pub successes: u64,
    pub failures: u64,
}

/// How one step of a session ended, in its cell.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepOutcome {
    pub cell: RouteCell,
    pub end: StepEnd,
    /// The calls to the model the step made.
    pub calls: u32,
    /// The decision of the Router the step followed, by its number in the journal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<u64>,
}

/// A decision of the Router: the cell it chose for a step, and the calculation that led to it,
/// as the Router lays it out.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RouteDecision {
    pub chosen: RouteCell,
    pub calculation: Value,
}

/// The steps of a session as they go: what the next one is, and the last one that ended done,
/// which a rewind takes back.
#[derive(Debug, Default)]
pub(crate) struct StepLog {
    /// The calls of the session when the step in progress began.
    calls_at_start: u32,
    /// The last step ended in a failure.
    failed: bool,
    /// The last step, when it ended done and nothing took it back since.
    done: Option<StepOutcome>,
}

impl StepLog {
    /// A step begins, the session having made `calls` calls to the model so far.
    pub(crate) fn begin(&mut self, calls: u32) {
        self.calls_at_start = calls;
    }

    /// The type of the step that begins, by how the last one ended.
    pub(crate) fn next_kind(&self) -> StepKind {
        if self.failed {
            StepKind::Debug
        } else {
            StepKind::FirstAttempt
        }
    }

    /// The step that began ends as `end` on `model` at `effort`, the session having made `calls`
    /// calls to the model so far: its outcome, to journal.
    pub(crate) fn end(
        &mut self,
        end: StepEnd,
        model: &str,
        effort: Option<Effort>,
        calls: u32,
    ) -> StepOutcome {
        let made = calls.saturating_sub(self.calls_at_start);
        let step = match (self.failed, made) {
            (true, _) => StepKind::Debug,
            (false, 0 | 1) => StepKind::FirstAttempt,
            (false, _) => StepKind::ToolLoop,
        };
        let outcome = StepOutcome {
            cell: RouteCell {
                step,
                model: model.to_owned(),
                effort,
            },
            end,
            calls: made,
            decision: None,
        };
        self.failed = end != StepEnd::Done;
        self.done = (end == StepEnd::Done).then(|| outcome.clone());
        outcome
    }

    /// A rewind or a failed proof judges the last step: the outcome that takes its success back,
    /// `None` when it had none.
    pub(crate) fn judged(&mut self, end: StepEnd) -> Option<StepOutcome> {
        let done = self.done.take()?;
        self.failed = true;
        Some(StepOutcome {
            end,
            calls: 0,
            ..done
        })
    }
}
