//! What a tree of sessions costs: the session, its subagents at any depth, and the calls the host
//! makes for it (`prompt` and `agent` hooks, the judge, `/btw`), each at the list prices of its own
//! model, against the budget of the session when one is set. At 100 % of the budget the session
//! concludes, in a turn without tools; at 120 % it stops.

use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use tmrw_provider::Usage;

use crate::gauge::{Gauge, Severity};

/// Where the session concludes, in shares of its budget.
const CONCLUDE: f64 = 1.0;
/// Where the session stops.
const STOP: f64 = 1.2;

/// What the tree of a session has spent so far, in dollars at list prices, and its budget.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct TreeCost {
    spent_usd: f64,
    /// `None`: no budget is set.
    limit_usd: Option<f64>,
}

/// What the budget asks of the session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum BudgetStage {
    /// Below the budget, or no budget: the session works.
    Within,
    /// From 100 %: the next call concludes, without tools.
    Conclude,
    /// From 120 %: no call any more.
    Stop,
}

impl TreeCost {
    pub fn new(spent_usd: f64, limit_usd: Option<f64>) -> Self {
        Self {
            spent_usd,
            limit_usd: limit_usd.filter(|limit| limit.is_finite() && *limit > 0.0),
        }
    }

    pub fn spent_usd(&self) -> f64 {
        self.spent_usd
    }

    pub fn limit_usd(&self) -> Option<f64> {
        self.limit_usd
    }

    /// What was spent of the budget, past 1 once it is exceeded; `None` without a budget.
    pub fn share(&self) -> Option<f64> {
        self.limit_usd.map(|limit| self.spent_usd / limit)
    }

    /// The share as a gauge, full at the budget.
    pub fn gauge(&self) -> Option<Gauge> {
        self.share().map(Gauge::of)
    }

    /// The share in whole percent, rounded down, past 100 once the budget is exceeded.
    pub fn percent(&self) -> Option<u16> {
        self.share()
            .map(|share| (share * 100.0).floor().clamp(0.0, f64::from(u16::MAX)) as u16)
    }

    /// How loud the cost shows: not at all without a budget or below 50 %, grey from 50 %, amber
    /// from 85 %, red from 100 %.
    pub fn severity(&self) -> Severity {
        match self.percent() {
            Some(100..) => Severity::Critical,
            Some(85..) => Severity::Warning,
            Some(50..) => Severity::Shown,
            _ => Severity::Quiet,
        }
    }

    pub fn stage(&self) -> BudgetStage {
        match self.share() {
            Some(share) if share >= STOP => BudgetStage::Stop,
            Some(share) if share >= CONCLUDE => BudgetStage::Conclude,
            _ => BudgetStage::Within,
        }
    }

    /// What the model is told, as a system message, before the call that concludes.
    pub(crate) fn conclusion(&self) -> String {
        format!(
            "The budget of this session is spent: ${:.2} of ${:.2}, subagents included. Do not \
             start anything new and call no tool. Conclude now, in this answer: say what is done, \
             what is not, and what the next step would be.",
            self.spent_usd,
            self.limit_usd.unwrap_or_default()
        )
    }

    /// The error that ends a turn once the session is stopped.
    pub(crate) fn stopped(&self) -> String {
        format!(
            "Stopped: the session and its subagents spent ${:.2}, past 120% of its budget of ${:.2}",
            self.spent_usd,
            self.limit_usd.unwrap_or_default()
        )
    }
}

/// What the tool result of a call the concluding turn refuses says.
pub(crate) const NOT_RUN: &str =
    "Not run: the budget of the session is spent. Conclude without tools.";

/// Where the inbox and the model hear of a ticket's budget, in shares of it.
const WARN: f64 = 0.8;

/// The budget of the ticket a session works on: what its other sessions already spent counts
/// with the tree of this one. At 80 % the model is told and an inbox entry of kind budget waits
/// for the person; at 100 % the session concludes and stops cleanly, its journal and worktree
/// kept for a later session of the ticket.
#[derive(Debug, Clone, PartialEq)]
pub struct TicketBudget {
    reference: String,
    project: String,
    limit_usd: f64,
    prior_usd: f64,
}

impl TicketBudget {
    /// `prior_usd` is what the earlier sessions of the ticket cost, `project` the directory the
    /// inbox entry belongs to.
    pub fn new(
        reference: impl Into<String>,
        project: impl Into<String>,
        limit_usd: f64,
        prior_usd: f64,
    ) -> Self {
        Self {
            reference: reference.into(),
            project: project.into(),
            limit_usd,
            prior_usd,
        }
    }

    pub fn limit_usd(&self) -> f64 {
        self.limit_usd
    }

    pub fn prior_usd(&self) -> f64 {
        self.prior_usd
    }

    /// Whether `cost` reached 80 % of the budget of the ticket.
    pub(crate) fn warns(cost: &TreeCost) -> bool {
        cost.share().is_some_and(|share| share >= WARN)
    }

    pub(crate) fn reference(&self) -> &str {
        &self.reference
    }

    pub(crate) fn project(&self) -> &str {
        &self.project
    }

    /// What the model is told once the threshold is crossed.
    pub(crate) fn warning(&self, cost: &TreeCost) -> String {
        format!(
            "80% of the budget of ticket {} is spent: ${:.2} of ${:.2}, earlier sessions \
             included. Finish what is under way and keep the rest for a later session.",
            self.reference,
            cost.spent_usd(),
            self.limit_usd
        )
    }

    /// What the inbox entry asks the person.
    pub(crate) fn parked(
        &self,
        session: crate::SessionId,
        cost: &TreeCost,
    ) -> crate::inbox::Parked {
        crate::inbox::Parked {
            session,
            project: self.project.clone(),
            kind: crate::inbox::InboxKind::Budget,
            question: serde_json::json!({
                "scope": "ticket",
                "ticket": self.reference,
                "threshold": 80,
                "spent_usd": cost.spent_usd(),
                "limit_usd": self.limit_usd,
            }),
            recommendation: None,
            reversible: false,
        }
    }
}

/// The counter a session shares with its subagents and the calls made for it.
#[derive(Clone, Default)]
pub(crate) struct CostCounter {
    spent_usd: Arc<Mutex<f64>>,
    limit_usd: Option<f64>,
}

impl CostCounter {
    pub(crate) fn new(limit_usd: Option<f64>) -> Self {
        Self {
            spent_usd: Arc::default(),
            limit_usd,
        }
    }

    /// Counts a call to `model` that cost `usage`; what the tree spent now, or `None` when the
    /// model has no known price and nothing was counted.
    /// Starts the counter at what the earlier sessions of the ticket spent.
    pub(crate) fn starting_at(self, prior_usd: f64) -> Self {
        *self
            .spent_usd
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = prior_usd;
        self
    }

    pub(crate) fn add(&self, model: &str, usage: Usage) -> Option<TreeCost> {
        let cost = usage.call_cost_usd(model)?;
        let mut spent = self
            .spent_usd
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *spent += cost;
        Some(TreeCost::new(*spent, self.limit_usd))
    }

    pub(crate) fn now(&self) -> TreeCost {
        let spent = *self
            .spent_usd
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        TreeCost::new(spent, self.limit_usd)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_budget_concludes_at_100_percent_and_stops_at_120() {
        let at = |spent| TreeCost::new(spent, Some(10.0));
        assert_eq!(at(4.9).severity(), Severity::Quiet);
        assert_eq!(at(5.0).severity(), Severity::Shown);
        assert_eq!(at(8.5).severity(), Severity::Warning);
        assert_eq!(at(9.99).stage(), BudgetStage::Within);
        assert_eq!(at(10.0).stage(), BudgetStage::Conclude);
        assert_eq!(at(10.0).severity(), Severity::Critical);
        assert_eq!(at(12.0).stage(), BudgetStage::Stop);
        assert_eq!(at(12.0).percent(), Some(120));
        let free = TreeCost::new(1_000.0, None);
        assert_eq!(free.stage(), BudgetStage::Within);
        assert_eq!(free.severity(), Severity::Quiet);
    }

    #[test]
    fn the_counter_adds_the_calls_at_the_price_of_their_model() {
        let usage = Usage {
            input_tokens: 1_000_000,
            ..Usage::default()
        };
        let counter = CostCounter::new(Some(1.0));
        assert_eq!(counter.add("local-model", usage), None);
        let once = counter.add("claude-sonnet-4-5", usage).unwrap();
        let twice = counter.clone().add("claude-sonnet-4-5", usage).unwrap();
        assert!(twice.spent_usd() > once.spent_usd());
        assert_eq!(counter.now(), twice);
    }
}
