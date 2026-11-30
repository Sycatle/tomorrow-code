//! How much conversation a model holds, and where a session acts on it (ADR 0007, 0018).

use tmrw_provider::ClaudeModel;

use crate::Family;

/// Bytes of JSON per token: what a conversation is estimated at until a session has counted its
/// own, and what the budget of a tool result is expressed in.
pub const BYTES_PER_TOKEN: u64 = 4;

/// Share of the window, in percent, where the hard ceiling stands. What is left holds the answer,
/// at most `max_tokens`.
pub const HARD_PERCENT: u64 = 90;

/// Where the quality zone of a model starts, in tokens, unless a price tier or the setting says
/// otherwise: the size past which a model reads its context less well.
pub const QUALITY_TOKENS: u64 = 200_000;

/// Past this many tokens a request to Gemini 3.1 Pro pays the doubled rate.
const GEMINI_PRICE_TIER: u64 = 200_000;

/// The least bytes per token a session believes, and the most.
const MIN_BYTES_PER_TOKEN: f64 = 1.5;
const MAX_BYTES_PER_TOKEN: f64 = 8.0;
/// The growth, in bytes, between two counted calls under which the ratio is not measured.
const MIN_CALIBRATION_BYTES: u64 = 4_096;
/// The weight of a new measure of the ratio in the moving average.
const CALIBRATION_WEIGHT: f64 = 0.25;

/// The number of tokens past which a request to `model` is billed at a higher rate, for the two
/// models that have such a tier: Haiku 5.5 and Gemini 3.1 Pro (ADR 0018).
fn price_tier(model: &str) -> Option<u64> {
    if let Some(tier) = ClaudeModel::parse(model).and_then(|model| model.price_tier()) {
        return Some(tier);
    }
    let gemini_3_1_pro = model
        .to_ascii_lowercase()
        .replace('.', "-")
        .contains("gemini-3-1-pro");
    (gemini_3_1_pro && Family::of(model) == Family::Gemini).then_some(GEMINI_PRICE_TIER)
}

/// The window of a model and the two sizes, in tokens, that matter to a session: the hard
/// ceiling, where a compaction is forced whatever it costs, and the quality zone, past which the
/// cost model has a reason to shrink the context (ADR 0018).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContextWindow {
    size: u64,
    hard_at: u64,
    /// The price tier the quality zone never goes above.
    tier: Option<u64>,
    quality: u64,
}

impl ContextWindow {
    /// A window no conversation reaches: nothing is masked nor compacted. What a provider
    /// declares with `u64::MAX` tokens, and what a bench uses to time the conversation alone.
    pub const fn unbounded() -> Self {
        Self {
            size: u64::MAX,
            hard_at: u64::MAX,
            tier: None,
            quality: u64::MAX,
        }
    }

    /// The window of `model`, `size` tokens as its provider declares them, a reply taking
    /// `max_tokens` at most. The hard ceiling is 90 % of the window less the reply (less a
    /// quarter of the window at most, so that a small window keeps room for its prompt); the
    /// quality zone starts at 200 000 tokens, at the price tier of the model when it has one and
    /// that is lower, and no later than five eighths of the ceiling, so that the cost model acts
    /// before the ceiling forces it.
    pub fn new(model: &str, size: u64, max_tokens: u64) -> Self {
        if size == u64::MAX {
            return Self::unbounded();
        }
        let window = Self {
            size,
            hard_at: 0,
            tier: price_tier(model),
            quality: 0,
        }
        .with_hard_percent(HARD_PERCENT, max_tokens);
        window.with_quality(QUALITY_TOKENS.min(window.hard_at / 8 * 5))
    }

    /// The same window with the quality zone starting at `tokens`: never above a price tier of
    /// the model, nor above the hard ceiling.
    pub fn with_quality(self, tokens: u64) -> Self {
        let tier = self.tier.unwrap_or(u64::MAX);
        Self {
            quality: tokens.min(tier).min(self.hard_at).max(1),
            ..self
        }
    }

    /// The same window with the hard ceiling at `percent` of the window less `max_tokens`.
    pub fn with_hard_percent(self, percent: u64, max_tokens: u64) -> Self {
        if self.size == u64::MAX {
            return self;
        }
        let reserve = max_tokens.min(self.size / 4);
        let share = (u128::from(self.size) * u128::from(percent.min(100)) / 100) as u64;
        let hard_at = share.saturating_sub(reserve).max(1);
        Self {
            hard_at,
            quality: self.quality.min(hard_at),
            ..self
        }
    }

    pub fn size(&self) -> u64 {
        self.size
    }

    /// Where a compaction is forced: past it the request would not fit.
    pub fn hard_at(&self) -> u64 {
        self.hard_at
    }

    /// Where the quality zone starts: `P_q`.
    pub fn quality(&self) -> u64 {
        self.quality
    }

    /// A tenth of the quality zone, three limits at once: the smallest gain worth rewriting the
    /// conversation, the budget of the recent turns a compaction keeps word for word, and the
    /// growth a conversation needs after a rewrite before the next look at it. At least one: a
    /// window of a few tokens still moves.
    pub fn batch(&self) -> u64 {
        (self.quality.min(self.hard_at) / 10).max(1)
    }

    /// The share of the budget of a tool result that a request of `tokens` leaves: the whole of
    /// it in the quality zone, then `P_q / P`, since a token that enters past the zone is read at
    /// every turn that follows.
    pub fn tool_output_scale(&self, tokens: u64) -> f64 {
        match tokens > self.quality {
            true => self.quality as f64 / tokens as f64,
            false => 1.0,
        }
    }
}

/// How many tokens the next request holds. A call of the provider counts them exactly; what the
/// conversation gained since is estimated from its bytes, and so is everything before the first
/// call, and after a rewrite. The ratio of bytes to tokens is the one the session measured.
#[derive(Debug, Clone, Copy)]
pub struct ContextMeter {
    anchor: Option<Anchor>,
    bytes_per_token: f64,
}

impl Default for ContextMeter {
    fn default() -> Self {
        Self {
            anchor: None,
            bytes_per_token: BYTES_PER_TOKEN as f64,
        }
    }
}

/// What a call counted, and how many bytes the conversation had then.
#[derive(Debug, Clone, Copy)]
struct Anchor {
    tokens: u64,
    bytes: u64,
}

impl ContextMeter {
    /// A call that held `tokens` tokens (the answer included) left the conversation at
    /// `history_bytes` bytes. Two counted calls apart by enough bytes give a measure of the
    /// ratio, folded into a moving average.
    pub fn observe(&mut self, tokens: u64, history_bytes: u64) {
        if let Some(before) = self.anchor
            && history_bytes >= before.bytes + MIN_CALIBRATION_BYTES
            && tokens > before.tokens
        {
            let measured = (history_bytes - before.bytes) as f64 / (tokens - before.tokens) as f64;
            self.bytes_per_token = (self.bytes_per_token * (1.0 - CALIBRATION_WEIGHT)
                + measured * CALIBRATION_WEIGHT)
                .clamp(MIN_BYTES_PER_TOKEN, MAX_BYTES_PER_TOKEN);
        }
        self.anchor = Some(Anchor {
            tokens,
            bytes: history_bytes,
        });
    }

    /// The bytes of JSON a token weighs, as this session measured it.
    pub fn bytes_per_token(&self) -> f64 {
        self.bytes_per_token
    }

    /// The tokens `bytes` bytes make.
    pub fn tokens_of(&self, bytes: u64) -> u64 {
        (bytes as f64 / self.bytes_per_token) as u64
    }

    /// The bytes `tokens` tokens make.
    pub fn bytes_of(&self, tokens: u64) -> u64 {
        (tokens as f64 * self.bytes_per_token) as u64
    }

    /// The conversation was rewritten: what was counted no longer describes it.
    pub fn forget(&mut self) {
        self.anchor = None;
    }

    /// The conversation lost `freed_bytes` bytes of old content, and what was counted still
    /// describes the rest.
    pub fn shrunk(&mut self, freed_bytes: u64) {
        let freed_tokens = self.tokens_of(freed_bytes);
        if let Some(anchor) = &mut self.anchor {
            anchor.tokens = anchor.tokens.saturating_sub(freed_tokens);
            anchor.bytes = anchor.bytes.saturating_sub(freed_bytes);
        }
    }

    /// The tokens of the next request, the conversation being `history_bytes` bytes. `fixed_bytes`
    /// is what no call has counted yet: the system prompt and the tools; it is asked for only
    /// when nothing was counted.
    pub fn estimate(&self, history_bytes: u64, fixed_bytes: impl FnOnce() -> u64) -> u64 {
        match self.anchor {
            Some(anchor) => {
                anchor.tokens + self.tokens_of(history_bytes.saturating_sub(anchor.bytes))
            }
            None => self.tokens_of(fixed_bytes() + history_bytes),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const REPLY: u64 = 32_000;

    #[test]
    fn the_hard_ceiling_is_ninety_percent_of_the_window_less_the_reply() {
        let window = ContextWindow::new("gpt-5.5", 272_000, REPLY);
        assert_eq!(window.hard_at(), 244_800 - 32_000);
        assert_eq!(window.size(), 272_000);
        for model in ["claude-sonnet-5-5", "claude-opus-4-6", "gemini-2.5-pro"] {
            let window = ContextWindow::new(model, 1_000_000, REPLY);
            assert_eq!(window.hard_at(), 868_000, "{model}");
        }
        assert_eq!(
            ContextWindow::new("claude-sonnet-4-5", 200_000, REPLY).hard_at(),
            148_000
        );
    }

    #[test]
    fn a_small_window_keeps_a_quarter_of_it_at_most_for_the_reply() {
        let local = ContextWindow::new("ollama/qwen3:8b", 8_192, REPLY);
        assert_eq!(local.hard_at(), 7_372 - 2_048);
        assert!(local.quality() < local.hard_at());
    }

    #[test]
    fn the_quality_zone_starts_at_200k_and_below_what_the_ceiling_leaves() {
        let big = ContextWindow::new("claude-sonnet-5-5", 1_000_000, REPLY);
        assert_eq!(big.quality(), 200_000);
        let standard = ContextWindow::new("claude-sonnet-4-5", 200_000, REPLY);
        assert_eq!(standard.quality(), 148_000 / 8 * 5);
        assert!(standard.quality() < standard.hard_at());
    }

    #[test]
    fn haiku_5_5_and_gemini_3_1_pro_stay_under_their_price_tier() {
        for (model, tier) in [
            ("claude-haiku-5-5", 100_000),
            ("gemini-3.1-pro", 200_000),
            ("gemini-3.1-pro-preview", 200_000),
            ("models/gemini-3.1-pro", 200_000),
        ] {
            let window = ContextWindow::new(model, 1_000_000, REPLY);
            assert_eq!(window.quality(), tier, "{model}");
            assert_eq!(
                window.with_quality(900_000).quality(),
                tier,
                "{model}: a setting does not go above the tier"
            );
        }
        for model in ["claude-haiku-4-5", "gemini-3-flash", "gemini-2.5-pro"] {
            let window = ContextWindow::new(model, 1_000_000, REPLY);
            assert_eq!(window.quality(), 200_000, "{model}");
            assert_eq!(window.with_quality(300_000).quality(), 300_000, "{model}");
        }
    }

    #[test]
    fn the_quality_zone_is_never_above_the_hard_ceiling() {
        let window = ContextWindow::new("claude-sonnet-4-5", 200_000, REPLY);
        assert_eq!(window.with_quality(900_000).quality(), window.hard_at());
        let tightened = window.with_hard_percent(50, REPLY);
        assert_eq!(tightened.hard_at(), 100_000 - 32_000);
        assert!(tightened.quality() <= tightened.hard_at());
    }

    #[test]
    fn a_tenth_of_the_quality_zone_is_the_batch() {
        let window = ContextWindow::new("claude-sonnet-5-5", 1_000_000, REPLY);
        assert_eq!(window.batch(), 20_000);
        assert_eq!(window.with_quality(50_000).batch(), 5_000);
    }

    #[test]
    fn an_unbounded_window_never_asks_for_anything() {
        for window in [
            ContextWindow::unbounded(),
            ContextWindow::new("claude-sonnet-4-5", u64::MAX, REPLY),
        ] {
            assert_eq!(window, ContextWindow::unbounded());
            assert_eq!(window.size(), u64::MAX);
            assert_eq!(window.hard_at(), u64::MAX);
            assert!(window.batch() * super::BYTES_PER_TOKEN > 0);
            assert_eq!(window.with_hard_percent(10, REPLY), window);
        }
    }

    #[test]
    fn a_tiny_window_still_has_a_batch() {
        assert_eq!(ContextWindow::new("ollama/tiny", 8, REPLY).batch(), 1);
        assert_eq!(ContextWindow::new("ollama/tiny", 0, REPLY).batch(), 1);
    }

    #[test]
    fn a_tool_result_gets_the_whole_budget_in_the_quality_zone_and_less_past_it() {
        let window = ContextWindow::new("claude-sonnet-5-5", 1_000_000, REPLY);
        assert_eq!(window.tool_output_scale(200_000), 1.0);
        assert_eq!(window.tool_output_scale(10), 1.0);
        assert_eq!(window.tool_output_scale(400_000), 0.5);
    }

    #[test]
    fn nothing_counted_is_estimated_from_the_bytes_with_the_fixed_part() {
        let meter = ContextMeter::default();
        assert_eq!(meter.estimate(4_000, || 1_000), 1_250);
    }

    #[test]
    fn a_counted_call_anchors_the_estimate_and_the_growth_is_added() {
        let mut meter = ContextMeter::default();
        meter.observe(10_000, 30_000);
        let never = || unreachable!("a counted call needs no estimate of the fixed part");
        assert_eq!(meter.estimate(30_000, never), 10_000);
        assert_eq!(meter.estimate(30_400, never), 10_100);
        meter.shrunk(8_000);
        assert_eq!(meter.estimate(22_000, never), 8_000);
        meter.forget();
        assert_eq!(meter.estimate(8_000, || 0), 2_000);
    }

    #[test]
    fn the_ratio_follows_what_the_provider_counted_and_stays_in_bounds() {
        let mut meter = ContextMeter::default();
        meter.observe(10_000, 40_000);
        // 20 000 bytes for 5 000 tokens: the same ratio, nothing moves.
        meter.observe(15_000, 60_000);
        assert_eq!(meter.bytes_per_token(), 4.0);
        // 30 000 bytes for 10 000 tokens: 3 bytes a token, a quarter of the way there.
        meter.observe(25_000, 90_000);
        assert!((meter.bytes_per_token() - 3.75).abs() < 1e-9);
        // Too small a growth measures nothing.
        meter.observe(25_100, 90_400);
        assert!((meter.bytes_per_token() - 3.75).abs() < 1e-9);
        // An absurd measure is clamped.
        for step in 1..=60 {
            meter.observe(25_100 + step * 10, 90_400 + step * 100_000);
        }
        assert!(meter.bytes_per_token() <= MAX_BYTES_PER_TOKEN);
    }

    #[test]
    fn bytes_and_tokens_convert_with_the_ratio_of_the_session() {
        let meter = ContextMeter::default();
        assert_eq!(meter.tokens_of(4_000), 1_000);
        assert_eq!(meter.bytes_of(1_000), 4_000);
    }

    #[test]
    fn a_rewrite_forgets_the_anchor_but_not_the_ratio() {
        let mut meter = ContextMeter::default();
        meter.observe(10_000, 40_000);
        meter.observe(20_000, 70_000);
        let measured = meter.bytes_per_token();
        assert!(measured < 4.0);
        meter.forget();
        meter.observe(5_000, 20_000);
        assert_eq!(meter.bytes_per_token(), measured);
        assert_eq!(meter.estimate(20_000, || 0), 5_000);
    }
}
