//! The cost model of the context (ADR 0018): what rewriting the conversation costs, what it
//! saves over the turns to come, and which of the options is worth it.
//!
//! Everything is in tokens of the base input price (see [`Prices`]). The model is pure: it takes
//! the sizes of the session in [`CostInputs`] and gives a [`Decision`] with the calculation that
//! led to it, which the journal keeps. It does not look at the conversation; the session does,
//! and only when it is worth the walk.

use serde::{Deserialize, Serialize};

use crate::{Prices, RelayInputs};

/// `π`: the odds, before any gap is observed, that the wait before the next turn falls between
/// the short lifetime of the cache and the long one.
const LONG_TTL_ODDS: f64 = 0.3;

/// What the session can do to its context before the next request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    /// Leave it as it is.
    Continue,
    /// Replace the old tool outputs by a stub.
    Mask,
    /// Replace the conversation by a summary.
    Compact,
    /// While the person is away: write the relay summary on the warm prefix.
    Prepare,
    /// Back after the expiry: open a new chapter from the summary that was prepared.
    Relay,
    /// While the person is away: read the warm prefix once more (a ping), so that the entry
    /// lives another lifetime.
    Keep,
}

impl Action {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Continue => "continue",
            Self::Mask => "mask",
            Self::Compact => "compact",
            Self::Prepare => "prepare",
            Self::Relay => "relay",
            Self::Keep => "keep",
        }
    }
}

/// Why a decision went the way it did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    /// The request would not fit: a compaction, whatever it costs.
    Ceiling,
    /// The option has the best net gain, past the margin.
    Cost,
    /// The person turned the automatic interventions off.
    Disabled,
    /// No option pays.
    Held,
    /// The person asked for it (`/compact`): the calculation is kept, it did not decide.
    Manual,
    /// The conversation holds more images than a request takes well: the old ones are masked,
    /// whatever it costs.
    Images,
}

impl Reason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ceiling => "ceiling",
            Self::Cost => "cost",
            Self::Disabled => "disabled",
            Self::Held => "held",
            Self::Manual => "manual",
            Self::Images => "images",
        }
    }
}

/// What the lifetime of the end of the conversation is decided from, in tokens but `waits`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TailInputs {
    /// `P`: the conversation the entry holds.
    pub prompt: u64,
    /// `F`: its frozen context, which a long entry holds already.
    pub frozen: u64,
    /// `ΔP`: what the call writes new.
    pub written: u64,
    /// `U`: what the calls since the last long entry wrote for the short lifetime.
    pub unread: u64,
    /// The waits to come that may outlast the short lifetime ([`CostModel::expected_waits`]).
    pub waits: f64,
}

/// The sizes a decision is made from, in tokens.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CostInputs {
    /// `P`: the prefix of the next request.
    pub prompt: u64,
    /// `T`: what comes after the old tool outputs, which a masking rewrites.
    pub tail: u64,
    /// `X`: what masking would free; zero where it may not run.
    pub freed: u64,
    /// `S`: what the model writes to summarize.
    pub summary: u64,
    /// `S'`: the new prefix after a compaction: summary, project context and pinned facts.
    pub kept: u64,
    /// `N̂`: the turns left, estimated.
    pub turns: u64,
    /// `τ = 0`: the entry of the cache is gone, so a rewrite costs no cache miss.
    pub cold: bool,
    /// `P_q`: where the quality zone starts.
    pub quality: u64,
    /// Where a compaction is forced.
    pub hard: u64,
}

impl CostInputs {
    /// The sizes at the end of a task: the work behind is done, so a summary of it needs to carry
    /// no more than `floor` tokens of the context besides itself.
    pub fn at_task_boundary(self, floor: u64) -> Self {
        Self {
            kept: self.kept.min(self.summary + floor).min(self.prompt),
            ..self
        }
    }
}

/// What a person can set of the decision.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CostParams {
    /// `σ`: how much more than its cost an option must save.
    pub margin: f64,
    /// `κ`: the weight of the quality term.
    pub quality_weight: f64,
    /// `λ`: how much better, in shares of the cost of continuing, a cold compaction must be to
    /// make a person wait for it.
    pub latency_weight: f64,
    /// Whether a person waits for the answer.
    pub interactive: bool,
    /// Whether the cost model acts at all; the hard ceiling does either way.
    pub autocompact: bool,
}

impl Default for CostParams {
    fn default() -> Self {
        Self {
            margin: 1.25,
            quality_weight: 1.0,
            latency_weight: 0.2,
            interactive: true,
            autocompact: true,
        }
    }
}

/// One option of a decision, as it was weighed.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Candidate {
    pub action: Action,
    /// What it costs now, against continuing: negative when it saves.
    pub cost: f64,
    /// What it saves at each turn that follows, the quality term included.
    pub gain: f64,
    /// The gain over the turns left, less the cost with the margin on it.
    pub net: f64,
}

impl Candidate {
    /// The turns after which the option has paid for itself, `None` when it never does.
    pub fn pays_back_after(&self) -> Option<f64> {
        match (self.cost > 0.0, self.gain > 0.0) {
            (false, _) => Some(0.0),
            (true, true) => Some(self.cost / self.gain),
            (true, false) => None,
        }
    }
}

/// What the session does, and the calculation that says so.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Decision {
    pub action: Action,
    pub reason: Reason,
    pub inputs: CostInputs,
    /// The options compared, "do nothing" first.
    pub options: Vec<Candidate>,
    /// The odds of a relay decision (`cost` is then the expected cost, in absolute terms, and
    /// `net` what it saves against doing nothing).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay: Option<RelayInputs>,
}

impl Decision {
    /// The option that was weighed for `action`.
    pub fn option(&self, action: Action) -> Option<&Candidate> {
        self.options.iter().find(|option| option.action == action)
    }
}

/// What a summary costs in answers that are worse for having lost the detail, as a share of
/// writing the cleaned prefix.
const LOSS: f64 = 0.05;

/// Where a wait is when the entry of the cache is about to expire (D1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Waiting {
    /// No summary is ready, and one may be prepared.
    Preparable,
    /// No summary is ready, and none may be: the relay is off, or its preparations of this wait
    /// are spent.
    Unprepared,
    /// The summary is ready: the expirations that follow do not prepare another.
    Ready,
}

/// The three ways to go on after an expiry, on the turns left.
struct ExpiryCosts {
    continued: f64,
    cold_compact: f64,
    relayed: f64,
}

/// The prices and the settings the options are weighed with.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CostModel {
    prices: Prices,
    params: CostParams,
}

impl CostModel {
    pub fn new(prices: Prices, params: CostParams) -> Self {
        Self { prices, params }
    }

    pub fn prices(&self) -> &Prices {
        &self.prices
    }

    pub fn params(&self) -> &CostParams {
        &self.params
    }

    /// The same model with the person (not) waiting for it.
    pub fn with_interactive(self, interactive: bool) -> Self {
        Self {
            params: CostParams {
                interactive,
                ..self.params
            },
            ..self
        }
    }

    /// The same model with the automatic interventions on or off.
    pub fn with_autocompact(self, autocompact: bool) -> Self {
        Self {
            params: CostParams {
                autocompact,
                ..self.params
            },
            ..self
        }
    }

    /// What to do with a context of the sizes `inputs`.
    pub fn decide(&self, inputs: &CostInputs) -> Decision {
        let options = self.options(inputs);
        let (action, reason) = self.choose(inputs, &options);
        Decision {
            action,
            reason,
            inputs: *inputs,
            options,
            relay: None,
        }
    }

    /// The calculation of a context rewrite that someone else decided on, `action` for `reason`:
    /// the options are weighed all the same, so that the journal says what it costs.
    pub fn decide_as(&self, inputs: &CostInputs, action: Action, reason: Reason) -> Decision {
        Decision {
            action,
            reason,
            inputs: *inputs,
            options: self.options(inputs),
            relay: None,
        }
    }

    /// The least a masking must free to be worth its cache miss on a tail of `tail` tokens over
    /// the turns left: `X_min = (W − r)·T / (r·N̂)`, in tokens.
    pub fn least_freed(&self, tail: u64, turns: u64) -> u64 {
        let (read, write) = (self.prices.read(), self.prices.write());
        ((write - read).max(0.0) * tail as f64 / (read * turns.max(1) as f64)).ceil() as u64
    }

    /// The waits, from now to the end of the session, that may fall between the short lifetime
    /// of the cache and the long one: `π` for each of the `horizon` turns a person may come back
    /// to; without one (`tmrw -p`, a subagent), `π` once while a subagent or a command runs in
    /// the background, which the session waits on, and none otherwise.
    pub fn expected_waits(&self, background: bool, horizon: u64) -> f64 {
        match (self.params.interactive, background) {
            (true, _) => LONG_TTL_ODDS * horizon as f64,
            (false, true) => LONG_TTL_ODDS,
            (false, false) => 0.0,
        }
    }

    /// Whether the entry that holds the end of the conversation takes the long lifetime:
    /// `waits · (W_short − r) · (P − F) > (W_long − W_short) · ΔP + (W_long − r) · U`. The gain is
    /// a rewrite of what follows the frozen context (which lives long already) spared at each
    /// wait; the cost, what this call writes at the long price, and the short entries since the
    /// last long one, which a long breakpoint does not read (measured on Sonnet 5.5, 2026-12-01)
    /// and which going long writes again, once. Where the cache has one lifetime, never.
    pub fn long_ttl(&self, tail: &TailInputs) -> bool {
        let Some(long) = self.prices.write_long() else {
            return false;
        };
        let (read, write) = (self.prices.read(), self.prices.write());
        let after_frozen = tail.prompt.saturating_sub(tail.frozen) as f64;
        tail.waits * (write - read) * after_frozen
            > (long - write) * tail.written as f64 + (long - read) * tail.unread as f64
    }

    /// D1, when the entry of the cache is about to expire: prepare the relay summary, keep the
    /// entry warm with a ping, or let it expire. The costs are expected ones, over the turns
    /// left. Letting it expire costs `p·min(C_continue, C_cold)`, or `p·C_relay` once a summary
    /// is ready; preparing costs `r·P + o·S + p·C_relay` (the read refreshes the entry, and the
    /// summary is ready if the person returns late); a ping costs `r·P` and spares `h·(W − r)·P`,
    /// the rewrite a return within the lifetime it adds would pay.
    pub fn while_away(&self, i: &CostInputs, relay: &RelayInputs, waiting: Waiting) -> Decision {
        let costs = self.expiry_costs(i, relay);
        let unprepared = relay.p_return * costs.continued.min(costs.cold_compact);
        match waiting {
            Waiting::Preparable => {
                let prepare = self.prices.read() * i.prompt as f64
                    + self.prices.output() * i.summary as f64
                    + relay.p_return * costs.relayed;
                let prepared = Candidate {
                    action: Action::Prepare,
                    cost: prepare,
                    gain: 0.0,
                    net: unprepared - prepare,
                };
                self.weigh_wait(i, relay, unprepared, Some(prepared))
            }
            Waiting::Unprepared => self.weigh_wait(i, relay, unprepared, None),
            Waiting::Ready => self.weigh_wait(i, relay, relay.p_return * costs.relayed, None),
        }
    }

    /// The decision of D1 between leaving the entry to expire at the expected cost `leave`,
    /// `prepared` when a summary may still be written, and a ping when one is left.
    fn weigh_wait(
        &self,
        i: &CostInputs,
        relay: &RelayInputs,
        leave: f64,
        prepared: Option<Candidate>,
    ) -> Decision {
        let ping = self.prices.read() * i.prompt as f64;
        let mut options = vec![Candidate {
            action: Action::Continue,
            cost: leave,
            gain: 0.0,
            net: 0.0,
        }];
        options.extend(prepared);
        if let Some(p_slot) = relay.p_slot {
            let spared =
                p_slot * (self.prices.write() - self.prices.read()).max(0.0) * i.prompt as f64;
            options.push(Candidate {
                action: Action::Keep,
                cost: ping + leave - spared,
                gain: spared,
                net: spared - ping,
            });
        }
        let (action, reason) = if !self.relays() {
            (Action::Continue, self.unrelayed())
        } else {
            let margin = self.params.margin;
            let best = options[1..]
                .iter()
                .filter(|option| match option.action {
                    // The ping pays when what it spares outweighs it, with the margin.
                    Action::Keep => margin * ping < option.gain,
                    _ => margin * option.cost < leave,
                })
                .min_by(|a, b| a.cost.total_cmp(&b.cost));
            match best {
                Some(best) => (best.action, Reason::Cost),
                None => (Action::Continue, Reason::Held),
            }
        };
        Decision {
            action,
            reason,
            inputs: *i,
            options,
            relay: Some(*relay),
        }
    }

    /// D2, the person is back after the expiry with a relay summary ready: continue as the
    /// session is, open a chapter from the summary, or compact cold. The costs are those of the
    /// `turns` left, from the cleaned prefix `P_n = P − X`; a small session gives `Continue`
    /// because the summary saves too little to pay for the margin.
    pub fn after_expiry(&self, i: &CostInputs, relay: &RelayInputs) -> Decision {
        let costs = self.expiry_costs(i, relay);
        let option = |action, cost, base: f64| Candidate {
            action,
            cost,
            gain: 0.0,
            net: base - cost,
        };
        let options = vec![
            option(Action::Continue, costs.continued, costs.continued),
            option(Action::Compact, costs.cold_compact, costs.continued),
            option(Action::Relay, costs.relayed, costs.continued),
        ];
        let (action, reason) = if !self.relays() {
            (Action::Continue, self.unrelayed())
        } else {
            let best = [Action::Relay, Action::Compact]
                .into_iter()
                .filter_map(|action| options.iter().find(|option| option.action == action))
                .filter(|option| self.params.margin * option.cost < costs.continued)
                .min_by(|a, b| a.cost.total_cmp(&b.cost));
            match best {
                Some(best) => (best.action, Reason::Cost),
                None => (Action::Continue, Reason::Held),
            }
        };
        Decision {
            action,
            reason,
            inputs: *i,
            options,
            relay: Some(*relay),
        }
    }

    /// Whether the relay is an option at all: the interventions are on, and the model has a
    /// cache with a known time to live.
    fn relays(&self) -> bool {
        self.params.autocompact && self.prices.caches() && self.prices.ttl().is_some()
    }

    /// Why there is no relay, when there is none.
    fn unrelayed(&self) -> Reason {
        match self.params.autocompact {
            true => Reason::Held,
            false => Reason::Disabled,
        }
    }

    /// The expected costs of the options of a return after the expiry, on the turns left.
    fn expiry_costs(&self, i: &CostInputs, relay: &RelayInputs) -> ExpiryCosts {
        let (read, write, output) = (
            self.prices.read(),
            self.prices.write(),
            self.prices.output(),
        );
        let turns = i.turns.max(1) as f64;
        let cleaned = i.prompt.saturating_sub(i.freed) as f64;
        let kept = i.kept as f64;
        let loss = LOSS * write * cleaned;
        ExpiryCosts {
            continued: write * cleaned + turns * read * cleaned,
            cold_compact: cleaned
                + output * i.summary as f64
                + write * kept
                + turns * read * kept
                + loss,
            relayed: write * kept + turns * read * kept + loss + relay.p_full * write * cleaned,
        }
    }

    fn options(&self, i: &CostInputs) -> Vec<Candidate> {
        let mut options = vec![Candidate {
            action: Action::Continue,
            cost: 0.0,
            gain: 0.0,
            net: 0.0,
        }];
        let beyond = i.prompt > i.quality;
        // Without a cache a rewrite saves no money: only the quality of the answers, and the
        // window, are reasons to act.
        if !self.prices.caches() && !beyond && i.prompt < i.hard {
            return options;
        }
        if i.freed > 0 {
            options.push(self.mask(i, beyond));
        }
        if i.prompt > i.kept {
            options.push(self.compact(i, beyond));
        }
        options
    }

    /// What `freed` tokens fewer save at each turn: the reads, and the quality of what is read
    /// when the context is past its zone.
    fn gain(&self, freed: u64, beyond: bool) -> f64 {
        let read = self.prices.read();
        let cached = match self.prices.caches() {
            true => read * freed as f64,
            false => 0.0,
        };
        let quality = match beyond {
            true => self.params.quality_weight * read * freed as f64,
            false => 0.0,
        };
        cached + quality
    }

    fn candidate(&self, action: Action, cost: f64, gain: f64, turns: u64) -> Candidate {
        let charged = match cost > 0.0 {
            true => cost * self.params.margin,
            false => cost,
        };
        Candidate {
            action,
            cost,
            gain,
            net: gain * turns.max(1) as f64 - charged,
        }
    }

    fn mask(&self, i: &CostInputs, beyond: bool) -> Candidate {
        let (read, write) = (self.prices.read(), self.prices.write());
        // Hot, the tail is written again instead of read; cold, it is written anyway and the
        // masked outputs are not.
        let cost = match i.cold {
            true => -write * i.freed as f64,
            false => (write - read) * i.tail as f64,
        };
        self.candidate(Action::Mask, cost, self.gain(i.freed, beyond), i.turns)
    }

    fn compact(&self, i: &CostInputs, beyond: bool) -> Candidate {
        let (read, write, output) = (
            self.prices.read(),
            self.prices.write(),
            self.prices.output(),
        );
        let prompt = i.prompt as f64;
        let new_prefix = write * i.kept as f64;
        let summary = output * i.summary as f64;
        // The summary request reads the prefix, hot at `r` and cold at the base price; what it
        // costs is set against what continuing would: nothing hot, writing it all cold.
        let cost = match i.cold {
            true => prompt + summary + new_prefix - write * prompt,
            false => read * prompt + summary + new_prefix,
        };
        self.candidate(
            Action::Compact,
            cost,
            self.gain(i.prompt - i.kept, beyond),
            i.turns,
        )
    }

    fn choose(&self, i: &CostInputs, options: &[Candidate]) -> (Action, Reason) {
        if i.prompt >= i.hard {
            return (Action::Compact, Reason::Ceiling);
        }
        if !self.params.autocompact {
            return (Action::Continue, Reason::Disabled);
        }
        let paying = |action| {
            options
                .iter()
                .find(|option| option.action == action && option.net > 0.0)
        };
        // Cold, the old outputs go first: it costs nothing and shrinks what is written.
        if i.cold && paying(Action::Mask).is_some() {
            return (Action::Mask, Reason::Cost);
        }
        let best = options
            .iter()
            .filter(|option| option.action != Action::Continue && option.net > 0.0)
            .max_by(|a, b| a.net.total_cmp(&b.net));
        let Some(best) = best else {
            return (Action::Continue, Reason::Held);
        };
        if best.action == Action::Compact && i.cold && self.params.interactive {
            // Someone waits for it: it must beat the rest by more than a share of what
            // continuing would cost, unless the context is past its zone.
            let rival = options
                .iter()
                .filter(|option| option.action != Action::Compact)
                .map(|option| option.net)
                .fold(0.0, f64::max);
            let waiting = self.params.latency_weight * self.prices.write() * i.prompt as f64;
            if i.prompt <= i.quality && best.net - rival <= waiting {
                return (Action::Continue, Reason::Held);
            }
        }
        (best.action, Reason::Cost)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Sonnet 5.5: `r = 0,05`, `W = 1,25`, `o = 5`.
    fn sonnet() -> CostModel {
        CostModel::new(Prices::of("claude-sonnet-5-5"), CostParams::default())
    }

    fn inputs() -> CostInputs {
        CostInputs {
            prompt: 100_000,
            tail: 20_000,
            freed: 60_000,
            summary: 8_000,
            kept: 8_000,
            turns: 8,
            cold: false,
            quality: 200_000,
            hard: 900_000,
        }
    }

    fn weighed(model: &CostModel, inputs: &CostInputs, action: Action) -> Candidate {
        *model
            .decide(inputs)
            .option(action)
            .unwrap_or_else(|| panic!("{action:?} was not weighed"))
    }

    #[test]
    fn clearing_60k_before_a_tail_of_20k_pays_after_4_8_or_17_turns_by_the_price_of_a_read() {
        // `r = 0,1`, `0,05`, `0,025`: Haiku, Sonnet 5.5, Fable 5.1.
        for (model, turns) in [
            ("claude-haiku-5-5", 4.0),
            ("claude-sonnet-5-5", 8.0),
            ("claude-fable-5-1", 17.0),
        ] {
            let model = CostModel::new(Prices::of(model), CostParams::default());
            let mask = weighed(&model, &inputs(), Action::Mask);
            let after = mask.pays_back_after().unwrap();
            assert!((after - turns).abs() < 1.0, "{after} for {turns}");
            assert_eq!(after.ceil(), turns);
        }
    }

    #[test]
    fn a_masking_that_frees_less_than_the_least_is_not_worth_it() {
        let model = sonnet();
        let least = model.least_freed(20_000, 8);
        assert_eq!(least, 60_000, "(1,25 − 0,05) · 20k / (0,05 · 8)");
        let at = |freed| CostInputs {
            freed,
            turns: 8,
            ..inputs()
        };
        // The margin asks for a quarter more than the break-even.
        assert_eq!(model.decide(&at(least)).action, Action::Continue);
        assert_eq!(model.decide(&at(least * 5 / 4 + 1)).action, Action::Mask);
    }

    fn tail(prompt: u64, written: u64, unread: u64, waits: f64) -> TailInputs {
        TailInputs {
            prompt,
            frozen: 0,
            written,
            unread,
            waits,
        }
    }

    #[test]
    fn the_long_lifetime_goes_to_a_prefix_far_larger_than_what_the_call_writes() {
        let model = sonnet();
        // One wait at 0,3: 0,3 · (1,25 − 0,05) = 0,36 per prefix token against 0,75 per token written.
        for (prompt, written, long) in [
            (100_000, 1_000, true),
            (100_000, 47_000, true),
            (100_000, 49_000, false),
            (100_000, 100_000, false),
            (0, 0, false),
            (1_000, 0, true),
        ] {
            assert_eq!(
                model.long_ttl(&tail(prompt, written, 0, 0.3)),
                long,
                "{prompt}/{written}"
            );
        }
    }

    #[test]
    fn going_long_after_short_entries_writes_them_again_once_for_all_the_waits_to_come() {
        let model = sonnet();
        // One wait: 0,36 · 100k = 36k against 0,75 · 1k + 1,95 · U.
        assert!(model.long_ttl(&tail(100_000, 1_000, 18_000, 0.3)));
        assert!(!model.long_ttl(&tail(100_000, 1_000, 18_200, 0.3)));
        // Eight turns to come at 0,3: the switch pays even after 100k written short.
        let waits = model.expected_waits(false, 8);
        assert!(model.long_ttl(&tail(150_000, 1_000, 100_000, waits)));
    }

    #[test]
    fn the_frozen_context_is_no_gain_of_the_long_lifetime_it_already_has() {
        let model = sonnet();
        let frozen = TailInputs {
            frozen: 99_000,
            ..tail(100_000, 1_000, 0, 0.3)
        };
        assert!(model.long_ttl(&tail(100_000, 1_000, 0, 0.3)));
        assert!(!model.long_ttl(&frozen));
    }

    #[test]
    fn without_a_person_only_work_in_the_background_makes_a_wait() {
        let model = sonnet().with_interactive(false);
        assert_eq!(model.expected_waits(false, 8), 0.0);
        assert!(!model.long_ttl(&tail(1_000_000, 0, 0, model.expected_waits(false, 8))));
        assert!(model.expected_waits(true, 8) > 0.0);
        assert!(model.long_ttl(&tail(100_000, 1_000, 0, model.expected_waits(true, 8))));
    }

    #[test]
    fn a_cache_with_a_single_lifetime_never_takes_the_long_one() {
        for name in ["gpt-6.1", "gemini-3.1-pro", "ollama/qwen3:8b"] {
            let model = CostModel::new(Prices::of(name), CostParams::default());
            assert!(!model.long_ttl(&tail(1_000_000, 0, 0, 2.4)), "{name}");
        }
    }

    #[test]
    fn a_hot_compaction_of_200k_to_8k_pays_after_about_6_turns() {
        let model = sonnet();
        let hot = CostInputs {
            prompt: 200_000,
            freed: 0,
            ..inputs()
        };
        let compact = weighed(&model, &hot, Action::Compact);
        // 10k to read the prefix, 40k of summary, 10k to write the new prefix.
        assert!((compact.cost - 60_000.0).abs() < 1.0, "{}", compact.cost);
        assert!((compact.gain - 9_600.0).abs() < 1.0, "{}", compact.gain);
        let after = compact.pays_back_after().unwrap();
        assert!((after - 6.0).abs() < 1.0, "{after}");
    }

    #[test]
    fn a_cold_compaction_of_200k_is_at_par_with_continuing_and_one_of_100k_pays_after_5_turns() {
        let model = sonnet();
        let cold = |prompt| CostInputs {
            prompt,
            freed: 0,
            cold: true,
            ..inputs()
        };
        let par = weighed(&model, &cold(200_000), Action::Compact);
        assert!(par.cost.abs() < 1.0, "{}: 250k against 250k", par.cost);
        assert!((par.gain - 9_600.0).abs() < 1.0);

        let less = weighed(&model, &cold(100_000), Action::Compact);
        assert!((less.cost - 25_000.0).abs() < 1.0, "{}", less.cost);
        assert!((less.gain - 4_600.0).abs() < 1.0, "{}", less.gain);
        assert!((less.pays_back_after().unwrap() - 5.0).abs() < 1.0);
    }

    #[test]
    fn cold_the_old_outputs_are_cleared_first_whatever_they_weigh() {
        let model = sonnet();
        let cold = CostInputs {
            cold: true,
            freed: 500,
            turns: 1,
            ..inputs()
        };
        let decision = model.decide(&cold);
        assert_eq!(
            (decision.action, decision.reason),
            (Action::Mask, Reason::Cost)
        );
        assert!(decision.option(Action::Mask).unwrap().cost < 0.0);
        let hot = CostInputs {
            cold: false,
            ..cold
        };
        assert_eq!(model.decide(&hot).action, Action::Continue);
    }

    #[test]
    fn someone_who_waits_gets_a_cold_compaction_only_past_the_zone_or_when_it_is_much_better() {
        let waiting = sonnet();
        let unattended = sonnet().with_interactive(false);
        let cold = CostInputs {
            prompt: 150_000,
            freed: 0,
            cold: true,
            turns: 7,
            ..inputs()
        };
        // 7 turns of 7 100 saved: better than continuing, but by little.
        let net = weighed(&waiting, &cold, Action::Compact).net;
        let wait = 0.2 * 1.25 * 150_000.0;
        assert!(net > 0.0 && net < wait, "{net} against {wait}");
        assert_eq!(unattended.decide(&cold).action, Action::Compact);
        assert_eq!(waiting.decide(&cold).action, Action::Continue);
        // Past the zone, the wait is paid.
        let past = CostInputs {
            quality: 100_000,
            ..cold
        };
        assert_eq!(waiting.decide(&past).action, Action::Compact);
        // A much better one is paid too.
        let long = CostInputs { turns: 60, ..cold };
        assert_eq!(waiting.decide(&long).action, Action::Compact);
    }

    #[test]
    fn past_the_zone_the_gain_of_clearing_doubles() {
        let model = sonnet();
        let inside = weighed(&model, &inputs(), Action::Mask);
        let past = weighed(
            &model,
            &CostInputs {
                quality: 50_000,
                ..inputs()
            },
            Action::Mask,
        );
        assert!((past.gain - 2.0 * inside.gain).abs() < 1e-9);
        assert!(past.net > inside.net);
    }

    #[test]
    fn the_hard_ceiling_compacts_whatever_it_costs_and_even_with_the_autocompact_off() {
        let off = sonnet().with_autocompact(false);
        let full = CostInputs {
            prompt: 900_000,
            freed: 0,
            turns: 1,
            ..inputs()
        };
        for model in [sonnet(), off] {
            let decision = model.decide(&full);
            assert_eq!(
                (decision.action, decision.reason),
                (Action::Compact, Reason::Ceiling)
            );
        }
        let below = CostInputs {
            prompt: 150_000,
            turns: 40,
            ..inputs()
        };
        let decision = off.decide(&below);
        assert_eq!(
            (decision.action, decision.reason),
            (Action::Continue, Reason::Disabled)
        );
        assert_ne!(sonnet().decide(&below).action, Action::Continue);
    }

    #[test]
    fn a_model_without_a_cache_acts_only_past_its_zone_or_at_the_ceiling() {
        let model = CostModel::new(Prices::of("ollama/qwen3:8b"), CostParams::default());
        let inside = CostInputs {
            prompt: 150_000,
            cold: true,
            ..inputs()
        };
        let decision = model.decide(&inside);
        assert_eq!(
            (decision.action, decision.reason),
            (Action::Continue, Reason::Held)
        );
        assert_eq!(decision.options.len(), 1);
        let past = CostInputs {
            prompt: 250_000,
            freed: 120_000,
            ..inputs()
        };
        assert_ne!(model.decide(&past).action, Action::Continue);
    }

    #[test]
    fn nothing_is_proposed_that_frees_nothing() {
        let model = sonnet();
        let bare = CostInputs {
            prompt: 5_000,
            kept: 8_000,
            freed: 0,
            ..inputs()
        };
        assert_eq!(model.decide(&bare).options.len(), 1);
    }

    /// The decision does not change when a price is 20 % off, on cases that are not a coin toss.
    #[test]
    fn the_decision_holds_when_a_price_is_twenty_percent_off() {
        let cases = [
            // Hot, a lot to clear before a small tail: clear.
            CostInputs {
                tail: 5_000,
                freed: 90_000,
                turns: 10,
                ..inputs()
            },
            // Hot, little to clear before a big tail: wait.
            CostInputs {
                tail: 80_000,
                freed: 4_000,
                turns: 4,
                prompt: 120_000,
                ..inputs()
            },
            // Cold, anything to clear: clear.
            CostInputs {
                cold: true,
                freed: 30_000,
                ..inputs()
            },
            // Hot and early in the task, far from everything: wait.
            CostInputs {
                prompt: 20_000,
                freed: 0,
                turns: 6,
                ..inputs()
            },
            // Hot, far past the zone, many turns left: compact.
            CostInputs {
                prompt: 400_000,
                freed: 0,
                kept: 8_000,
                turns: 30,
                ..inputs()
            },
        ];
        for model in [
            "claude-haiku-5-5",
            "claude-sonnet-5-5",
            "claude-fable-5-1",
            "gemini-3.1-pro",
        ] {
            let base = CostModel::new(Prices::of(model), CostParams::default());
            for (index, case) in cases.iter().enumerate() {
                let expected = base.decide(case).action;
                for factor in [0.8, 1.2] {
                    let by_read = Prices::of(model).overridden(&crate::PriceOverride {
                        read: Some(Prices::of(model).read() * factor),
                        ..Default::default()
                    });
                    let by_write = Prices::of(model).overridden(&crate::PriceOverride {
                        write: Some(Prices::of(model).write() * factor),
                        ..Default::default()
                    });
                    let by_output = Prices::of(model).overridden(&crate::PriceOverride {
                        output: Some(Prices::of(model).output() * factor),
                        ..Default::default()
                    });
                    for (name, prices) in [
                        ("read", by_read),
                        ("write", by_write),
                        ("output", by_output),
                        ("all", Prices::of(model).scaled(factor)),
                    ] {
                        let model_off = CostModel::new(prices, CostParams::default());
                        assert_eq!(
                            model_off.decide(case).action,
                            expected,
                            "{model}, case {index}, {name} × {factor}"
                        );
                    }
                }
            }
        }
    }

    /// A session of 150k that its person left for the night, a summary of 8k to 8k.
    fn away(prompt: u64) -> CostInputs {
        CostInputs {
            prompt,
            freed: 0,
            summary: 8_000,
            kept: 8_000,
            turns: 8,
            cold: true,
            ..inputs()
        }
    }

    fn odds(p_return: f64) -> RelayInputs {
        RelayInputs {
            p_return,
            p_full: 0.1,
            p_slot: None,
        }
    }

    fn cost_of(decision: &Decision, action: Action) -> f64 {
        decision.option(action).unwrap().cost
    }

    #[test]
    fn a_return_after_the_expiry_of_150k_costs_a_sixth_with_a_relay() {
        let model = sonnet();
        let decision = model.after_expiry(&away(150_000), &odds(0.3));
        // W·P + 8·r·P = 187,5k + 60k; the relay: 10k + 3,2k + 9,4k of loss + 18,75k of recourse.
        assert!((cost_of(&decision, Action::Continue) - 247_500.0).abs() < 1.0);
        assert!((cost_of(&decision, Action::Relay) - 41_325.0).abs() < 1.0);
        assert_eq!(
            (decision.action, decision.reason),
            (Action::Relay, Reason::Cost)
        );
        assert_eq!(decision.relay, Some(odds(0.3)));
        // Compacting cold at the return costs more than the relay: it pays the summary then.
        assert!(cost_of(&decision, Action::Compact) > 5.0 * cost_of(&decision, Action::Relay));
    }

    #[test]
    fn a_small_session_goes_on_as_it_is_after_the_expiry() {
        let model = sonnet();
        let small = CostInputs {
            summary: 2_000,
            ..away(10_000)
        };
        let decision = model.after_expiry(&small, &odds(0.3));
        // 15,1k against 16,5k: under the margin of a quarter.
        assert!(cost_of(&decision, Action::Relay) < cost_of(&decision, Action::Continue));
        assert_eq!(
            (decision.action, decision.reason),
            (Action::Continue, Reason::Held)
        );
    }

    #[test]
    fn a_session_the_person_often_undoes_the_relay_of_goes_on_as_it_is() {
        let model = sonnet();
        let always = RelayInputs {
            p_return: 0.5,
            p_full: 1.0,
            p_slot: None,
        };
        // The recourse pays the whole prefix again, on top of the relay.
        let decision = model.after_expiry(&away(40_000), &always);
        assert_eq!(decision.action, Action::Continue);
    }

    #[test]
    fn the_summary_is_prepared_when_the_return_is_likely_late_and_the_prefix_big() {
        let model = sonnet();
        let likely = model.while_away(&away(150_000), &odds(0.6), Waiting::Preparable);
        // Leaving costs 0,6 · min(247,5k, 212,6k); preparing 7,5k + 40k + 0,6 · 41,3k.
        assert!((cost_of(&likely, Action::Continue) - 127_545.0).abs() < 1.0);
        assert!((cost_of(&likely, Action::Prepare) - 72_295.0).abs() < 1.0);
        assert_eq!(
            (likely.action, likely.reason),
            (Action::Prepare, Reason::Cost)
        );
        // A person who is back within the minute: the 47,5k for the summary are lost.
        let unlikely = model.while_away(&away(150_000), &odds(0.05), Waiting::Preparable);
        assert_eq!(
            (unlikely.action, unlikely.reason),
            (Action::Continue, Reason::Held)
        );
        // And a small prefix does not pay the summary whoever returns.
        let small = model.while_away(&away(10_000), &odds(0.9), Waiting::Preparable);
        assert_eq!(small.action, Action::Continue);
    }

    #[test]
    fn without_a_cache_with_a_known_ttl_or_with_the_interventions_off_nothing_is_prepared() {
        let likely = odds(0.9);
        let gemini = CostModel::new(Prices::of("gemini-3.1-pro"), CostParams::default());
        let decision = gemini.while_away(&away(150_000), &likely, Waiting::Preparable);
        assert_eq!(
            (decision.action, decision.reason),
            (Action::Continue, Reason::Held)
        );
        assert_eq!(
            gemini.after_expiry(&away(150_000), &likely).action,
            Action::Continue
        );

        let off = sonnet().with_autocompact(false);
        let decision = off.while_away(&away(150_000), &likely, Waiting::Preparable);
        assert_eq!(
            (decision.action, decision.reason),
            (Action::Continue, Reason::Disabled)
        );
        assert_eq!(
            off.after_expiry(&away(150_000), &likely).action,
            Action::Continue
        );
    }

    #[test]
    fn the_odds_of_a_relay_decision_are_journaled_with_it() {
        let model = sonnet();
        let decision = model.after_expiry(&away(150_000), &odds(0.3));
        let json = serde_json::to_string(&decision).unwrap();
        assert!(json.contains("p_return"));
        assert_eq!(serde_json::from_str::<Decision>(&json).unwrap(), decision);
        // A decision of before the relays has no odds, and none are written for it.
        let plain = serde_json::to_string(&model.decide(&inputs())).unwrap();
        assert!(!plain.contains("relay"));
        assert!(
            serde_json::from_str::<Decision>(&plain)
                .unwrap()
                .relay
                .is_none()
        );
    }

    fn slot(p_return: f64, p_slot: f64) -> RelayInputs {
        RelayInputs {
            p_slot: Some(p_slot),
            ..odds(p_return)
        }
    }

    #[test]
    fn a_ping_is_sent_when_a_return_within_the_lifetime_it_adds_is_likely_enough() {
        let model = sonnet();
        // r·P = 7,5k against h·(W − r)·P: 18k at 10 %, past the margin; 7,2k at 4 %, short of it.
        let likely = model.while_away(&away(150_000), &slot(0.05, 0.1), Waiting::Preparable);
        let keep = likely.option(Action::Keep).unwrap();
        assert!((keep.gain - 18_000.0).abs() < 1.0, "{keep:?}");
        assert!((keep.net - 10_500.0).abs() < 1.0, "{keep:?}");
        assert_eq!((likely.action, likely.reason), (Action::Keep, Reason::Cost));
        let unlikely = model.while_away(&away(150_000), &slot(0.05, 0.04), Waiting::Preparable);
        assert_eq!(unlikely.action, Action::Continue);
        // No ping left: the option is not weighed.
        let spent = model.while_away(&away(150_000), &odds(0.05), Waiting::Preparable);
        assert!(spent.option(Action::Keep).is_none());
    }

    #[test]
    fn a_late_return_that_is_likely_prefers_the_summary_to_the_ping() {
        let model = sonnet();
        let decision = model.while_away(&away(150_000), &slot(0.6, 0.1), Waiting::Preparable);
        assert!(decision.option(Action::Keep).unwrap().net > 0.0);
        assert_eq!(decision.action, Action::Prepare);
    }

    #[test]
    fn once_the_summary_is_ready_the_expiry_only_weighs_the_ping() {
        let model = sonnet();
        let ready = model.while_away(&away(150_000), &slot(0.6, 0.1), Waiting::Ready);
        assert!(ready.option(Action::Prepare).is_none());
        assert_eq!(ready.action, Action::Keep);
        let ready = model.while_away(&away(150_000), &slot(0.6, 0.01), Waiting::Ready);
        assert_eq!(
            (ready.action, ready.reason),
            (Action::Continue, Reason::Held)
        );
        // Without a cache that expires, no ping either.
        let gemini = CostModel::new(Prices::of("gemini-3.1-pro"), CostParams::default());
        assert_eq!(
            gemini
                .while_away(&away(150_000), &slot(0.6, 0.9), Waiting::Ready)
                .action,
            Action::Continue
        );
    }
}
