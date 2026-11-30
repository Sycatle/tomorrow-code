//! The cost model of the context (ADR 0018): what rewriting the conversation costs, what it
//! saves over the turns to come, and which of the options is worth it.
//!
//! Everything is in tokens of the base input price (see [`Prices`]). The model is pure: it takes
//! the sizes of the session in [`CostInputs`] and gives a [`Decision`] with the calculation that
//! led to it, which the journal keeps. It does not look at the conversation; the session does,
//! and only when it is worth the walk.

use serde::{Deserialize, Serialize};

use crate::Prices;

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
}

impl Action {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Continue => "continue",
            Self::Mask => "mask",
            Self::Compact => "compact",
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
}

impl Reason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ceiling => "ceiling",
            Self::Cost => "cost",
            Self::Disabled => "disabled",
            Self::Held => "held",
            Self::Manual => "manual",
        }
    }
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
}

impl Decision {
    /// The option that was weighed for `action`.
    pub fn option(&self, action: Action) -> Option<&Candidate> {
        self.options.iter().find(|option| option.action == action)
    }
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
        }
    }

    /// The least a masking must free to be worth its cache miss on a tail of `tail` tokens over
    /// the turns left: `X_min = (W − r)·T / (r·N̂)`, in tokens.
    pub fn least_freed(&self, tail: u64, turns: u64) -> u64 {
        let (read, write) = (self.prices.read(), self.prices.write());
        ((write - read).max(0.0) * tail as f64 / (read * turns.max(1) as f64)).ceil() as u64
    }

    /// Whether the entry that holds the end of the conversation takes the long lifetime:
    /// `π · (W_short − r) · P > (W_long − W_short) · ΔP`, with `prompt` the tokens `P` the entry
    /// holds and `written` the `ΔP` this call writes new. Where the cache has one lifetime, never.
    pub fn long_ttl(&self, prompt: u64, written: u64) -> bool {
        let Some(long) = self.prices.write_long() else {
            return false;
        };
        let (read, write) = (self.prices.read(), self.prices.write());
        LONG_TTL_ODDS * (write - read) * prompt as f64 > (long - write) * written as f64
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

    #[test]
    fn the_long_lifetime_goes_to_a_prefix_far_larger_than_what_the_call_writes() {
        let model = sonnet();
        // 0,3 · (1,25 − 0,05) = 0,36 per prefix token against 0,75 per token written.
        for (prompt, written, long) in [
            (100_000, 1_000, true),
            (100_000, 47_000, true),
            (100_000, 49_000, false),
            (100_000, 100_000, false),
            (0, 0, false),
            (1_000, 0, true),
        ] {
            assert_eq!(model.long_ttl(prompt, written), long, "{prompt}/{written}");
        }
    }

    #[test]
    fn a_cache_with_a_single_lifetime_never_takes_the_long_one() {
        for name in ["gpt-6.1", "gemini-3.1-pro", "ollama/qwen3:8b"] {
            let model = CostModel::new(Prices::of(name), CostParams::default());
            assert!(!model.long_ttl(1_000_000, 0), "{name}");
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
}
