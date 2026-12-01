//! The relay of ADR 0018: what a session does while its person is away, and the odds that weigh it.
//!
//! The cost model ([`crate::CostModel::prepare_relay`], [`crate::CostModel::after_expiry`]) says
//! what is worth doing; the [`GapLaw`] says how likely the person is to come back after the cache
//! has expired, and the [`RelayPlanner`] says where the session is in its wait. All of it is pure:
//! the session owns the clock and the requests, and asks the planner what it may do next.

use std::collections::VecDeque;

use serde::{Deserialize, Serialize};

use crate::Waiting;

/// The odds, `p`, that the next prompt comes after the expiry, with nothing observed.
const PRIOR_ODDS: f64 = 0.3;
/// Observations the prior weighs as much as.
const PRIOR_WEIGHT: f64 = 3.0;
/// Gaps kept: the recent habits of the person weigh more than the old.
const GAPS: usize = 64;
/// The share of returns that ask for the full history, with nothing observed.
const PRIOR_FULL: f64 = 0.1;

/// The gaps between the end of a turn and the next prompt of a session, and what they say of the
/// next one.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct GapLaw {
    gaps: VecDeque<f64>,
}

impl GapLaw {
    /// A gap of `seconds` was observed.
    pub fn observe(&mut self, seconds: f64) {
        if self.gaps.len() == GAPS {
            self.gaps.pop_front();
        }
        self.gaps.push_back(seconds.max(0.0));
    }

    pub fn len(&self) -> usize {
        self.gaps.len()
    }

    pub fn is_empty(&self) -> bool {
        self.gaps.is_empty()
    }

    /// The odds that the prompt comes after `ttl` seconds, given that `idle` seconds went by
    /// without it. The prior counts for three observations at 0,3.
    pub fn odds_after(&self, idle: f64, ttl: f64) -> f64 {
        let (mut waiting, mut late) = (PRIOR_WEIGHT, PRIOR_WEIGHT * PRIOR_ODDS);
        for &gap in &self.gaps {
            if gap > idle {
                waiting += 1.0;
                if gap > ttl {
                    late += 1.0;
                }
            }
        }
        late / waiting
    }

    /// `h`: the odds that the prompt comes between `from` and `to` seconds, given that `idle`
    /// seconds went by without it: the returns a ping that keeps the entry from `from` to `to`
    /// would find warm. The prior weighs three observations at zero, so that nothing is spent
    /// on pings before the person's habits say they pay.
    pub fn odds_within(&self, idle: f64, from: f64, to: f64) -> f64 {
        let (mut waiting, mut within) = (PRIOR_WEIGHT, 0.0);
        for &gap in &self.gaps {
            if gap > idle {
                waiting += 1.0;
                if gap > from && gap <= to {
                    within += 1.0;
                }
            }
        }
        within / waiting
    }
}

/// How often a relay is opened and then undone by the person (`/full`): `p_full`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Recourse {
    relays: u32,
    undone: u32,
}

impl Recourse {
    pub fn relayed(&mut self) {
        self.relays += 1;
    }

    pub fn undone(&mut self) {
        self.undone += 1;
    }

    /// `p_full`; three relays' worth of prior at 0,1.
    pub fn rate(&self) -> f64 {
        (f64::from(self.undone) + PRIOR_WEIGHT * PRIOR_FULL)
            / (f64::from(self.relays) + PRIOR_WEIGHT)
    }
}

/// The odds a relay decision was made with, which the journal keeps with it.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct RelayInputs {
    /// `p`: the odds that the person returns after the expiry.
    pub p_return: f64,
    /// `p_full`: how often a relay is undone.
    pub p_full: f64,
    /// `h`: the odds that the person returns within the lifetime a ping would add; `None` when
    /// no ping is left to weigh.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub p_slot: Option<f64>,
}

/// Where a session is in its wait for the next prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// A turn is running, or a prompt is about to start one.
    Active,
    /// The turn ended and the cache is warm.
    Warm,
    /// The relay summary is being written, on the warm prefix.
    Preparing,
    /// The summary is ready and the cache warm: the read that wrote it renewed the entry.
    Ready,
    /// The cache expired with nothing prepared.
    Cold,
    /// The cache expired with a summary ready.
    ColdReady,
}

/// What the prompt that ends the wait finds.
#[derive(Debug, PartialEq)]
pub enum Return<S> {
    /// The cache was warm: the session goes on. `thrown` is the summary that was ready, which
    /// the new turn makes stale.
    Early { thrown: Option<S> },
    /// The cache expired: the cost model chooses, with the summary if there is one.
    Expired { summary: Option<S> },
    /// The prompt follows another prompt: nothing was waited for.
    Direct,
}

/// A summary being written: what [`RelayPlanner::prepare`] gives, and what ends the preparation
/// one way or the other. Only one exists at a time.
#[derive(Debug)]
#[must_use = "a preparation ends as prepared, failed or cut short"]
pub struct Preparation(());

/// A ping on its way: what [`RelayPlanner::ping`] gives, and what [`RelayPlanner::pinged`] counts.
#[derive(Debug)]
#[must_use = "a ping is counted once it went through"]
pub struct Ping(());

/// The state machine of the wait (ADR 0018): it knows what was prepared and how often, never the
/// time. `S` is the summary prepared. The work of the wait (a summary, a ping) is started by a
/// method that gives a token, and ended by one that takes it back: none can end out of phase.
#[derive(Debug)]
pub struct RelayPlanner<S> {
    phase: Phase,
    summary: Option<S>,
    prepared: u32,
    max_prepare: u32,
    /// The pings of this wait, in a row: a new turn starts the count again.
    pings: u32,
    max_pings: u32,
    /// The cost model weighed what to do with the end of the entry and let it expire.
    declined: bool,
}

impl<S> RelayPlanner<S> {
    /// A planner that prepares at most `max_prepare` summaries and sends at most `max_pings`
    /// pings in a row during one wait.
    pub fn new(max_prepare: u32, max_pings: u32) -> Self {
        Self {
            phase: Phase::Active,
            summary: None,
            prepared: 0,
            max_prepare,
            pings: 0,
            max_pings,
            declined: false,
        }
    }

    pub fn phase(&self) -> Phase {
        self.phase
    }

    /// A turn ended, whichever way: the cache is warm and the wait starts.
    pub fn turn_ended(&mut self) {
        self.phase = Phase::Warm;
        self.summary = None;
        self.prepared = 0;
        self.pings = 0;
        self.declined = false;
    }

    /// Whether the end of the entry is still to be weighed (D1): the cache is warm, with a
    /// summary ready or not, and the cost model has not let it expire.
    pub fn may_decide(&self) -> bool {
        self.may_prepare() || self.may_ping()
    }

    /// What the cost model weighs at the end of the entry: a summary ready, one that may still
    /// be prepared, or neither.
    pub fn waiting(&self) -> Waiting {
        match self.phase {
            Phase::Ready => Waiting::Ready,
            _ if self.may_prepare() => Waiting::Preparable,
            _ => Waiting::Unprepared,
        }
    }

    /// Whether a ping may keep the entry warm: the cache is warm and the pings of this wait are
    /// not all spent.
    pub fn may_ping(&self) -> bool {
        matches!(self.phase, Phase::Warm | Phase::Ready)
            && !self.declined
            && self.pings < self.max_pings
    }

    /// A ping may go: `None` when none is left in this wait.
    pub fn ping(&self) -> Option<Ping> {
        self.may_ping().then_some(Ping(()))
    }

    /// The ping went through and kept the entry warm: the wait goes on where it was, one ping
    /// fewer left.
    pub fn pinged(&mut self, _ping: Ping) {
        self.pings += 1;
    }

    /// Whether the session may prepare a summary now: it is warm, the cost model has not left
    /// it, none is prepared, and the preparations of this wait are not all spent.
    pub fn may_prepare(&self) -> bool {
        self.phase == Phase::Warm && !self.declined && self.prepared < self.max_prepare
    }

    /// The cost model weighed the end of the entry and let it go: the wait goes on to the
    /// expiry.
    pub fn leave(&mut self) {
        self.declined = true;
    }

    /// What the session did meanwhile (a compaction, a pin) changes the conversation the summary
    /// would be of: nothing is prepared or waited for until the next turn ends.
    pub fn invalidate(&mut self) {
        self.phase = Phase::Active;
        self.summary = None;
    }

    /// The summary starts to be written: `None` when it may not.
    pub fn prepare(&mut self) -> Option<Preparation> {
        if !self.may_prepare() {
            return None;
        }
        self.prepared += 1;
        self.phase = Phase::Preparing;
        Some(Preparation(()))
    }

    /// The summary is written; the cache was read to write it.
    pub fn prepared(&mut self, _preparation: Preparation, summary: S) {
        self.summary = Some(summary);
        self.phase = Phase::Ready;
    }

    /// The summary could not be written: the wait goes on warm.
    pub fn failed(&mut self, _preparation: Preparation) {
        self.phase = Phase::Warm;
    }

    /// A prompt came while the summary was being written: the preparation stops, and what it
    /// read is lost. The prompt that follows finds the cache warm.
    pub fn cut_short(&mut self, _preparation: Preparation) {
        self.phase = Phase::Warm;
    }

    /// The entry of the cache expired.
    pub fn expired(&mut self) {
        self.phase = match self.phase {
            Phase::Ready | Phase::ColdReady => Phase::ColdReady,
            Phase::Active => Phase::Active,
            Phase::Warm | Phase::Preparing | Phase::Cold => Phase::Cold,
        };
    }

    /// A prompt arrived: what it finds, and the session is active again.
    pub fn prompt(&mut self) -> Return<S> {
        let phase = std::mem::replace(&mut self.phase, Phase::Active);
        let summary = self.summary.take();
        match phase {
            Phase::Active => Return::Direct,
            Phase::Warm | Phase::Preparing | Phase::Ready => Return::Early { thrown: summary },
            Phase::Cold => Return::Expired { summary: None },
            Phase::ColdReady => Return::Expired { summary },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn with_nothing_observed_the_odds_are_the_prior() {
        let law = GapLaw::default();
        assert!((law.odds_after(210.0, 300.0) - 0.3).abs() < 1e-9);
    }

    #[test]
    fn the_odds_follow_the_gaps_that_outlast_the_idle_time() {
        let mut law = GapLaw::default();
        // Ten long absences and two quick returns: waiting for 4 minutes, the quick ones are out.
        for _ in 0..10 {
            law.observe(1_200.0);
        }
        for _ in 0..2 {
            law.observe(20.0);
        }
        let late = law.odds_after(210.0, 300.0);
        // (10 + 0,9) / (10 + 3)
        assert!((late - 10.9 / 13.0).abs() < 1e-9, "{late}");
        // A person who always comes back within the minute makes a relay a waste.
        let mut quick = GapLaw::default();
        for _ in 0..20 {
            quick.observe(30.0);
        }
        assert!(quick.odds_after(0.0, 300.0) < 0.05);
    }

    #[test]
    fn only_the_last_gaps_are_kept() {
        let mut law = GapLaw::default();
        for _ in 0..GAPS {
            law.observe(10.0);
        }
        for _ in 0..GAPS {
            law.observe(1_000.0);
        }
        assert_eq!(law.len(), GAPS);
        assert!(law.odds_after(0.0, 300.0) > 0.9);
    }

    #[test]
    fn the_recourse_rate_moves_from_its_prior_with_what_is_observed() {
        let mut recourse = Recourse::default();
        assert!((recourse.rate() - 0.1).abs() < 1e-9);
        for _ in 0..7 {
            recourse.relayed();
        }
        recourse.undone();
        recourse.undone();
        // (2 + 0,3) / (7 + 3)
        assert!((recourse.rate() - 0.23).abs() < 1e-9);
    }

    fn planner() -> RelayPlanner<&'static str> {
        RelayPlanner::new(2, 3)
    }

    /// The planner with a summary written.
    fn ready() -> RelayPlanner<&'static str> {
        let mut planner = planner();
        planner.turn_ended();
        let preparation = planner.prepare().expect("warm");
        planner.prepared(preparation, "summary");
        planner
    }

    #[test]
    fn a_prompt_before_the_expiry_is_a_normal_turn_and_the_summary_is_thrown() {
        let mut planner = planner();
        planner.turn_ended();
        assert_eq!(planner.phase(), Phase::Warm);
        assert_eq!(planner.prompt(), Return::Early { thrown: None });
        assert_eq!(planner.phase(), Phase::Active);

        let mut planner = ready();
        assert_eq!(planner.phase(), Phase::Ready);
        assert_eq!(
            planner.prompt(),
            Return::Early {
                thrown: Some("summary")
            }
        );
        assert_eq!(planner.phase(), Phase::Active);
    }

    #[test]
    fn a_preparation_cut_short_by_a_prompt_leaves_the_cache_warm() {
        let mut planner = planner();
        planner.turn_ended();
        let preparation = planner.prepare().unwrap();
        assert_eq!(planner.phase(), Phase::Preparing);
        planner.cut_short(preparation);
        assert_eq!(planner.phase(), Phase::Warm);
        assert_eq!(planner.prompt(), Return::Early { thrown: None });
    }

    #[test]
    fn a_prompt_after_the_expiry_finds_the_summary_if_one_was_ready() {
        let mut planner = planner();
        planner.turn_ended();
        planner.expired();
        assert_eq!(planner.phase(), Phase::Cold);
        assert_eq!(planner.prompt(), Return::Expired { summary: None });

        let mut planner = ready();
        planner.expired();
        assert_eq!(planner.phase(), Phase::ColdReady);
        assert_eq!(
            planner.prompt(),
            Return::Expired {
                summary: Some("summary")
            }
        );
    }

    #[test]
    fn a_prompt_after_a_prompt_waited_for_nothing() {
        let mut planner = planner();
        assert_eq!(planner.prompt(), Return::Direct);
        planner.turn_ended();
        planner.prompt();
        assert_eq!(planner.prompt(), Return::Direct);
    }

    #[test]
    fn a_ready_summary_is_not_prepared_again_and_the_preparations_are_capped() {
        assert!(!ready().may_prepare(), "one summary is enough");
        let mut planner = planner_with_failures();
        assert!(planner.prepare().is_none(), "two preparations per wait");
    }

    fn planner_with_failures() -> RelayPlanner<&'static str> {
        let mut planner = planner();
        planner.turn_ended();
        for _ in 0..2 {
            let preparation = planner.prepare().unwrap();
            planner.failed(preparation);
            assert_eq!(planner.phase(), Phase::Warm);
        }
        planner
    }

    #[test]
    fn a_new_turn_starts_a_new_wait() {
        let mut planner = planner_with_failures();
        planner.prompt();
        planner.turn_ended();
        assert!(planner.may_prepare());
    }

    #[test]
    fn a_preparation_the_cost_model_left_is_not_asked_again_in_the_wait() {
        let mut planner = planner();
        planner.turn_ended();
        planner.leave();
        assert!(!planner.may_prepare());
        planner.turn_ended();
        assert!(planner.may_prepare());
    }

    #[test]
    fn an_invalidated_wait_prepares_nothing_and_finds_nothing() {
        let mut planner = ready();
        planner.invalidate();
        assert_eq!(planner.phase(), Phase::Active);
        assert_eq!(planner.prompt(), Return::Direct);
    }

    #[test]
    fn the_pings_of_a_wait_are_capped_and_keep_the_phase() {
        let mut planner = planner();
        assert!(planner.ping().is_none(), "no wait, no ping");
        planner.turn_ended();
        for _ in 0..3 {
            let ping = planner.ping().unwrap();
            planner.pinged(ping);
            assert_eq!(planner.phase(), Phase::Warm);
        }
        assert!(planner.ping().is_none(), "three pings in a row at most");
        assert!(planner.may_decide(), "the summary may still be prepared");
        assert_eq!(planner.waiting(), Waiting::Preparable);

        let preparation = planner.prepare().unwrap();
        planner.prepared(preparation, "summary");
        assert!(!planner.may_decide(), "ready, and no ping left");
        planner.turn_ended();
        assert!(planner.may_ping(), "a new turn, a new count");
    }

    #[test]
    fn a_ready_summary_is_kept_warm_by_pings_until_the_cost_model_lets_it_go() {
        let mut planner = ready();
        assert!(planner.may_decide() && !planner.may_prepare());
        assert_eq!(planner.waiting(), Waiting::Ready);
        let ping = planner.ping().unwrap();
        planner.pinged(ping);
        assert_eq!(planner.phase(), Phase::Ready);
        planner.leave();
        assert!(!planner.may_decide());
        planner.expired();
        assert_eq!(
            planner.prompt(),
            Return::Expired {
                summary: Some("summary")
            }
        );
    }

    #[test]
    fn without_pings_nor_preparations_there_is_nothing_to_decide() {
        let mut planner = RelayPlanner::<&str>::new(0, 0);
        planner.turn_ended();
        assert!(!planner.may_decide());
        assert_eq!(planner.waiting(), Waiting::Unprepared);
    }

    #[test]
    fn the_odds_of_a_return_within_a_slot_follow_the_gaps() {
        let law = GapLaw::default();
        assert_eq!(
            law.odds_within(210.0, 300.0, 600.0),
            0.0,
            "no ping on the prior"
        );
        let mut law = GapLaw::default();
        // Seven returns at seven minutes, three at half an hour.
        for _ in 0..7 {
            law.observe(420.0);
        }
        for _ in 0..3 {
            law.observe(1_800.0);
        }
        // 7 out of 10 observed and 3 of prior.
        let h = law.odds_within(210.0, 300.0, 600.0);
        assert!((h - 7.0 / 13.0).abs() < 1e-9, "{h}");
        assert_eq!(law.odds_within(500.0, 600.0, 900.0), 0.0);
    }

    #[test]
    fn an_expiry_while_active_changes_nothing() {
        let mut planner = planner();
        planner.expired();
        assert_eq!(planner.phase(), Phase::Active);
    }
}
