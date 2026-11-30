//! What the prompt cache did on each call, and why it did not when it did not (ADR 0018).
//!
//! [`CacheTracker`] compares the segments of the cached prefix of a call with the previous call of
//! the same conversation, so that a call that read nothing says whether the tools, the system or
//! the lifetime of the entry is to blame. [`CacheTurn`] is what a session records of one call.

use std::collections::HashMap;
use std::fmt;
use std::str::FromStr;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::Usage;
use crate::shared::{SharedMessage, Transcript};

/// The lifetime of the entry that holds the tools and the system.
pub(crate) const PREFIX_TTL: Duration = Duration::from_secs(3600);
/// The lifetime of the entry that ends the conversation.
pub(crate) const TURN_TTL: Duration = Duration::from_secs(300);
/// A conversation not heard of for this long is forgotten by the tracker.
const RETENTION: Duration = Duration::from_secs(24 * 3600);
/// The shortest prefix the API caches. Anthropic's is 512 tokens on the recent Claude models and
/// 1 024 on the others: a request under the greater one may legitimately read and write nothing.
const MIN_CACHEABLE_TOKENS: u64 = 1_024;
/// How many blocks before a breakpoint the API looks for an entry of the cache: a request that
/// added more since the previous one cannot find it.
const LOOKBACK_BLOCKS: u64 = 20;

/// Why a call did not read what it was expected to from the cache.
///
/// Written as text (`ttl_expired`, `own_edit(12)`) in the journal and in what a host reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(into = "String", try_from = "String")]
pub enum MissCause {
    /// Nothing was cached for this conversation yet.
    FirstTurn,
    /// The tools differ from the previous call's: everything after them is invalidated.
    ToolsChanged,
    /// The system prompt or the project context differ from the previous call's.
    SystemChanged,
    /// The effort differs from the previous call's.
    EffortChanged,
    /// The tool choice differs from the previous call's.
    ToolChoiceChanged,
    /// An image entered or left the conversation since the previous call.
    ImagesChanged,
    /// The previous call is older than the lifetime of the prefix entry.
    TtlExpired,
    /// More than the lookback of the API was added since the previous call: it cannot find its
    /// entry from the new breakpoint.
    LookbackExceeded,
    /// Same prefix, within the lifetime, yet nothing was cached: the request is shorter than the
    /// least the API caches (Anthropic: 512 or 1 024 tokens; Gemini: 4 096 for the 3.x and 4
    /// models, 2 048 for the 2.5 ones, told by `Capabilities::min_cacheable`).
    BelowMinimum,
    /// The last message of the previous call is no longer where it was, or the conversation is
    /// shorter: the messages were changed by something other than the session's own edit.
    MessagesChanged,
    /// The API reports thinking blocks that failed the prefix check, dropped or let through: what
    /// follows the first of them was not read from the cache, whatever the other diagnostics say.
    PrefixMismatch,
    /// The API removed the reasoning of another model from the request (OpenAI: a switch of
    /// model family, or to a less capable model): what follows it was not read from the cache.
    ModelMismatch,
    /// The API removed the reasoning of earlier turns from the request (OpenAI: the model uses
    /// the reasoning of the current turn only): what follows it was not read from the cache.
    TurnBoundary,
    /// The request moved to another account, which has no cache of this conversation.
    AccountSwitched,
    /// The session rewrote its own conversation (masking, compaction) since the previous call,
    /// by the decision of that id when the journal recorded one.
    OwnEdit(Option<u64>),
    /// Same prefix, within the lifetime, long enough, yet nothing was read: evicted, or the
    /// provider says nothing.
    Unknown,
}

impl MissCause {
    /// The name of the cause, without the decision of an `OwnEdit`.
    pub fn name(self) -> &'static str {
        match self {
            Self::FirstTurn => "first_turn",
            Self::ToolsChanged => "tools_changed",
            Self::SystemChanged => "system_changed",
            Self::EffortChanged => "effort_changed",
            Self::ToolChoiceChanged => "tool_choice_changed",
            Self::ImagesChanged => "images_changed",
            Self::TtlExpired => "ttl_expired",
            Self::LookbackExceeded => "lookback_exceeded",
            Self::BelowMinimum => "below_minimum",
            Self::MessagesChanged => "messages_changed",
            Self::PrefixMismatch => "prefix_mismatch",
            Self::ModelMismatch => "model_mismatch",
            Self::TurnBoundary => "turn_boundary",
            Self::AccountSwitched => "account_switched",
            Self::OwnEdit(_) => "own_edit",
            Self::Unknown => "unknown",
        }
    }
}

impl fmt::Display for MissCause {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OwnEdit(Some(decision)) => write!(f, "own_edit({decision})"),
            _ => f.write_str(self.name()),
        }
    }
}

/// Not a cause this version knows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownCause(String);

impl fmt::Display for UnknownCause {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "`{}` is not a cause of a cache miss", self.0)
    }
}

impl std::error::Error for UnknownCause {}

impl FromStr for MissCause {
    type Err = UnknownCause;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        const NAMED: [MissCause; 15] = [
            MissCause::FirstTurn,
            MissCause::ToolsChanged,
            MissCause::SystemChanged,
            MissCause::EffortChanged,
            MissCause::ToolChoiceChanged,
            MissCause::ImagesChanged,
            MissCause::TtlExpired,
            MissCause::LookbackExceeded,
            MissCause::BelowMinimum,
            MissCause::MessagesChanged,
            MissCause::PrefixMismatch,
            MissCause::ModelMismatch,
            MissCause::TurnBoundary,
            MissCause::AccountSwitched,
            MissCause::Unknown,
        ];
        if text == "own_edit" {
            return Ok(Self::OwnEdit(None));
        }
        if let Some(id) = text
            .strip_prefix("own_edit(")
            .and_then(|rest| rest.strip_suffix(')'))
            .and_then(|id| id.parse().ok())
        {
            return Ok(Self::OwnEdit(Some(id)));
        }
        NAMED
            .into_iter()
            .find(|cause| cause.name() == text)
            .ok_or_else(|| UnknownCause(text.to_owned()))
    }
}

impl From<MissCause> for String {
    fn from(cause: MissCause) -> Self {
        cause.to_string()
    }
}

impl TryFrom<String> for MissCause {
    type Error = UnknownCause;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        text.parse()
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
    /// a provider that caches a turn only from a minimum added (Gemini 4: 2 050 tokens, the
    /// final window it processes again) processes the last tokens of a shorter one again at the
    /// full price. Not the floor under which a request is not cached at all. Not counted by the provider: the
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

    /// The lifetime in seconds of the entry this call wrote on Anthropic, the longest one when it
    /// wrote both: 1 h and 5 min. `None` when it wrote nothing. For another provider, see
    /// [`CacheTurn::ttl_secs_on`].
    pub fn ttl_secs(&self) -> Option<u64> {
        self.ttl_within(ANTHROPIC_LIFETIMES)
    }

    /// The lifetime in seconds of the entry this call wrote on the provider of `model`, the
    /// longest one when it wrote both: OpenAI's 12 h and 30 min, Anthropic's 1 h and 5 min.
    /// `None` when it wrote nothing, or when the provider has no such lifetimes.
    pub fn ttl_secs_on(&self, model: &str) -> Option<u64> {
        self.ttl_within(lifetimes(model)?)
    }

    /// How long the conversation stays cached after this call, in seconds: the lifetime of what
    /// it wrote, or, for a call that wrote nothing but read, the short one, which a read grants
    /// at least. `None` when it did neither or the provider has no such lifetimes.
    pub fn lives_secs_on(&self, model: &str) -> Option<u64> {
        let lifetimes = lifetimes(model)?;
        self.ttl_within(lifetimes)
            .or_else(|| (self.read > 0).then_some(lifetimes.0))
    }

    fn ttl_within(&self, (short, long): (u64, u64)) -> Option<u64> {
        match (self.written_1h, self.written) {
            (_, 0) => None,
            (0, _) => Some(short),
            _ => Some(long),
        }
    }
}

/// The short and the long lifetime, in seconds, of an Anthropic cache entry.
const ANTHROPIC_LIFETIMES: (u64, u64) = (300, 3600);

/// The short and the long lifetime, in seconds, of the cache entries of the provider that serves
/// `model` (`prompt_cache_options.ttl` of OpenAI: 30 min, 12 h; Anthropic's `cache_control.ttl`:
/// 5 min, 1 h). `None` for a provider that does not announce any.
fn lifetimes(model: &str) -> Option<(u64, u64)> {
    match crate::route(model) {
        crate::OPENAI => Some((1800, 43200)),
        crate::ANTHROPIC => Some(ANTHROPIC_LIFETIMES),
        _ => None,
    }
}

/// A hash of each segment of the cached prefix, in the order the API checks them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Segments {
    pub(crate) tools: [u8; 32],
    /// The system prompt and the frozen project context.
    pub(crate) system: [u8; 32],
    /// The effort of the request (`output_config.effort`).
    pub(crate) effort: [u8; 32],
    /// The tool choice of the request.
    pub(crate) tool_choice: [u8; 32],
}

/// Identity of one call for the cache diagnostics: which conversation it belongs to (model and
/// first user message), the segments of its cached prefix and the conversation it sends.
pub(crate) struct Turn {
    pub(crate) key: [u8; 32],
    pub(crate) segments: Segments,
    /// The conversation of the request, a handle that costs nothing to hold: it is read on a
    /// miss only, and only at the message the previous call ended on.
    pub(crate) messages: Transcript,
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
    images: bool,
    blocks: u64,
    /// How many messages the call sent and the last of them.
    count: usize,
    last: Option<SharedMessage>,
}

impl LastTurn {
    fn of(turn: &Turn, at: Instant) -> Self {
        Self {
            at,
            segments: turn.segments,
            ttl: turn.ttl,
            images: turn.messages.has_images(),
            blocks: turn.messages.block_count(),
            count: turn.messages.len(),
            last: turn.messages.last().cloned(),
        }
    }

    /// Whether the conversation of `turn` no longer starts with the one this call sent: shorter,
    /// or another message where this call ended. Costs the messages added since.
    fn messages_changed(&self, turn: &Turn) -> bool {
        let Some(last) = &self.last else {
            return false;
        };
        turn.messages.len() < self.count
            || turn
                .messages
                .range(self.count - 1, self.count)
                .first()
                .is_none_or(|now| *now != last)
    }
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
        let previous = last.insert(turn.key, LastTurn::of(turn, now));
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
        let (before, now) = (&previous.segments, &turn.segments);
        let cause = if before.tools != now.tools {
            MissCause::ToolsChanged
        } else if before.system != now.system {
            MissCause::SystemChanged
        } else if before.effort != now.effort {
            MissCause::EffortChanged
        } else if before.tool_choice != now.tool_choice {
            MissCause::ToolChoiceChanged
        } else if previous.images != turn.messages.has_images() {
            MissCause::ImagesChanged
        } else if idle > previous.ttl {
            MissCause::TtlExpired
        } else if turn.messages.block_count().saturating_sub(previous.blocks) > LOOKBACK_BLOCKS {
            MissCause::LookbackExceeded
        } else if usage.cache_creation_input_tokens == 0
            && usage.context_tokens() < MIN_CACHEABLE_TOKENS
        {
            MissCause::BelowMinimum
        } else if previous.messages_changed(turn) {
            MissCause::MessagesChanged
        } else {
            MissCause::Unknown
        };
        miss(cause)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::{ContentBlock, Message, Role};

    /// An entry of the simulated cache: what the call that wrote it sent, and when.
    struct Entry {
        segments: Segments,
        written_at: Instant,
        ttl: Duration,
        messages: Vec<SharedMessage>,
        images: bool,
        blocks: u64,
    }

    /// A provider with a prompt cache, as far as the diagnostics see it: an entry per
    /// conversation that holds what it was written with, for its lifetime. It answers what the
    /// API would for a call at a given time, the check of the thinking blocks included: it reads
    /// only when the segments, the images, the messages up to where the entry ends and the
    /// lookback all agree. It does not use the tracker's reasoning: it holds the whole of what it
    /// was sent.
    #[derive(Default)]
    struct Simulator {
        written: Option<Entry>,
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
        messages: Transcript,
        /// The API cleared tool results of its own accord, which the client does not see in its
        /// messages: the tokens that come before the first one it cleared, which are all the
        /// entry can still serve. `tokens` counts the request as it is after the clearing.
        server_edit: Option<u64>,
    }

    impl Simulator {
        fn serve(&mut self, call: &Call, at: Instant) -> (Usage, usize) {
            let sent = call.messages.messages();
            let live = self.written.as_ref().filter(|entry| {
                entry.segments == call.segments
                    && entry.images == call.messages.has_images()
                    && at.saturating_duration_since(entry.written_at) <= entry.ttl
                    && call.messages.block_count().saturating_sub(entry.blocks) <= LOOKBACK_BLOCKS
                    && sent.starts_with(&entry.messages)
            });
            let cacheable = call.tokens >= MIN_CACHEABLE_TOKENS;
            let (read, written) = match (live.is_some(), cacheable) {
                (true, _) => {
                    let served = self
                        .covered
                        .min(call.tokens)
                        .min(call.server_edit.unwrap_or(u64::MAX));
                    (served, call.tokens - served)
                }
                (false, true) => (0, call.tokens),
                (false, false) => (0, 0),
            };
            if cacheable {
                self.written = Some(Entry {
                    segments: call.segments,
                    written_at: at,
                    ttl: call.ttl,
                    messages: sent,
                    images: call.messages.has_images(),
                    blocks: call.messages.block_count(),
                });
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
            effort: [0; 32],
            tool_choice: [0; 32],
        }
    }

    fn call(tools: u8, system: u8, tokens: u64) -> Call {
        Call {
            segments: segments(tools, system),
            ttl: PREFIX_TTL,
            tokens,
            stale_thinking: 0,
            messages: Transcript::new(),
            server_edit: None,
        }
    }

    /// A call whose only breakpoint is the end of the conversation.
    fn short(tools: u8, system: u8, tokens: u64) -> Call {
        Call {
            ttl: TURN_TTL,
            ..call(tools, system, tokens)
        }
    }

    fn text(role: Role, text: &str) -> SharedMessage {
        SharedMessage::new(&Message {
            role,
            content: vec![ContentBlock::Text { text: text.into() }],
        })
    }

    /// A conversation of `count` messages, each a block of its own.
    fn chat(count: usize) -> Vec<SharedMessage> {
        (0..count)
            .map(|at| {
                let role = if at % 2 == 0 {
                    Role::User
                } else {
                    Role::Assistant
                };
                text(role, &format!("message {at}"))
            })
            .collect()
    }

    /// `call` as it is sent with `messages` as its conversation.
    fn sending(call: Call, messages: Vec<SharedMessage>) -> Call {
        Call {
            messages: messages.into(),
            ..call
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
                    messages: call.messages.clone(),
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

    /// A call that comes after the API cleared tool results on its side: `tokens` is what the
    /// request counts now, `kept` what precedes the first result it cleared.
    fn cleared(tokens: u64, kept: u64) -> Call {
        Call {
            server_edit: Some(kept),
            ..call(1, 1, tokens)
        }
    }

    #[test]
    fn an_edit_of_the_api_is_no_miss_and_no_prefix_mismatch_at_any_turn() {
        let causes = run(&[
            (0, call(1, 1, 100_000)),
            (1, call(1, 1, 104_000)),
            // The API cleared 48k tokens of results past the first 40k: the prefix before them
            // is read, what follows is written again.
            (2, cleared(60_000, 40_000)),
            (3, call(1, 1, 64_000)),
            (4, call(1, 1, 68_000)),
        ]);

        assert_eq!(causes, [Some(MissCause::FirstTurn), None, None, None, None]);
    }

    #[test]
    fn the_turn_after_an_edit_of_the_api_reads_more_than_a_cold_turn_does() {
        let start = Instant::now();
        let at = |minutes: u64| start + Duration::from_secs(minutes * 60);
        let rate = |usage: Usage| CacheTurn::new(&usage, None).hit_rate().unwrap();
        let mut edited = Simulator::default();
        edited.serve(&call(1, 1, 100_000), at(0));
        let edit = rate(edited.serve(&cleared(60_000, 40_000), at(1)).0);
        let after = rate(edited.serve(&call(1, 1, 64_000), at(2)).0);

        let mut cold = Simulator::default();
        cold.serve(&short(1, 1, 100_000), at(0));
        let expired = rate(cold.serve(&short(1, 1, 104_000), at(30)).0);

        assert!(edit > 0.6, "{edit}: the prefix before the edit is read");
        assert!(after > 0.9, "{after}");
        assert_eq!(expired, 0.0);
        assert!(after > expired);
    }

    #[test]
    fn an_edit_of_the_api_that_keeps_nothing_reads_nothing_and_is_not_blamed_on_the_client() {
        // The clearing began at the first message: nothing of the entry is left, which the
        // diagnosis cannot tell from an eviction. It is `unknown`, never a cause of the client's.
        let causes = run(&[(0, call(1, 1, 50_000)), (1, cleared(30_000, 0))]);

        assert_eq!(causes[1], Some(MissCause::Unknown));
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
            messages: Transcript::new(),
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
            messages: Transcript::new(),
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
            messages: Transcript::new(),
            ttl: PREFIX_TTL,
        };

        tracker.observe(&turn(1), &usage, 0, now);
        let miss = tracker.observe(&turn(9), &usage, 0, now);

        assert_eq!(miss.map(|miss| miss.cause), Some(MissCause::FirstTurn));
    }

    /// A conversation that grows by two messages a call, the first `n` of `chat(10)`.
    fn growing(n: usize) -> Call {
        sending(call(1, 1, 5_000 + 400 * n as u64), chat(n))
    }

    #[test]
    fn a_conversation_that_only_grows_is_not_a_miss() {
        let causes = run(&[(0, growing(2)), (1, growing(4)), (2, growing(6))]);
        assert_eq!(causes, [Some(MissCause::FirstTurn), None, None]);
    }

    #[test]
    fn another_effort_or_tool_choice_is_a_miss_of_its_own() {
        let with = |effort, tool_choice, n| {
            let mut next = growing(n);
            next.segments.effort = [effort; 32];
            next.segments.tool_choice = [tool_choice; 32];
            next
        };
        let causes = run(&[
            (0, with(0, 0, 2)),
            (1, with(5, 0, 4)),
            (2, with(5, 7, 6)),
            (3, with(5, 7, 8)),
        ]);
        assert_eq!(causes[1], Some(MissCause::EffortChanged));
        assert_eq!(causes[2], Some(MissCause::ToolChoiceChanged));
        assert_eq!(causes[3], None);
        // Both at once: the effort comes first.
        let causes = run(&[(0, with(0, 0, 2)), (1, with(5, 7, 4))]);
        assert_eq!(causes[1], Some(MissCause::EffortChanged));
    }

    #[test]
    fn an_image_that_enters_or_leaves_the_conversation_is_a_miss_of_the_images() {
        let image = SharedMessage::new(&Message {
            role: Role::User,
            content: vec![ContentBlock::Image {
                source: crate::ImageSource::base64("image/png", b"AA"),
            }],
        });
        let mut with_image = chat(3);
        with_image.push(image);
        let mut later = with_image.clone();
        later.push(text(Role::Assistant, "seen"));
        let causes = run(&[
            (0, sending(call(1, 1, 5_000), chat(3))),
            (1, sending(call(1, 1, 5_400), with_image)),
            (2, sending(call(1, 1, 5_800), later)),
            // A rewrite that drops it.
            (3, sending(call(1, 1, 6_000), chat(2))),
        ]);
        assert_eq!(causes[1], Some(MissCause::ImagesChanged));
        assert_eq!(causes[2], None, "an image that stays changes nothing");
        assert_eq!(causes[3], Some(MissCause::ImagesChanged));
    }

    #[test]
    fn more_than_twenty_blocks_since_the_previous_call_is_a_lookback_miss() {
        let causes = run(&[
            (0, sending(call(1, 1, 5_000), chat(2))),
            (1, sending(call(1, 1, 9_000), chat(22))),
        ]);
        assert_eq!(causes[1], None, "twenty blocks are within the lookback");
        let causes = run(&[
            (0, sending(call(1, 1, 5_000), chat(2))),
            (1, sending(call(1, 1, 9_000), chat(23))),
        ]);
        assert_eq!(causes[1], Some(MissCause::LookbackExceeded));
    }

    #[test]
    fn a_message_that_is_no_longer_where_the_previous_call_ended_is_a_miss_of_the_messages() {
        let mut edited = chat(6);
        edited[3] = text(Role::Assistant, "an answer that was rewritten");
        let causes = run(&[
            (0, sending(call(1, 1, 5_000), chat(4))),
            (1, sending(call(1, 1, 5_400), edited)),
        ]);
        assert_eq!(causes[1], Some(MissCause::MessagesChanged));
        // A shorter conversation too.
        let causes = run(&[
            (0, sending(call(1, 1, 5_000), chat(6))),
            (1, sending(call(1, 1, 5_400), chat(3))),
        ]);
        assert_eq!(causes[1], Some(MissCause::MessagesChanged));
    }

    #[test]
    fn the_causes_come_in_the_order_the_api_checks_them() {
        let mut every = sending(call(2, 2, 9_000), chat(40));
        every.segments.effort = [1; 32];
        every.segments.tool_choice = [1; 32];
        let causes = run(&[(0, sending(call(1, 1, 5_000), chat(2))), (120, every)]);
        assert_eq!(causes[1], Some(MissCause::ToolsChanged));
        let mut late = sending(call(1, 1, 9_000), chat(40));
        late.segments.system = [2; 32];
        let causes = run(&[(0, sending(call(1, 1, 5_000), chat(2))), (120, late)]);
        assert_eq!(causes[1], Some(MissCause::SystemChanged));
        // Expired, and a lookback too: the expiry is told first.
        let causes = run(&[
            (0, sending(call(1, 1, 5_000), chat(2))),
            (120, sending(call(1, 1, 9_000), chat(40))),
        ]);
        assert_eq!(causes[1], Some(MissCause::TtlExpired));
        // Below the minimum, and a message changed: the minimum is told first.
        let mut changed = chat(4);
        changed[1] = text(Role::Assistant, "other");
        let causes = run(&[
            (0, sending(call(1, 1, 300), chat(2))),
            (1, sending(call(1, 1, 400), changed)),
        ]);
        assert_eq!(causes[1], Some(MissCause::BelowMinimum));
    }

    #[test]
    fn a_cause_is_written_as_text_with_the_decision_of_an_own_edit() {
        for (cause, text) in [
            (MissCause::FirstTurn, "first_turn"),
            (MissCause::EffortChanged, "effort_changed"),
            (MissCause::ToolChoiceChanged, "tool_choice_changed"),
            (MissCause::ImagesChanged, "images_changed"),
            (MissCause::MessagesChanged, "messages_changed"),
            (MissCause::LookbackExceeded, "lookback_exceeded"),
            (MissCause::ModelMismatch, "model_mismatch"),
            (MissCause::TurnBoundary, "turn_boundary"),
            (MissCause::OwnEdit(None), "own_edit"),
            (MissCause::OwnEdit(Some(12)), "own_edit(12)"),
        ] {
            assert_eq!(cause.to_string(), text);
            assert_eq!(text.parse::<MissCause>(), Ok(cause));
            assert_eq!(serde_json::to_value(cause).unwrap(), text);
            assert_eq!(
                serde_json::from_value::<MissCause>(text.into()).unwrap(),
                cause
            );
        }
        assert_eq!(MissCause::OwnEdit(Some(12)).name(), "own_edit");
        assert!("own_edit(x)".parse::<MissCause>().is_err());
        assert!("nonsense".parse::<MissCause>().is_err());
        assert!(MissCause::OwnEdit(Some(1)) < MissCause::OwnEdit(Some(2)));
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

    #[test]
    fn the_lifetime_of_an_entry_is_the_one_of_the_provider_that_wrote_it() {
        let short = CacheTurn::new(
            &Usage {
                cache_creation_input_tokens: 100,
                ..Usage::default()
            },
            None,
        );
        let long = CacheTurn {
            written_1h: 100,
            ..short
        };
        for (model, short_ttl, long_ttl) in [
            ("claude-sonnet-4-5", 300, 3600),
            ("gpt-5.6-terra", 1800, 43_200),
        ] {
            assert_eq!(short.ttl_secs_on(model), Some(short_ttl), "{model}");
            assert_eq!(long.ttl_secs_on(model), Some(long_ttl), "{model}");
        }
        assert_eq!(short.ttl_secs_on("gemini-2.5-pro"), None);
        assert_eq!(short.ttl_secs_on("ollama/qwen3"), None);
    }

    #[test]
    fn a_call_that_only_read_keeps_the_entry_for_the_short_lifetime() {
        let read = CacheTurn::new(
            &Usage {
                cache_read_input_tokens: 900,
                ..Usage::default()
            },
            None,
        );
        assert_eq!(read.ttl_secs_on("gpt-6.2-sol"), None);
        assert_eq!(read.lives_secs_on("gpt-6.2-sol"), Some(1800));
        assert_eq!(read.lives_secs_on("claude-haiku-4-5"), Some(300));
        assert_eq!(read.lives_secs_on("gemini-2.5-pro"), None);
        let nothing = CacheTurn::new(&Usage::default(), None);
        assert_eq!(nothing.lives_secs_on("gpt-6.2-sol"), None);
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
