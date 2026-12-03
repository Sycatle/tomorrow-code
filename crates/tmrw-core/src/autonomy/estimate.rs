//! The estimate of a plan before it starts: the expected cost of the Router (ADR 0014) for the
//! pair (model, effort) it picks in each phase of a PR, summed over the PRs of the plan. It is
//! told in the announcement line and journaled with its calculation; at the end of the work the
//! real cost is set against it. An estimate above the budget left is a decision for the inbox.

use serde_json::{Value, json};
use tmrw_provider::Effort;

use super::GoalPlan;
use crate::route::{CellTally, RouteCell, RouteDecision, StepKind};
use crate::router::{Router, Situation};

/// The phases of a PR, each with its own pair.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Plan,
    Execution,
    Proof,
    Review,
}

impl Phase {
    const ALL: [Phase; 4] = [Phase::Plan, Phase::Execution, Phase::Proof, Phase::Review];

    pub fn as_str(self) -> &'static str {
        match self {
            Phase::Plan => "plan",
            Phase::Execution => "execution",
            Phase::Proof => "proof",
            Phase::Review => "review",
        }
    }

    fn step(self) -> StepKind {
        match self {
            Phase::Plan => StepKind::Plan,
            Phase::Execution => StepKind::FirstAttempt,
            Phase::Proof | Phase::Review => StepKind::Proof,
        }
    }

    /// The tokens already in the context when the phase begins.
    fn context_tokens(self) -> u64 {
        match self {
            Phase::Plan => 20_000,
            Phase::Execution => 60_000,
            Phase::Proof => 40_000,
            Phase::Review => 30_000,
        }
    }
}

/// The pair chosen for a phase and what one PR spends in it, in dollars at list price.
#[derive(Debug, Clone, PartialEq)]
pub struct PhaseEstimate {
    pub phase: Phase,
    pub model: String,
    pub effort: Option<Effort>,
    pub expected_usd: f64,
    pub p_success: f64,
}

/// The expected cost of a plan.
#[derive(Debug, Clone, PartialEq)]
pub struct Estimate {
    prs: usize,
    phases: Vec<PhaseEstimate>,
}

impl Estimate {
    /// The estimate of `plan` among `candidates`, `None` when no pair has known prices.
    pub fn of(
        plan: &GoalPlan,
        router: &Router,
        candidates: &[(String, Option<Effort>)],
        tallies: &[CellTally],
    ) -> Option<Self> {
        let mut phases = Vec::new();
        for phase in Phase::ALL {
            let situation = Situation {
                step: phase.step(),
                model: candidates.first()?.0.clone(),
                context_tokens: phase.context_tokens(),
                cache_warm: true,
                long_ttl: false,
                quota: None,
            };
            let decision = router.decide(&situation, candidates, tallies, &[])?;
            let row = decision.calculation["candidates"]
                .as_array()?
                .iter()
                .find(|row| {
                    row["model"] == decision.chosen.model.as_str()
                        && row["effort"] == json!(decision.chosen.effort)
                })?;
            phases.push(PhaseEstimate {
                phase,
                model: decision.chosen.model,
                effort: decision.chosen.effort,
                expected_usd: row["expected"].as_f64()?,
                p_success: row["p_success"].as_f64()?,
            });
        }
        Some(Self {
            prs: plan.prs.len(),
            phases,
        })
    }

    /// The expected cost of the whole plan.
    pub fn total_usd(&self) -> f64 {
        self.prs as f64 * self.phases.iter().map(|p| p.expected_usd).sum::<f64>()
    }

    /// The line the announcement carries: the sum and the pair of each phase.
    pub fn announcement(&self) -> String {
        let pairs: Vec<String> = self
            .phases
            .iter()
            .map(|p| match p.effort {
                Some(effort) => format!("{} {} {}", p.phase.as_str(), p.model, effort.as_str()),
                None => format!("{} {}", p.phase.as_str(), p.model),
            })
            .collect();
        format!(
            "estimate ~${:.2} for {} PR(s): {}",
            self.total_usd(),
            self.prs,
            pairs.join(", ")
        )
    }

    /// Whether the estimate goes past the budget left of the ticket or of the goal.
    pub fn exceeds(&self, remaining_usd: Option<f64>) -> bool {
        remaining_usd.is_some_and(|left| self.total_usd() > left)
    }

    /// The gap to the real cost at the end of the work, as a ratio: 0.2 is a fifth above.
    pub fn gap(&self, actual_usd: f64) -> Option<f64> {
        let total = self.total_usd();
        (total > 0.0).then(|| (actual_usd - total) / total)
    }

    /// The estimate and its calculation, for the journal.
    pub fn journaled(&self) -> RouteDecision {
        let plan = &self.phases[0];
        RouteDecision {
            chosen: RouteCell {
                step: StepKind::Plan,
                model: plan.model.clone(),
                effort: plan.effort,
            },
            calculation: json!({
                "estimate": true,
                "prs": self.prs,
                "total_usd": self.total_usd(),
                "phases": self.phases.iter().map(|p| json!({
                    "phase": p.phase.as_str(),
                    "model": p.model,
                    "effort": p.effort,
                    "expected_usd": p.expected_usd,
                    "p_success": p.p_success,
                })).collect::<Vec<Value>>(),
            }),
        }
    }
}
