//! The signals the Router asks a classifier (Jev, or the small model) for at the frontiers of a
//! session, never inside a step: at the first step of a request, whether it is ambiguous enough
//! to suggest the plan and which deferred tools it will need; at a masking, which old outputs are
//! still worth their place. In `shadow` they are journaled with the decision of the step and
//! change nothing; in `on` they are applied. The cost of asking is journaled with them.

use std::time::Duration;

use futures::future::BoxFuture;
use serde_json::{Value, json};

/// A deferred tool the classifier may preload: its name and the start of its description.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeferredBrief {
    pub name: String,
    pub description: String,
}

/// An old tool output a masking may spare: the call, its size and its start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MaskCandidate {
    pub tool_use_id: String,
    pub tool: String,
    pub bytes: usize,
    pub head: String,
}

/// What the classifier says of the first step of a request.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FirstStep {
    /// The request leaves the approach open: the plan is worth suggesting once.
    pub ambiguous: bool,
    /// The deferred tools to list up front.
    pub preload: Vec<String>,
}

/// An answer, with what it cost.
#[derive(Debug, Clone, PartialEq)]
pub struct Signal<T> {
    pub value: T,
    pub cost_usd: Option<f64>,
}

/// The classifier behind the signals. A failure is a signal that does not come: the Router goes on
/// without it.
pub trait RouterSignals: Send + Sync {
    /// The first step of the request `prompt`, with the deferred tools of the session.
    fn first_step<'a>(
        &'a self,
        prompt: &'a str,
        deferred: &'a [DeferredBrief],
    ) -> BoxFuture<'a, Result<Signal<FirstStep>, String>>;

    /// The outputs of `candidates` the masking should keep, by call id.
    fn spared<'a>(
        &'a self,
        prompt: &'a str,
        candidates: &'a [MaskCandidate],
    ) -> BoxFuture<'a, Result<Signal<Vec<String>>, String>>;
}

/// The most deferred tools and outputs one question lists.
pub(crate) const MOST_LISTED: usize = 24;
/// The most tools a preload lifts up front.
pub(crate) const MOST_PRELOADED: usize = 5;

/// What the journal keeps of an answer: its value, what it cost and how long it took.
pub(crate) fn journaled(
    kind: &str,
    value: Value,
    cost_usd: Option<f64>,
    latency: Duration,
    applied: bool,
) -> Value {
    json!({
        "signal": kind,
        "value": value,
        "cost_usd": cost_usd,
        "latency_ms": u64::try_from(latency.as_millis()).unwrap_or(u64::MAX),
        "applied": applied,
    })
}

/// What the model is told once, on an ambiguous request, when the plan mode is at hand.
pub(crate) const PLAN_HINT: &str = "This request leaves the approach open. Before editing, \
    consider calling EnterPlanMode to settle the approach with the user.";
