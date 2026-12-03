//! The Router (ADR 0014): for each step, the expected cost of every (model, effort) pair of the
//! tier of the provider, under a target of quality, journaled with its calculation.
//!
//! A pair costs the tokens its call bills given the state of the cache (read when the model stays
//! and the cache is warm, written again otherwise) plus the odds of a failure times the cost of
//! the redo. The currency is the quota of the subscription, weighted by how full its windows are
//! (a price that rises as they fill), or the dollars of an API key; a session that has seen
//! both pays both. The odds are a Beta per cell, from the successes and failures the journal
//! counts. In `shadow` the decision is only journaled, nothing changes.

use std::str::FromStr;

use serde_json::{Value, json};
use tmrw_provider::{Effort, Pricing};

use crate::route::{CellTally, RouteCell, RouteDecision, StepKind};

/// What the Router does with its decisions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RouterMode {
    Off,
    /// Calculates and journals, changes nothing.
    #[default]
    Shadow,
    On,
}

impl FromStr for RouterMode {
    type Err = ();

    fn from_str(text: &str) -> Result<Self, ()> {
        match text {
            "off" => Ok(Self::Off),
            "shadow" => Ok(Self::Shadow),
            "on" => Ok(Self::On),
            _ => Err(()),
        }
    }
}

/// The odds of success of a cell: a Beta over what was counted, from the prior of the bench.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Beta {
    alpha: f64,
    beta: f64,
}

impl Beta {
    /// Nothing known: every odds are as likely.
    pub const UNKNOWN: Self = Self {
        alpha: 1.0,
        beta: 1.0,
    };

    pub fn counted(self, successes: u64, failures: u64) -> Self {
        Self {
            alpha: self.alpha + successes as f64,
            beta: self.beta + failures as f64,
        }
    }

    pub fn mean(self) -> f64 {
        self.alpha / (self.alpha + self.beta)
    }

    fn deviation(self) -> f64 {
        let total = self.alpha + self.beta;
        (self.alpha * self.beta / (total * total * (total + 1.0))).sqrt()
    }

    /// The odds the Router counts on: the mean less half a deviation, so that a cell it knows
    /// little of is not trusted before it has been tried.
    pub fn prudent(self) -> f64 {
        (self.mean() - 0.5 * self.deviation()).max(0.0)
    }
}

/// How full the windows of the subscription are, from 0 to 1; `None` for an account without any.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Occupation {
    pub five_hour: f64,
    pub seven_day: f64,
}

impl Occupation {
    /// The price of a unit of quota: 1 when the windows are empty, up to 5 when one is full.
    fn weight(self) -> f64 {
        let fullest = self.five_hour.max(self.seven_day).clamp(0.0, 1.0);
        1.0 + 4.0 * fullest * fullest
    }
}

/// The state of the session a step begins in.
#[derive(Debug, Clone, PartialEq)]
pub struct Situation {
    pub step: StepKind,
    pub model: String,
    pub context_tokens: u64,
    pub cache_warm: bool,
    pub long_ttl: bool,
    /// The windows of a subscription, when one answers the session.
    pub quota: Option<Occupation>,
}

/// How long a model that gave way is left out of the candidates.
const COOLDOWN: std::time::Duration = std::time::Duration::from_secs(300);

/// The models that failed a request: the Router leaves them out for a while.
#[derive(Debug, Default)]
pub struct Cooldown {
    failed: Vec<(String, std::time::Instant)>,
}

impl Cooldown {
    pub fn fail(&mut self, model: &str) {
        self.failed.retain(|(name, _)| name != model);
        self.failed
            .push((model.to_owned(), std::time::Instant::now()));
    }

    /// The models still cooling.
    pub fn cooling(&mut self) -> Vec<String> {
        self.failed.retain(|(_, at)| at.elapsed() < COOLDOWN);
        self.failed.iter().map(|(name, _)| name.clone()).collect()
    }
}

/// What the Router weighs.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Router {
    /// The odds of success a pair must reach to be chosen when one does.
    pub target: f64,
}

impl Default for Router {
    fn default() -> Self {
        Self { target: 0.8 }
    }
}

/// The tokens a step adds to what the model has read, and writes, by effort.
const STEP_INPUT_TOKENS: f64 = 2_000.0;

fn step_output_tokens(effort: Option<Effort>) -> f64 {
    match effort {
        Some(Effort::Low) => 500.0,
        None | Some(Effort::Medium) => 1_200.0,
        Some(Effort::High) => 3_000.0,
        Some(Effort::XHigh) => 6_000.0,
        Some(Effort::Max) => 10_000.0,
    }
}

impl Router {
    /// What one step on `model` at `effort` bills, in dollars at list price.
    fn dollars(situation: &Situation, model: &str, effort: Option<Effort>) -> Option<(f64, Value)> {
        let pricing = Pricing::of(model)?;
        let million = 1_000_000.0;
        let context = situation.context_tokens as f64;
        let stays = model == situation.model && situation.cache_warm;
        let context_usd = if stays {
            pricing.cache_read * context / million
        } else {
            pricing.cache_write_usd(situation.context_tokens, situation.long_ttl)
        };
        let step_usd = (pricing.input * STEP_INPUT_TOKENS
            + pricing.output * step_output_tokens(effort))
            / million;
        let total = context_usd + step_usd;
        Some((
            total,
            json!({ "context_usd": context_usd, "step_usd": step_usd, "cache": if stays { "read" } else { "write" } }),
        ))
    }

    /// The decision for a step in `situation` among `candidates`, `tallies` being what the journal
    /// counts. `None` when no candidate has known prices.
    pub fn decide(
        &self,
        situation: &Situation,
        candidates: &[(String, Option<Effort>)],
        tallies: &[CellTally],
        cooling: &[String],
    ) -> Option<RouteDecision> {
        let mut rows = Vec::new();
        let every = candidates.iter().all(|(model, _)| cooling.contains(model));
        for (model, effort) in candidates {
            if !every && cooling.contains(model) {
                continue;
            }
            let Some((usd, parts)) = Self::dollars(situation, model, *effort) else {
                continue;
            };
            let cell = RouteCell {
                step: situation.step,
                model: model.clone(),
                effort: *effort,
            };
            let beta = tallies
                .iter()
                .find(|tally| tally.cell == cell)
                .map_or(Beta::UNKNOWN, |tally| {
                    Beta::UNKNOWN.counted(tally.successes, tally.failures)
                });
            let odds = beta.prudent();
            let (quota, dollars) = match situation.quota {
                Some(occupation) => (usd * occupation.weight(), 0.0),
                None => (0.0, usd),
            };
            let cost = quota + dollars;
            rows.push((
                cell,
                odds,
                cost + (1.0 - odds) * cost,
                parts,
                quota,
                dollars,
            ));
        }
        let meets = rows.iter().any(|row| row.1 >= self.target);
        let chosen = rows
            .iter()
            .filter(|row| !meets || row.1 >= self.target)
            .min_by(|a, b| {
                let order = if meets {
                    a.2.total_cmp(&b.2)
                } else {
                    b.1.total_cmp(&a.1)
                };
                order.then(a.2.total_cmp(&b.2))
            })?;
        let table: Vec<Value> = rows
            .iter()
            .map(|(cell, odds, expected, parts, quota, dollars)| {
                json!({
                    "model": cell.model,
                    "effort": cell.effort,
                    "p_success": odds,
                    "expected": expected,
                    "quota": quota,
                    "dollars": dollars,
                    "tokens": parts,
                })
            })
            .collect();
        Some(RouteDecision {
            chosen: chosen.0.clone(),
            calculation: json!({
                "step": situation.step.as_str(),
                "from": situation.model,
                "context_tokens": situation.context_tokens,
                "cache_warm": situation.cache_warm,
                "target": self.target,
                "target_met": meets,
                "cooling": cooling,
                "candidates": table,
            }),
        })
    }
}
