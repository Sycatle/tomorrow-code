//! How much conversation a model holds, and when a session acts on it (ADR 0007, 0018).

use tmrw_provider::ClaudeModel;

use crate::Family;

/// Bytes of JSON per token: what a conversation is estimated at until a provider has counted it.
pub const BYTES_PER_TOKEN: u64 = 4;

/// Share of the window, in percent, where the compaction starts. What is left holds the answer,
/// at most `max_tokens`, and the request that asks for the summary.
const COMPACT_PERCENT: u64 = 80;

/// Past this many tokens a request to Gemini 3.1 Pro pays the doubled rate.
const GEMINI_PRICE_TIER: u64 = 200_000;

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

/// The window of a model and the sizes, in tokens, where a session acts on its context: the old
/// tool outputs are masked first, then the conversation is compacted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContextWindow {
    size: u64,
    compact_at: u64,
}

impl ContextWindow {
    /// A window no conversation reaches: nothing is masked nor compacted. What a provider
    /// declares with `u64::MAX` tokens, and what a bench uses to time the conversation alone.
    pub const fn unbounded() -> Self {
        Self {
            size: u64::MAX,
            compact_at: u64::MAX,
        }
    }

    /// The window of `model`, `size` tokens as its provider declares them. The compaction starts
    /// at 80 % of the window, or at the price tier of the model when it has one and that is
    /// lower (ADR 0018).
    pub fn new(model: &str, size: u64) -> Self {
        if size == u64::MAX {
            return Self::unbounded();
        }
        let compact_at = size * COMPACT_PERCENT / 100;
        Self {
            size,
            compact_at: price_tier(model).map_or(compact_at, |tier| compact_at.min(tier)),
        }
    }

    pub fn size(&self) -> u64 {
        self.size
    }

    /// Where the compaction starts.
    pub fn compact_at(&self) -> u64 {
        self.compact_at
    }

    /// Where the old tool outputs are masked: well before the compaction, since masking costs a
    /// batch of cache misses and the compaction a model call.
    pub fn mask_at(&self) -> u64 {
        self.compact_at / 8 * 5
    }

    /// A tenth of the compaction size, three limits at once: the smallest gain worth rewriting
    /// the conversation (a masking that frees less waits for more outputs), the budget of the
    /// recent turns a compaction keeps word for word, and the growth a conversation needs after a
    /// compaction before the next one (a window too small for its prompt compacts once, not at
    /// every call). At least one: a window of a few tokens still moves.
    pub fn batch(&self) -> u64 {
        (self.compact_at / 10).max(1)
    }
}

/// How many tokens the next request holds. A call of the provider counts them exactly; what the
/// conversation gained since is estimated from its bytes, and so is everything before the first
/// call, and after a rewrite.
#[derive(Debug, Clone, Copy, Default)]
pub struct ContextMeter {
    anchor: Option<Anchor>,
}

/// What a call counted, and how many bytes the conversation had then.
#[derive(Debug, Clone, Copy)]
struct Anchor {
    tokens: u64,
    bytes: u64,
}

impl ContextMeter {
    /// A call that held `tokens` tokens (the answer included) left the conversation at
    /// `history_bytes` bytes.
    pub fn observe(&mut self, tokens: u64, history_bytes: u64) {
        self.anchor = Some(Anchor {
            tokens,
            bytes: history_bytes,
        });
    }

    /// The conversation was rewritten: what was counted no longer describes it.
    pub fn forget(&mut self) {
        self.anchor = None;
    }

    /// The conversation lost `freed_bytes` bytes of old content, and what was counted still
    /// describes the rest.
    pub fn shrunk(&mut self, freed_bytes: u64) {
        if let Some(anchor) = &mut self.anchor {
            anchor.tokens = anchor.tokens.saturating_sub(freed_bytes / BYTES_PER_TOKEN);
            anchor.bytes = anchor.bytes.saturating_sub(freed_bytes);
        }
    }

    /// The tokens of the next request, the conversation being `history_bytes` bytes. `fixed_bytes`
    /// is what no call has counted yet: the system prompt and the tools; it is asked for only
    /// when nothing was counted.
    pub fn estimate(&self, history_bytes: u64, fixed_bytes: impl FnOnce() -> u64) -> u64 {
        match self.anchor {
            Some(anchor) => {
                anchor.tokens + history_bytes.saturating_sub(anchor.bytes) / BYTES_PER_TOKEN
            }
            None => (fixed_bytes() + history_bytes) / BYTES_PER_TOKEN,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_compaction_starts_at_four_fifths_of_a_window_that_is_not_tiered() {
        let window = ContextWindow::new("gpt-5.5", 272_000);
        assert_eq!(window.compact_at(), 217_600);
        let local = ContextWindow::new("ollama/qwen3:8b", 8_192);
        assert_eq!(local.compact_at(), 6_553);
        assert_eq!(local.size(), 8_192);
        for model in ["claude-sonnet-5-5", "claude-opus-4-6", "gemini-2.5-pro"] {
            let window = ContextWindow::new(model, 1_000_000);
            assert_eq!(window.compact_at(), 800_000, "{model}: no tier below 1 M");
        }
        assert_eq!(
            ContextWindow::new("claude-sonnet-4-5", 200_000).compact_at(),
            160_000
        );
    }

    #[test]
    fn haiku_5_5_and_gemini_3_1_pro_compact_below_their_price_tier() {
        for (model, tier) in [
            ("claude-haiku-5-5", 100_000),
            ("gemini-3.1-pro", 200_000),
            ("gemini-3.1-pro-preview", 200_000),
            ("models/gemini-3.1-pro", 200_000),
        ] {
            let window = ContextWindow::new(model, 1_000_000);
            assert_eq!(window.compact_at(), tier, "{model}");
            assert_eq!(window.mask_at(), tier / 8 * 5, "{model}");
        }
        assert_eq!(
            ContextWindow::new("claude-haiku-5-5", 80_000).compact_at(),
            64_000,
            "a window under the tier keeps its own threshold"
        );
        for model in ["claude-haiku-4-5", "gemini-3-flash", "gemini-2.5-pro"] {
            assert_eq!(ContextWindow::new(model, 1_000_000).compact_at(), 800_000);
        }
    }

    #[test]
    fn masking_comes_before_compaction() {
        let window = ContextWindow::new("claude-sonnet-4-5", 200_000);
        assert_eq!(window.mask_at(), 100_000);
        assert_eq!(window.batch(), 16_000);
        assert!(window.mask_at() < window.compact_at());
    }

    #[test]
    fn an_unbounded_window_never_asks_for_anything() {
        for window in [
            ContextWindow::unbounded(),
            ContextWindow::new("claude-sonnet-4-5", u64::MAX),
        ] {
            assert_eq!(window, ContextWindow::unbounded());
            assert_eq!(window.size(), u64::MAX);
            assert!(window.mask_at() > 1 << 50 && window.mask_at() < window.compact_at());
            assert!(window.batch() * super::BYTES_PER_TOKEN > 0);
        }
    }

    #[test]
    fn a_tiny_window_still_has_a_batch() {
        assert_eq!(ContextWindow::new("ollama/tiny", 8).batch(), 1);
        assert_eq!(ContextWindow::new("ollama/tiny", 0).batch(), 1);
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
}
