//! What the prompt cache did on each call, and why it did not when it did not (ADR 0018).
//!
//! [`CacheTracker`] compares the segments of the cached prefix of a call with the previous call of
//! the same conversation, so that a call that read nothing says whether the tools, the system or
//! the lifetime of the entry is to blame. [`CacheTurn`] is what a session records of one call.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::Usage;

/// The lifetime of the entry that holds the tools and the system.
pub(crate) const PREFIX_TTL: Duration = Duration::from_secs(3600);
/// The lifetime of the entry that ends the conversation.
pub(crate) const TURN_TTL: Duration = Duration::from_secs(300);
/// A conversation not heard of for this long is forgotten by the tracker.
const RETENTION: Duration = Duration::from_secs(24 * 3600);
/// The shortest prefix the API caches. Anthropic's is 512 tokens on the recent Claude models and
/// 1 024 on the others: a request under the greater one may legitimately read and write nothing.
const MIN_CACHEABLE_TOKENS: u64 = 1_024;

/// Why a call did not read what it was expected to from the cache.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MissCause {
    /// Nothing was cached for this conversation yet.
    FirstTurn,
    /// The tools differ from the previous call's: everything after them is invalidated.
    ToolsChanged,
    /// The system prompt or the project context differ from the previous call's.
    SystemChanged,
    /// The previous call is older than the lifetime of the prefix entry.
    TtlExpired,
    /// Same prefix, within the lifetime, yet nothing was cached: the request is shorter than the
    /// least the API caches.
    BelowMinimum,
    /// The API reports thinking blocks that failed the prefix check, dropped or let through: what
    /// follows the first of them was not read from the cache, whatever the other diagnostics say.
    PrefixMismatch,
    /// The request moved to another account, which has no cache of this conversation.
    AccountSwitched,
    /// The session rewrote its own conversation (masking, compaction) since the previous call.
    OwnEdit,
    /// Same prefix, within the lifetime, long enough, yet nothing was read: evicted, or the
    /// provider says nothing.
    Unknown,
}

impl MissCause {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::FirstTurn => "first_turn",
            Self::ToolsChanged => "tools_changed",
            Self::SystemChanged => "system_changed",
            Self::TtlExpired => "ttl_expired",
            Self::BelowMinimum => "below_minimum",
            Self::PrefixMismatch => "prefix_mismatch",
            Self::AccountSwitched => "account_switched",
            Self::OwnEdit => "own_edit",
            Self::Unknown => "unknown",
        }
    }
}

impl std::fmt::Display for MissCause {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A miss the adapter diagnosed, sent before the end of the message it belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheMiss {
    pub cause: MissCause,
    /// Seconds since the previous call of the conversation, when there was one.
    pub idle_secs: Option<u64>,
}

/// What the cache did on one call to the model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheTurn {
    /// Input tokens read from the cache.
    pub read: u64,
    /// Input tokens written to the cache.
    pub written: u64,
    /// The part of `written` that has the long lifetime.
    #[serde(default)]
    pub written_1h: u64,
    /// Input tokens neither read nor written.
    pub input: u64,
    pub miss: Option<MissCause>,
    pub idle_secs: Option<u64>,
    /// The part of `input` that the cache would have served had the call added enough to it:
    /// a provider that caches a turn only from a minimum (Gemini 4: 2 050 tokens) processes the
    /// last tokens of a shorter one again at the full price. Not counted by the provider: the
    /// session works it out from the size of the call and of the one before it
    /// ([`CacheTurn::short_by`]).
    #[serde(default)]
    pub reprocessed: u64,
}

impl CacheTurn {
    pub fn new(usage: &Usage, miss: Option<CacheMiss>) -> Self {
        Self {
            read: usage.cache_read_input_tokens,
            written: usage.cache_creation_input_tokens,
            written_1h: usage
                .cache_creation_1h_input_tokens
                .min(usage.cache_creation_input_tokens),
            input: usage.input_tokens,
            miss: miss.map(|miss| miss.cause),
            idle_secs: miss.and_then(|miss| miss.idle_secs),
            reprocessed: 0,
        }
    }

    /// This call, which follows `previous` in the conversation, set against the `step` the
    /// provider caches an addition by: what it reprocesses at the full price. A call that adds
    /// `step` tokens or more is cached whole, and so is one that adds nothing (a retry); one that
    /// adds `added` less has the last `step` tokens of its request processed again, `step - added`
    /// of which the cache held. A call that read nothing, or that shrank the conversation (a
    /// compaction), starts a prefix, which no step applies to.
    #[must_use]
    pub fn short_by(self, previous: Option<&CacheTurn>, step: u64) -> Self {
        let reprocessed = match previous {
            Some(previous) if step > 0 && self.read > 0 => {
                let added = self
                    .context_tokens()
                    .saturating_sub(previous.context_tokens());
                match added {
                    0 => 0,
                    added if added >= step => 0,
                    added => (step - added).min(previous.context_tokens()),
                }
            }
            _ => 0,
        };
        Self {
            reprocessed,
            ..self
        }
    }

    /// What the call counted of its request, in tokens.
    pub fn context_tokens(&self) -> u64 {
        self.read + self.written + self.input
    }

    /// The share of the input tokens that came from the cache; `None` when the provider counted
    /// none.
    pub fn hit_rate(&self) -> Option<f64> {
        let total = self.context_tokens();
        (total > 0).then(|| self.read as f64 / total as f64)
    }

    /// The lifetime in seconds of the entry this call wrote, the longest one when it wrote both:
    /// Anthropic's 1 h and 5 min. `None` when it wrote nothing.
    pub fn ttl_secs(&self) -> Option<u64> {
        match (self.written_1h, self.written) {
            (_, 0) => None,
            (0, _) => Some(300),
            _ => Some(3600),
        }
    }
}

/// A hash of each segment of the cached prefix, in the order the API checks them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Segments {
    pub(crate) tools: [u8; 32],
    /// The system prompt and the frozen project context.
    pub(crate) system: [u8; 32],
}

/// Identity of one call for the cache diagnostics: which conversation it belongs to (model and
/// first user message) and the segments of its cached prefix.
pub(crate) struct Turn {
    pub(crate) key: [u8; 32],
    pub(crate) segments: Segments,
    /// The lifetime of the longest entry the call writes: [`PREFIX_TTL`] when the request has a
    /// breakpoint on its prefix (tools, system, frozen context), [`TURN_TTL`] when the end of the
    /// conversation is its only one. Past it, the call can read nothing.
    pub(crate) ttl: Duration,
}

#[derive(Debug)]
struct LastTurn {
    at: Instant,
    segments: Segments,
    ttl: Duration,
}

#[derive(Debug, Default)]
pub(crate) struct CacheTracker {
    last: Mutex<HashMap<[u8; 32], LastTurn>>,
}

impl CacheTracker {
    /// Records a finished call. Returns the miss when the API read nothing from the cache although
    /// a prefix was expected (or this is the first call), or reported `prefix_mismatches` thinking
    /// blocks that failed the prefix check.
    pub(crate) fn observe(
        &self,
        turn: &Turn,
        usage: &Usage,
        prefix_mismatches: usize,
        now: Instant,
    ) -> Option<CacheMiss> {
        let mut last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
        last.retain(|_, last| now.saturating_duration_since(last.at) < RETENTION);
        let previous = last.insert(
            turn.key,
            LastTurn {
                at: now,
                segments: turn.segments,
                ttl: turn.ttl,
            },
        );
        let idle = previous
            .as_ref()
            .map(|previous| now.saturating_duration_since(previous.at));
        let idle_secs = idle.map(|idle| idle.as_secs());
        let miss = |cause| Some(CacheMiss { cause, idle_secs });
        if prefix_mismatches > 0 {
            return miss(MissCause::PrefixMismatch);
        }
        if usage.cache_read_input_tokens > 0 {
            return None;
        }
        let (Some(previous), Some(idle)) = (previous, idle) else {
            return Some(CacheMiss {
                cause: MissCause::FirstTurn,
                idle_secs: None,
            });
        };
        let cause = if previous.segments.tools != turn.segments.tools {
            MissCause::ToolsChanged
        } else if previous.segments.system != turn.segments.system {
            MissCause::SystemChanged
        } else if idle > previous.ttl {
            MissCause::TtlExpired
        } else if usage.cache_creation_input_tokens == 0
            && usage.context_tokens() < MIN_CACHEABLE_TOKENS
        {
            MissCause::BelowMinimum
        } else {
            MissCause::Unknown
        };
        miss(cause)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A provider with a prompt cache, as far as the diagnostics see it: an entry per
    /// conversation that holds the segments it was written with, for the lifetime of the prefix.
    /// It answers what the API would for a call at a given time, the check of the thinking blocks
    /// included.
    #[derive(Default)]
    struct Simulator {
        written: Option<(Segments, Instant, Duration)>,
        /// Tokens of the conversation the entry covers.
        covered: u64,
    }

    /// What one simulated call is made of.
    struct Call {
        segments: Segments,
        /// The longest lifetime of the entries it writes.
        ttl: Duration,
        /// Tokens of the whole request.
        tokens: u64,
        /// Thinking blocks sent back on a prefix that is not the one they were signed on.
        stale_thinking: usize,
    }

    impl Simulator {
        fn serve(&mut self, call: &Call, at: Instant) -> (Usage, usize) {
            let live = self.written.filter(|(segments, written_at, ttl)| {
                *segments == call.segments && at.saturating_duration_since(*written_at) <= *ttl
            });
            let cacheable = call.tokens >= MIN_CACHEABLE_TOKENS;
            let (read, written) = match (live, cacheable) {
                (Some(_), _) => (
                    self.covered.min(call.tokens),
                    call.tokens.saturating_sub(self.covered),
                ),
                (None, true) => (0, call.tokens),
                (None, false) => (0, 0),
            };
            if cacheable {
                self.written = Some((call.segments, at, call.ttl));
                self.covered = call.tokens;
            }
            (
                Usage {
                    input_tokens: call.tokens - read - written,
                    cache_read_input_tokens: read,
                    cache_creation_input_tokens: written,
                    ..Usage::default()
                },
                call.stale_thinking,
            )
        }
    }

    fn segments(tools: u8, system: u8) -> Segments {
        Segments {
            tools: [tools; 32],
            system: [system; 32],
        }
    }

    fn call(tools: u8, system: u8, tokens: u64) -> Call {
        Call {
            segments: segments(tools, system),
            ttl: PREFIX_TTL,
            tokens,
            stale_thinking: 0,
        }
    }

    /// A call whose only breakpoint is the end of the conversation.
    fn short(tools: u8, system: u8, tokens: u64) -> Call {
        Call {
            ttl: TURN_TTL,
            ..call(tools, system, tokens)
        }
    }

    /// Runs `calls` through the simulator and the tracker, the n-th one `minutes[n]` minutes after
    /// the start, and returns what the tracker said of each.
    fn run(calls: &[(u64, Call)]) -> Vec<Option<MissCause>> {
        let tracker = CacheTracker::default();
        let mut simulator = Simulator::default();
        let start = Instant::now();
        calls
            .iter()
            .map(|(minutes, call)| {
                let at = start + Duration::from_secs(minutes * 60);
                let (usage, stale) = simulator.serve(call, at);
                let turn = Turn {
                    key: [1; 32],
                    segments: call.segments,
                    ttl: call.ttl,
                };
                tracker
                    .observe(&turn, &usage, stale, at)
                    .map(|miss| miss.cause)
            })
            .collect()
    }

    #[test]
    fn a_warm_conversation_has_no_miss_but_its_first_call() {
        let causes = run(&[
            (0, call(1, 1, 5_000)),
            (1, call(1, 1, 5_400)),
            (2, call(1, 1, 5_800)),
        ]);
        assert_eq!(causes, [Some(MissCause::FirstTurn), None, None]);
    }

    #[test]
    fn new_tools_are_a_miss_of_the_tools() {
        let causes = run(&[(0, call(1, 1, 5_000)), (1, call(2, 1, 5_400))]);
        assert_eq!(causes[1], Some(MissCause::ToolsChanged));
    }

    #[test]
    fn a_new_system_is_a_miss_of_the_system() {
        let causes = run(&[(0, call(1, 1, 5_000)), (1, call(1, 2, 5_400))]);
        assert_eq!(causes[1], Some(MissCause::SystemChanged));
    }

    #[test]
    fn tools_come_before_the_system() {
        let causes = run(&[(0, call(1, 1, 5_000)), (1, call(2, 2, 5_400))]);
        assert_eq!(causes[1], Some(MissCause::ToolsChanged));
    }

    #[test]
    fn an_entry_older_than_its_lifetime_is_expired() {
        let causes = run(&[(0, call(1, 1, 5_000)), (61, call(1, 1, 5_400))]);
        assert_eq!(causes[1], Some(MissCause::TtlExpired));
        let causes = run(&[(0, call(1, 1, 5_000)), (60, call(1, 1, 5_400))]);
        assert_eq!(causes[1], None, "the entry lives for the hour");
    }

    #[test]
    fn each_breakpoint_expires_on_its_own_lifetime() {
        // Only the end of the conversation is cached: it lives 5 min.
        let causes = run(&[(0, short(1, 1, 5_000)), (6, short(1, 1, 5_400))]);
        assert_eq!(causes[1], Some(MissCause::TtlExpired));
        let causes = run(&[(0, short(1, 1, 5_000)), (5, short(1, 1, 5_400))]);
        assert_eq!(causes[1], None);
        // With a prefix breakpoint the entry lives the hour: 6 minutes is nothing.
        let causes = run(&[(0, call(1, 1, 5_000)), (6, call(1, 1, 5_400))]);
        assert_eq!(causes[1], None);
    }

    #[test]
    fn a_request_under_the_minimum_caches_nothing() {
        let causes = run(&[(0, call(1, 1, 300)), (1, call(1, 1, 400))]);
        assert_eq!(
            causes,
            [Some(MissCause::FirstTurn), Some(MissCause::BelowMinimum)]
        );
    }

    #[test]
    fn thinking_blocks_that_failed_the_prefix_check_are_a_miss_whatever_was_read() {
        let mut stale = call(1, 1, 5_400);
        stale.stale_thinking = 2;
        let causes = run(&[(0, call(1, 1, 5_000)), (1, stale), (2, call(1, 1, 5_800))]);
        assert_eq!(causes[1], Some(MissCause::PrefixMismatch));
        assert_eq!(causes[2], None);
    }

    #[test]
    fn a_miss_nothing_explains_is_unknown() {
        let tracker = CacheTracker::default();
        let now = Instant::now();
        let turn = Turn {
            key: [1; 32],
            segments: segments(1, 1),
            ttl: PREFIX_TTL,
        };
        let usage = |read, written| Usage {
            input_tokens: 40,
            cache_read_input_tokens: read,
            cache_creation_input_tokens: written,
            ..Usage::default()
        };
        tracker.observe(&turn, &usage(0, 5_000), 0, now);

        let miss = tracker.observe(&turn, &usage(0, 5_000), 0, now + Duration::from_secs(60));

        assert_eq!(miss.map(|miss| miss.cause), Some(MissCause::Unknown));
    }

    #[test]
    fn the_idle_time_comes_with_the_miss() {
        let tracker = CacheTracker::default();
        let start = Instant::now();
        let turn = Turn {
            key: [1; 32],
            segments: segments(1, 1),
            ttl: PREFIX_TTL,
        };
        let usage = Usage {
            cache_creation_input_tokens: 5_000,
            ..Usage::default()
        };

        let first = tracker.observe(&turn, &usage, 0, start);
        let late = tracker.observe(&turn, &usage, 0, start + Duration::from_secs(61 * 60));

        assert_eq!(
            first,
            Some(CacheMiss {
                cause: MissCause::FirstTurn,
                idle_secs: None
            })
        );
        assert_eq!(
            late,
            Some(CacheMiss {
                cause: MissCause::TtlExpired,
                idle_secs: Some(61 * 60)
            })
        );
    }

    #[test]
    fn conversations_are_tracked_apart() {
        let tracker = CacheTracker::default();
        let now = Instant::now();
        let usage = Usage {
            cache_creation_input_tokens: 900,
            ..Usage::default()
        };
        let turn = |key| Turn {
            key: [key; 32],
            segments: segments(1, 1),
            ttl: PREFIX_TTL,
        };

        tracker.observe(&turn(1), &usage, 0, now);
        let miss = tracker.observe(&turn(9), &usage, 0, now);

        assert_eq!(miss.map(|miss| miss.cause), Some(MissCause::FirstTurn));
    }

    #[test]
    fn a_turn_tells_its_rate_and_the_lifetime_it_wrote() {
        let usage = Usage {
            input_tokens: 100,
            cache_read_input_tokens: 800,
            cache_creation_input_tokens: 100,
            cache_creation_1h_input_tokens: 0,
            ..Usage::default()
        };
        let turn = CacheTurn::new(&usage, None);

        assert_eq!(turn.hit_rate(), Some(0.8));
        assert_eq!(turn.ttl_secs(), Some(300));
        let long = CacheTurn {
            written_1h: 100,
            ..turn
        };
        assert_eq!(long.ttl_secs(), Some(3600));
        assert_eq!(CacheTurn::new(&Usage::default(), None).hit_rate(), None);
        assert_eq!(CacheTurn::new(&Usage::default(), None).ttl_secs(), None);
    }

    fn turn_of(read: u64, input: u64) -> CacheTurn {
        CacheTurn::new(
            &Usage {
                input_tokens: input,
                cache_read_input_tokens: read,
                ..Usage::default()
            },
            None,
        )
    }

    #[test]
    fn a_turn_shorter_than_the_step_has_its_last_tokens_processed_again() {
        let before = turn_of(6_000, 400);
        // 6 400 tokens, then 6 700: 300 added, 1 750 of the 2 050 last ones were cached.
        let short = turn_of(4_650, 2_050).short_by(Some(&before), 2_050);
        assert_eq!(short.context_tokens(), 6_700);
        assert_eq!(short.reprocessed, 1_750);

        let long = turn_of(6_000, 2_500).short_by(Some(&before), 2_050);
        assert_eq!(long.reprocessed, 0, "2 100 added: cached as it is");
        let exact = turn_of(6_000, 2_450).short_by(Some(&before), 2_050);
        assert_eq!(exact.reprocessed, 0, "2 050 added is the step");
    }

    #[test]
    fn nothing_is_reprocessed_without_a_step_a_warm_prefix_or_growth() {
        let before = turn_of(6_000, 400);
        let short = turn_of(4_650, 2_050);

        assert_eq!(short.short_by(Some(&before), 0).reprocessed, 0, "no step");
        assert_eq!(short.short_by(None, 2_050).reprocessed, 0, "first call");
        assert_eq!(
            turn_of(0, 6_700).short_by(Some(&before), 2_050).reprocessed,
            0,
            "nothing was read: a new prefix"
        );
        assert_eq!(
            turn_of(2_000, 300)
                .short_by(Some(&before), 2_050)
                .reprocessed,
            0,
            "the conversation shrank"
        );
        assert_eq!(
            turn_of(6_000, 400)
                .short_by(Some(&before), 2_050)
                .reprocessed,
            0,
            "a retry adds nothing"
        );
    }
}
