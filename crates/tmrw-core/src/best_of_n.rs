//! Best-of-N on hard tickets: when the Router's odds of success for a PR fall under a threshold,
//! N fresh executors work the same PR in N worktrees of the pool, bounded by the adaptive
//! concurrency and the budget. The winner has green proofs, then `VERDICT: ok` from the reviewer,
//! then the smallest diff and the lowest cost. The losers stop and give their worktree back to
//! the pool; every try is journaled (cost, proofs, verdict) to feed the Router's odds.

use serde_json::{Value, json};

/// When to race and how wide.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BestOfNPolicy {
    /// Odds of success of the Router under which the PR is raced.
    pub threshold: f64,
    pub n: usize,
}

impl Default for BestOfNPolicy {
    fn default() -> Self {
        Self {
            threshold: 0.5,
            n: 3,
        }
    }
}

impl BestOfNPolicy {
    /// The number of executors for a PR with odds `p_success`: 1 when it is not a hard ticket,
    /// else N cut down to the free slots of the concurrency and to what the budget left pays at
    /// `expected_usd` an executor (never below 1).
    pub fn width(
        &self,
        p_success: f64,
        free_slots: usize,
        expected_usd: f64,
        remaining_usd: Option<f64>,
    ) -> usize {
        if p_success >= self.threshold {
            return 1;
        }
        let affordable = match remaining_usd {
            Some(left) if expected_usd > 0.0 => (left / expected_usd).floor() as usize,
            _ => self.n,
        };
        self.n.min(free_slots).min(affordable).max(1)
    }
}

/// What one executor produced.
#[derive(Debug, Clone, PartialEq)]
pub struct Attempt {
    pub worktree: String,
    pub proofs_green: bool,
    /// `VERDICT: ok` of the cold reviewer.
    pub verdict_ok: bool,
    pub diff_lines: u64,
    pub cost_usd: f64,
}

impl Attempt {
    pub fn journaled(&self, winner: bool) -> Value {
        json!({
            "worktree": self.worktree,
            "proofs_green": self.proofs_green,
            "verdict_ok": self.verdict_ok,
            "diff_lines": self.diff_lines,
            "cost_usd": self.cost_usd,
            "winner": winner,
        })
    }
}

/// The agent, worktree and journal work the race asks for; the daemon provides it.
#[allow(async_fn_in_trait)]
pub trait RaceHost {
    /// Runs a fresh executor on the PR in a worktree taken from the pool, then proofs and reviewer.
    async fn attempt(&mut self, index: usize) -> Option<Attempt>;
    /// Stops a loser and gives its worktree back to the pool.
    async fn release(&mut self, attempt: &Attempt);
    fn journal(&mut self, attempts: &[Value]);
}

/// The race of N executors on one PR.
pub struct Race;

impl Race {
    /// The index of the winner among `attempts`: proofs green, then verdict ok, then the smallest
    /// diff, then the lowest cost; `None` when no proofs are green.
    pub fn winner(attempts: &[Attempt]) -> Option<usize> {
        attempts
            .iter()
            .enumerate()
            .filter(|(_, a)| a.proofs_green)
            .min_by(|(_, a), (_, b)| {
                b.verdict_ok
                    .cmp(&a.verdict_ok)
                    .then(a.diff_lines.cmp(&b.diff_lines))
                    .then(a.cost_usd.total_cmp(&b.cost_usd))
            })
            .map(|(i, _)| i)
    }

    /// Runs `width` executors, journals every try, releases the losers and returns the winner.
    pub async fn run(width: usize, host: &mut impl RaceHost) -> Option<Attempt> {
        let mut attempts = Vec::new();
        for index in 0..width.max(1) {
            if let Some(attempt) = host.attempt(index).await {
                attempts.push(attempt);
            }
        }
        let winner = Self::winner(&attempts);
        host.journal(
            &attempts
                .iter()
                .enumerate()
                .map(|(i, a)| a.journaled(Some(i) == winner))
                .collect::<Vec<_>>(),
        );
        let mut won = None;
        for (i, attempt) in attempts.into_iter().enumerate() {
            if Some(i) == winner {
                won = Some(attempt);
            } else {
                host.release(&attempt).await;
            }
        }
        won
    }
}
