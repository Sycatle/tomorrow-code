//! What the prompt cache did on each call of a session, and how its context divides (ADR 0018).
//!
//! The [`CacheLedger`] follows the calls of one session: it turns the usage of a call and what the
//! provider and the session know of it (a diagnosed miss, a move to another account, an edit of
//! the conversation) into a [`CacheTurn`], and sums them for `/context`. A [`ContextReport`] is the
//! answer to `Command::Context`: the parts of the request, the window, and the ledger.

use std::collections::BTreeMap;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tmrw_context::{Autocompact, BYTES_PER_TOKEN, Decision};
use tmrw_provider::{
    CacheMiss, CacheMode, CacheTurn, Capabilities, ContentBlock, MissCause, Usage,
};
use tokio::time::Instant;

use crate::Event;
use crate::agent::{Closed, Session};
use crate::clock::CacheClock;
use crate::context::json_len;
use crate::history::IMAGE_BYTES;
use crate::outputs::BoundedOutputs;

/// How a request divides, in tokens estimated from the bytes (what the provider counts is the
/// `measured` total of the report).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextParts {
    /// The system prompt.
    pub system: u64,
    /// The project context (`CLAUDE.md`, `AGENTS.md`), the frozen first block of the conversation.
    pub instructions: u64,
    /// The specs of the tools.
    pub tools: u64,
    /// The prompts, the answers of the model and the calls of the tools.
    pub history: u64,
    /// The results of the tools, as the model sees them: bounded or masked ones count as sent.
    pub tool_outputs: u64,
}

impl ContextParts {
    pub fn total(&self) -> u64 {
        self.system + self.instructions + self.tools + self.history + self.tool_outputs
    }
}

/// The cache over a whole session.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CacheSummary {
    /// Calls to the model.
    pub turns: u64,
    /// Calls that read nothing from a cache the model has.
    pub misses: Vec<(MissCause, u64)>,
    pub read: u64,
    pub written: u64,
    pub input: u64,
    pub last: Option<CacheTurn>,
    /// What the cache saved against the same calls without one, in USD; `None` for a model
    /// without a known price.
    pub saved_usd: Option<f64>,
    /// The input tokens the cache would have served had the short calls added more to the
    /// conversation: the provider caches a call only from a minimum of tokens added (Gemini 4:
    /// 2 050, the final window it processes again) and processes the last ones of a shorter call
    /// again at the full price. The size under which a request is not cached at all (Gemini:
    /// 4 096 or 2 048 tokens) is the `BelowMinimum` miss, not this.
    #[serde(default)]
    pub reprocessed: u64,
    /// The relays prepared for nothing: the person came back before the entry expired.
    #[serde(default)]
    pub relays_lost: RelaysLost,
}

/// The relay summaries that were thrown away, and what they cost to write, in tokens read and
/// written.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelaysLost {
    pub count: u64,
    pub tokens: u64,
}

impl CacheSummary {
    /// The share of the input tokens of the session that came from the cache.
    pub fn hit_rate(&self) -> Option<f64> {
        let total = self.read + self.written + self.input;
        (total > 0).then(|| self.read as f64 / total as f64)
    }
}

/// The answer to `Command::Context`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ContextReport {
    /// The window of the model, in tokens.
    pub window: u64,
    /// What the last call counted of its request, once there was one.
    pub measured: Option<u64>,
    pub parts: ContextParts,
    pub cache: CacheSummary,
    /// The tool results shown cut to their budget.
    pub bounded: BoundedOutputs,
    /// Where the quality zone of the model starts, in tokens: past it the cost model shrinks the
    /// context and the tool results.
    pub quality: u64,
    /// Whether the cost model rewrites the context by itself.
    pub autocompact: Autocompact,
    /// The last decisions of the cost model, the oldest first.
    pub decisions: Vec<Decision>,
    /// What each plugin puts in the request, the largest first.
    #[serde(default)]
    pub plugins: Vec<PluginTokens>,
}

/// The tokens a plugin adds to the request: its tool specs, its skill calls and their results.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginTokens {
    pub plugin: String,
    pub tokens: u64,
}

/// The plugin a tool belongs to: `mcp__plugin_<plugin>_<server>__<tool>` for an MCP tool of a
/// plugin, `<plugin>:<skill>` for a skill the `Skill` tool loads.
fn plugin_of_tool(name: &str, input: Option<&serde_json::Value>) -> Option<String> {
    if let Some(rest) = name.strip_prefix("mcp__plugin_") {
        return rest.split('_').next().map(str::to_owned);
    }
    if name != "Skill" {
        return None;
    }
    let skill = input?.get("skill")?.as_str()?;
    skill.split_once(':').map(|(plugin, _)| plugin.to_owned())
}

/// The calls of a session, seen from the cache.
pub(crate) struct CacheLedger {
    model: String,
    /// The model has a prompt cache: a call that read nothing is a miss.
    cached: bool,
    /// What explains the miss of the call that is running, until it ends: the provider's
    /// diagnosis, a move to another account, an edit of the conversation since the last call.
    diagnosed: Option<CacheMiss>,
    switched: bool,
    /// The session rewrote its conversation since the last call, by the decision of that number
    /// when the journal kept it.
    edited: Option<Option<u64>>,
    /// When the entry goes cold, by the lifetimes of the provider (`CacheTurn::lives_secs_on`),
    /// and how long the person is away.
    clock: CacheClock,
    /// When the provider began to answer the call that is running: its entry dates from then.
    served_at: Option<Instant>,
    /// Relays prepared and thrown away because the person came back before the expiry.
    relays_lost: RelaysLost,
    turns: u64,
    misses: BTreeMap<MissCause, u64>,
    total: Usage,
    last: Option<CacheTurn>,
    /// What a call must add for the provider to cache the addition (`min_cached_turn`).
    step: u64,
    /// What a request must hold for the provider to cache it at all (`min_cacheable`), 0 when
    /// the provider has no such floor or tells it itself.
    floor: u64,
    /// The tokens the short calls had processed again.
    reprocessed: u64,
}

impl CacheLedger {
    pub(crate) fn new(model: &str, capabilities: &Capabilities) -> Self {
        Self {
            model: model.to_owned(),
            cached: capabilities.cache != CacheMode::None,
            diagnosed: None,
            switched: false,
            edited: None,
            clock: CacheClock::new(false),
            served_at: None,
            relays_lost: RelaysLost::default(),
            turns: 0,
            misses: BTreeMap::new(),
            total: Usage::default(),
            last: None,
            step: capabilities.min_cached_turn,
            floor: capabilities.min_cacheable,
            reprocessed: 0,
        }
    }

    /// The ledger of a session that goes on after a stop: the `turns` its journal holds are
    /// counted, and the first call of this run is not the first of the conversation.
    pub(crate) fn resumed(
        model: &str,
        capabilities: &Capabilities,
        turns: &[CacheTurn],
        has_history: bool,
    ) -> Self {
        let mut ledger = Self::new(model, capabilities);
        ledger.clock = CacheClock::new(has_history || !turns.is_empty());
        for turn in turns {
            // The journal does not hold what the short calls cost: it is worked out again.
            ledger.record(turn.short_by(ledger.last.as_ref(), ledger.step));
            ledger.total = ledger.total
                + Usage {
                    input_tokens: turn.input,
                    cache_read_input_tokens: turn.read,
                    cache_creation_input_tokens: turn.written,
                    cache_creation_1h_input_tokens: turn.written_1h,
                    ..Usage::default()
                };
        }
        ledger
    }

    /// Counts `turn`, but for what it adds to `total`.
    fn record(&mut self, turn: CacheTurn) {
        self.turns += 1;
        self.reprocessed += turn.reprocessed;
        if let Some(cause) = turn.miss {
            *self.misses.entry(cause).or_default() += 1;
        }
        self.last = Some(turn);
    }

    /// The provider says why the call that is running missed.
    pub(crate) fn diagnosed(&mut self, miss: CacheMiss) {
        self.diagnosed = Some(miss);
    }

    /// The call that is running was served by another account, which has no cache of this
    /// conversation.
    pub(crate) fn switched(&mut self) {
        self.switched = true;
    }

    /// The session rewrote its conversation, on the decision `decision` of the journal: the next
    /// call sends another prefix.
    pub(crate) fn edited(&mut self, decision: Option<u64>) {
        self.edited = Some(decision);
    }

    /// Whether the cache entry of the conversation is gone, for a cache that lives `ttl`: the
    /// last call is older than that, or this run has made none and the conversation has a past.
    pub(crate) fn cold(&self, ttl: Duration) -> bool {
        self.clock.cold(ttl)
    }

    /// What the conversation weighed at the last call: the tokens the provider read.
    pub(crate) fn context_tokens(&self) -> u64 {
        self.last
            .map_or(0, |turn| turn.read + turn.written + turn.input)
    }

    /// Whether the last call wrote its end for the long lifetime.
    pub(crate) fn long_ttl(&self) -> bool {
        self.last.is_some_and(|turn| turn.written_1h > 0)
    }

    pub(crate) fn clock(&self) -> &CacheClock {
        &self.clock
    }

    /// A turn ended: the wait for the next prompt starts.
    pub(crate) fn turn_ended(&mut self) {
        self.clock.turn_ended();
    }

    /// A prompt ended the wait: its gap joins what the clock knows of the person.
    pub(crate) fn prompted(&mut self) {
        self.clock.prompted();
    }

    /// The conversation was rewritten from its start: the entry no longer holds its prefix.
    pub(crate) fn cooled(&mut self) {
        self.clock.cooled();
    }

    /// The provider began to answer the call that is running, at `now`: it has read the request,
    /// and the entry it wrote lives from then.
    pub(crate) fn began(&mut self, now: Instant) {
        self.served_at.get_or_insert(now);
    }

    /// Closes a ping that ran with `usage`: the entry it read lives on, and what it read counts
    /// in the totals of the session, but it is not a turn of the conversation, which the
    /// journal would replay at a resume.
    pub(crate) fn pinged(&mut self, usage: &Usage) {
        let now = self.served_at.take().unwrap_or_else(Instant::now);
        if usage.context_tokens() == 0 {
            return;
        }
        let lives = CacheTurn::new(usage, None)
            .lives_secs_on(&self.model)
            .map(Duration::from_secs);
        self.clock.touched(now, lives);
        self.total = self.total + cache_part(usage);
    }

    /// A relay was prepared at the cost of `tokens` and the person came back before the entry
    /// expired: the summary is thrown away.
    pub(crate) fn relay_lost(&mut self, tokens: u64) {
        self.relays_lost.count += 1;
        self.relays_lost.tokens += tokens;
    }

    /// Closes the call that ran with `usage`. `None` when the provider counted nothing.
    pub(crate) fn finish(&mut self, usage: &Usage) -> Option<CacheTurn> {
        let diagnosed = self.diagnosed.take();
        let switched = std::mem::take(&mut self.switched);
        let edited = self.edited.take();
        let now = self.served_at.take().unwrap_or_else(Instant::now);
        if usage.context_tokens() == 0 {
            return None;
        }
        let expired = self.clock.expired_at(now);
        let idle_secs = self.clock.idle_secs_at(now);
        // A provider that says nothing still tells a call that read nothing, and a request
        // under the floor of its cache could not have been cached at all.
        let silent = self.cached && usage.cache_read_input_tokens == 0;
        let below = usage.context_tokens() < self.floor;
        let miss = diagnosed.or_else(|| {
            silent.then_some(CacheMiss {
                cause: match (below, self.turns) {
                    (true, _) => MissCause::BelowMinimum,
                    (false, 0) => MissCause::FirstTurn,
                    (false, _) => MissCause::Unknown,
                },
                idle_secs: None,
            })
        });
        let miss = miss.map(|miss| {
            let cause = match miss.cause {
                MissCause::PrefixMismatch | MissCause::BelowMinimum => miss.cause,
                _ if switched => MissCause::AccountSwitched,
                // A provider that says nothing: the lifetime of the entry its last call left
                // explains a call that came after it.
                MissCause::FirstTurn | MissCause::Unknown if expired => MissCause::TtlExpired,
                MissCause::FirstTurn | MissCause::Unknown | MissCause::MessagesChanged
                    if edited.is_some() =>
                {
                    MissCause::OwnEdit(edited.flatten())
                }
                // The provider of this run has not seen the conversation: its cache may well be
                // warm from the run before.
                MissCause::FirstTurn if self.turns > 0 => MissCause::Unknown,
                cause => cause,
            };
            CacheMiss {
                cause,
                idle_secs: miss
                    .idle_secs
                    .or(idle_secs.filter(|_| cause == MissCause::TtlExpired)),
            }
        });
        let turn = CacheTurn::new(usage, miss).short_by(self.last.as_ref(), self.step);
        let lives = turn.lives_secs_on(&self.model).map(Duration::from_secs);
        self.clock.touched(now, lives);
        self.record(turn);
        self.total = self.total + cache_part(usage);
        Some(turn)
    }

    pub(crate) fn summary(&self) -> CacheSummary {
        CacheSummary {
            turns: self.turns,
            misses: self.misses.iter().map(|(cause, n)| (*cause, *n)).collect(),
            read: self.total.cache_read_input_tokens,
            written: self.total.cache_creation_input_tokens,
            input: self.total.input_tokens,
            last: self.last,
            saved_usd: self.total.cache_saving_usd(&self.model),
            reprocessed: self.reprocessed,
            relays_lost: self.relays_lost,
        }
    }

    fn measured(&self) -> Option<u64> {
        self.last.map(|turn| turn.context_tokens())
    }
}

/// The input side of `usage`, which is what the cache acts on.
fn cache_part(usage: &Usage) -> Usage {
    Usage {
        output_tokens: 0,
        web_search_requests: 0,
        compaction_input_tokens: 0,
        compaction_output_tokens: 0,
        ..*usage
    }
}

impl Session {
    /// Records the call that just ended: the journal has its cache turn, and so has the host.
    pub(crate) async fn cache_call(&mut self, usage: &Usage) -> Result<(), Closed> {
        if let Some(journal) = &self.journal {
            let report = self.context_report();
            journal
                .turn_usage(&self.id, &self.model, usage, &report.parts)
                .await;
            journal.plugin_usage(&self.id, &report.plugins).await;
        }
        let Some(turn) = self.cache.finish(usage) else {
            return Ok(());
        };
        if let Some(journal) = &self.journal {
            journal.cache_turn(&self.id, &turn).await;
        }
        self.emit(Event::CacheTurn {
            session_id: self.id.clone(),
            turn,
        })
        .await
    }

    /// How the request the next call would send divides, and what the cache did so far. Walks the
    /// conversation once: it answers a command, it is not part of a turn.
    pub(crate) fn context_report(&self) -> ContextReport {
        let mut parts = ContextParts {
            system: self.system.len() as u64,
            tools: json_len(&self.specs),
            ..ContextParts::default()
        };
        let mut plugins = BTreeMap::<String, u64>::new();
        let mut owner = BTreeMap::<String, String>::new();
        for spec in self.specs.iter() {
            if let Some(plugin) = plugin_of_tool(&spec.name, None) {
                *plugins.entry(plugin).or_default() += json_len(std::slice::from_ref(spec));
            }
        }
        for (at, message) in self.history.request().iter().enumerate() {
            for (position, block) in message.message().content.iter().enumerate() {
                let own = match block {
                    ContentBlock::ToolUse { id, name, input } => plugin_of_tool(name, Some(input))
                        .inspect(|plugin| {
                            owner.insert(id.clone(), plugin.clone());
                        }),
                    ContentBlock::ToolResult { tool_use_id, .. } => {
                        owner.get(tool_use_id.as_str()).cloned()
                    }
                    _ => None,
                };
                if let Some(plugin) = own {
                    let bytes = match block {
                        ContentBlock::ToolResult { content, .. } => content.text().len() as u64,
                        block => serde_json::to_string(block).map_or(0, |json| json.len() as u64),
                    };
                    *plugins.entry(plugin).or_default() += bytes;
                }
                let head = self.frozen_head && at == 0 && position == 0;
                match block {
                    ContentBlock::ToolResult { content, .. } => {
                        parts.tool_outputs += content.text().len() as u64;
                    }
                    ContentBlock::Text { text, .. } if head => {
                        parts.instructions += text.len() as u64
                    }
                    ContentBlock::Image { .. } => parts.history += IMAGE_BYTES,
                    block => {
                        parts.history +=
                            serde_json::to_string(block).map_or(0, |json| json.len() as u64);
                    }
                }
            }
        }
        // Bytes are what was counted: the estimate of a token is the one the budget uses.
        for part in [
            &mut parts.system,
            &mut parts.instructions,
            &mut parts.tools,
            &mut parts.history,
            &mut parts.tool_outputs,
        ] {
            *part /= BYTES_PER_TOKEN;
        }
        let mut plugins: Vec<PluginTokens> = plugins
            .into_iter()
            .map(|(plugin, bytes)| PluginTokens {
                plugin,
                tokens: bytes / BYTES_PER_TOKEN,
            })
            .collect();
        plugins.sort_by(|a, b| {
            b.tokens
                .cmp(&a.tokens)
                .then_with(|| a.plugin.cmp(&b.plugin))
        });
        ContextReport {
            window: self.budget.window_tokens(),
            measured: self.cache.measured(),
            parts,
            cache: self.cache.summary(),
            bounded: self.outputs.summary(),
            quality: self.budget.window().quality(),
            autocompact: self.budget.autocompact(),
            decisions: self.budget.recent(),
            plugins,
        }
    }

    pub(crate) fn context_event(&self) -> Event {
        Event::Context {
            session_id: self.id.clone(),
            report: self.context_report(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ledger(cache: CacheMode) -> CacheLedger {
        CacheLedger::new(
            "claude-sonnet-4-5",
            &Capabilities {
                cache,
                ..Capabilities::default()
            },
        )
    }

    fn usage(input: u64, read: u64, written: u64) -> Usage {
        Usage {
            input_tokens: input,
            cache_read_input_tokens: read,
            cache_creation_input_tokens: written,
            ..Usage::default()
        }
    }

    fn miss(cause: MissCause) -> CacheMiss {
        CacheMiss {
            cause,
            idle_secs: None,
        }
    }

    #[tokio::test(start_paused = true)]
    async fn the_entry_dates_from_the_start_of_the_answer_and_a_ping_is_no_turn() {
        let mut ledger = ledger(CacheMode::Breakpoints);
        let start = Instant::now();
        ledger.began(start);
        tokio::time::advance(Duration::from_secs(40)).await;
        ledger.finish(&usage(10, 0, 900)).unwrap();
        assert_eq!(
            ledger.clock().expires(),
            Some(start + Duration::from_secs(300)),
            "five minutes from the read of the request, not from the end of the answer"
        );

        tokio::time::advance(Duration::from_secs(200)).await;
        let pinged = Instant::now();
        ledger.began(pinged);
        ledger.pinged(&usage(10, 900, 0));
        assert_eq!(
            ledger.clock().expires(),
            Some(pinged + Duration::from_secs(300))
        );
        let summary = ledger.summary();
        assert_eq!(summary.turns, 1, "the ping is not a turn");
        assert_eq!(summary.read, 900, "what it read is counted");
    }

    #[test]
    fn a_silent_provider_still_tells_the_calls_that_read_nothing() {
        let mut ledger = ledger(CacheMode::Keyed);

        let first = ledger.finish(&usage(10, 0, 0)).unwrap();
        let hit = ledger.finish(&usage(10, 900, 0)).unwrap();
        let cold = ledger.finish(&usage(10, 0, 900)).unwrap();

        assert_eq!(first.miss, Some(MissCause::FirstTurn));
        assert_eq!(hit.miss, None);
        assert_eq!(cold.miss, Some(MissCause::Unknown));
    }

    #[test]
    fn a_silent_provider_call_after_the_entry_lifetime_is_a_ttl_expiry() {
        let ago = |secs| Instant::now().checked_sub(Duration::from_secs(secs));
        // OpenAI keeps an entry 30 min, 12 h when asked; Anthropic 5 min, 1 h.
        for (model, alive, over) in [
            ("gpt-5.6-terra", 1_700, 1_900),
            ("claude-haiku-4-5", 200, 400),
        ] {
            let capabilities = Capabilities {
                cache: CacheMode::Keyed,
                ..Capabilities::default()
            };
            let mut ledger = CacheLedger::new(model, &capabilities);
            ledger.finish(&usage(10, 0, 900));
            assert!(
                ledger.clock().expires().is_some(),
                "{model}: the write sets a term"
            );
            ledger.finish(&usage(10, 900, 0));

            // The entry is still alive: the miss stays what the ledger cannot explain.
            ledger.clock.aged(
                ago(alive),
                Instant::now().checked_add(Duration::from_secs(60)),
            );
            let early = ledger.finish(&usage(10, 0, 900)).unwrap();
            assert_eq!(early.miss, Some(MissCause::Unknown), "{model}");

            ledger.clock.aged(ago(over), ago(1));
            let late = ledger.finish(&usage(10, 0, 900)).unwrap();
            assert_eq!(late.miss, Some(MissCause::TtlExpired), "{model}");
            assert_eq!(late.idle_secs, Some(over), "{model}");
        }
    }

    #[test]
    fn an_entry_written_for_12_hours_outlives_the_short_lifetime() {
        let mut ledger = CacheLedger::new(
            "gpt-6.2-sol",
            &Capabilities {
                cache: CacheMode::Keyed,
                ..Capabilities::default()
            },
        );
        ledger.finish(&Usage {
            cache_creation_input_tokens: 900,
            cache_creation_1h_input_tokens: 900,
            ..usage(10, 0, 900)
        });
        let long = ledger.clock().expires().unwrap();
        // A read grants at least the short lifetime, never less than what the entry had.
        ledger.finish(&usage(10, 900, 0));

        assert_eq!(ledger.clock().expires(), Some(long));
        assert!(long > Instant::now() + Duration::from_secs(12 * 3600 - 60));
    }

    #[test]
    fn a_resumed_ledger_counts_the_journal_and_its_first_call_is_not_a_first_turn() {
        let capabilities = Capabilities {
            cache: CacheMode::Breakpoints,
            ..Capabilities::default()
        };
        let before = [
            CacheTurn::new(&usage(10, 0, 900), Some(miss(MissCause::FirstTurn))),
            CacheTurn::new(&usage(10, 900, 40), None),
        ];
        let mut ledger = CacheLedger::resumed("claude-sonnet-4-5", &capabilities, &before, true);

        let summary = ledger.summary();
        assert_eq!(summary.turns, 2);
        assert_eq!(summary.misses, [(MissCause::FirstTurn, 1)]);
        assert_eq!(
            (summary.read, summary.written, summary.input),
            (900, 940, 20)
        );
        assert_eq!(summary.last, Some(before[1]));

        // What the provider of this run says, having seen nothing of the conversation.
        ledger.diagnosed(miss(MissCause::FirstTurn));
        let again = ledger.finish(&usage(10, 0, 900)).unwrap();
        assert_eq!(again.miss, Some(MissCause::Unknown));
        assert_eq!(ledger.summary().turns, 3);
    }

    #[test]
    fn the_calls_too_short_to_be_cached_are_summed_and_worked_out_again_on_resume() {
        let capabilities = Capabilities {
            cache: CacheMode::Automatic,
            min_cached_turn: 2_050,
            ..Capabilities::default()
        };
        let mut ledger = CacheLedger::new("gemini-4-pro", &capabilities);
        let calls = [
            usage(5_100, 0, 0),
            usage(300, 5_000, 0),
            usage(3_000, 5_300, 0),
            usage(100, 8_300, 0),
        ];
        let turns: Vec<_> = calls
            .iter()
            .map(|call| ledger.finish(call).unwrap())
            .collect();

        // 200 added: the last 2 050 tokens are processed again, 2 050 - 200 of them held.
        assert_eq!(turns[1].reprocessed, 1_850);
        assert_eq!(turns[2].reprocessed, 0, "3 000 added are cached whole");
        assert_eq!(turns[3].reprocessed, 1_950);
        assert_eq!(ledger.summary().reprocessed, 3_800);

        // The journal keeps no such figure: the ledger of a resume finds it again.
        let journaled: Vec<_> = turns
            .iter()
            .map(|turn| CacheTurn {
                reprocessed: 0,
                ..*turn
            })
            .collect();
        let resumed = CacheLedger::resumed("gemini-4-pro", &capabilities, &journaled, true);
        assert_eq!(resumed.summary().reprocessed, 3_800);

        // A provider with no minimum never has any.
        let mut plain = CacheLedger::new("gemini-4-pro", &Capabilities::default());
        plain.finish(&calls[0]);
        assert_eq!(plain.finish(&calls[1]).unwrap().reprocessed, 0);
    }

    #[test]
    fn a_request_under_the_floor_of_the_cache_is_a_miss_of_that_cause() {
        let capabilities = Capabilities {
            cache: CacheMode::Automatic,
            min_cacheable: 4_096,
            ..Capabilities::default()
        };
        let mut ledger = CacheLedger::new("gemini-4-pro", &capabilities);

        let small = ledger.finish(&usage(3_000, 0, 0)).unwrap();
        ledger.switched();
        let still = ledger.finish(&usage(4_000, 0, 0)).unwrap();
        let first_above = ledger.finish(&usage(5_000, 0, 0)).unwrap();
        let hit = ledger.finish(&usage(300, 4_900, 0)).unwrap();
        let after = ledger.finish(&usage(300, 0, 0)).unwrap();

        assert_eq!(small.miss, Some(MissCause::BelowMinimum));
        assert_eq!(still.miss, Some(MissCause::BelowMinimum));
        assert_eq!(first_above.miss, Some(MissCause::Unknown));
        assert_eq!(hit.miss, None);
        assert_eq!(
            after.miss,
            Some(MissCause::BelowMinimum),
            "a call that reads nothing and is small is below the floor"
        );
        assert_eq!(
            ledger.summary().misses,
            [(MissCause::BelowMinimum, 3), (MissCause::Unknown, 1)]
        );
    }

    #[test]
    fn a_model_without_a_cache_has_no_miss() {
        let mut ledger = ledger(CacheMode::None);

        assert_eq!(ledger.finish(&usage(900, 0, 0)).unwrap().miss, None);
        assert_eq!(ledger.finish(&usage(900, 0, 0)).unwrap().miss, None);
    }

    #[test]
    fn a_call_the_provider_did_not_count_is_not_a_turn() {
        let mut ledger = ledger(CacheMode::Breakpoints);

        assert_eq!(ledger.finish(&Usage::default()), None);
        assert_eq!(ledger.summary().turns, 0);
    }

    #[test]
    fn the_provider_diagnosis_is_kept_and_the_session_knowledge_refines_it() {
        let mut ledger = ledger(CacheMode::Breakpoints);
        ledger.finish(&usage(10, 0, 900));

        ledger.diagnosed(miss(MissCause::TtlExpired));
        let expired = ledger.finish(&usage(10, 0, 900)).unwrap();
        ledger.diagnosed(miss(MissCause::Unknown));
        ledger.edited(Some(12));
        let edited = ledger.finish(&usage(10, 0, 900)).unwrap();
        ledger.diagnosed(miss(MissCause::FirstTurn));
        ledger.switched();
        let switched = ledger.finish(&usage(10, 0, 900)).unwrap();
        ledger.diagnosed(miss(MissCause::PrefixMismatch));
        ledger.switched();
        let mismatch = ledger.finish(&usage(10, 800, 100)).unwrap();
        ledger.diagnosed(miss(MissCause::TtlExpired));
        ledger.edited(None);
        let late = ledger.finish(&usage(10, 0, 900)).unwrap();
        ledger.diagnosed(miss(MissCause::MessagesChanged));
        ledger.edited(None);
        let changed = ledger.finish(&usage(10, 0, 900)).unwrap();

        assert_eq!(expired.miss, Some(MissCause::TtlExpired));
        assert_eq!(edited.miss, Some(MissCause::OwnEdit(Some(12))));
        assert_eq!(changed.miss, Some(MissCause::OwnEdit(None)));
        assert_eq!(switched.miss, Some(MissCause::AccountSwitched));
        assert_eq!(mismatch.miss, Some(MissCause::PrefixMismatch));
        assert_eq!(
            late.miss,
            Some(MissCause::TtlExpired),
            "an edit does not explain a late call"
        );
    }

    #[test]
    fn a_cache_is_cold_once_its_ttl_is_over_or_before_the_first_call_of_a_resume() {
        let capabilities = Capabilities {
            cache: CacheMode::Breakpoints,
            ..Capabilities::default()
        };
        let ttl = Duration::from_secs(300);
        let mut fresh = ledger(CacheMode::Breakpoints);
        let mut resumed = CacheLedger::resumed("claude-sonnet-4-5", &capabilities, &[], true);

        assert!(!fresh.cold(ttl), "nothing was ever cached");
        assert!(resumed.cold(ttl), "the entry of the run before is gone");
        for ledger in [&mut fresh, &mut resumed] {
            ledger.finish(&usage(10, 0, 900));
            assert!(!ledger.cold(ttl));
            assert!(ledger.cold(Duration::ZERO));
        }
    }

    #[test]
    fn an_edit_explains_the_next_call_only() {
        let mut ledger = ledger(CacheMode::Breakpoints);
        ledger.finish(&usage(10, 0, 900));
        ledger.edited(None);
        ledger.diagnosed(miss(MissCause::Unknown));
        ledger.finish(&usage(10, 0, 900));

        ledger.diagnosed(miss(MissCause::Unknown));
        let next = ledger.finish(&usage(10, 0, 900)).unwrap();

        assert_eq!(next.miss, Some(MissCause::Unknown));
    }

    #[test]
    fn the_summary_sums_the_calls_and_counts_the_misses_by_cause() {
        let mut ledger = ledger(CacheMode::Breakpoints);
        ledger.diagnosed(miss(MissCause::FirstTurn));
        ledger.finish(&usage(100, 0, 900));
        ledger.finish(&usage(100, 900, 100));
        ledger.finish(&usage(100, 1_000, 100));

        let summary = ledger.summary();

        assert_eq!(summary.turns, 3);
        assert_eq!(
            (summary.read, summary.written, summary.input),
            (1_900, 1_100, 300)
        );
        assert_eq!(summary.misses, [(MissCause::FirstTurn, 1)]);
        assert_eq!(
            summary.last.and_then(|turn| turn.hit_rate()),
            Some(1_000.0 / 1_200.0)
        );
        let rate = summary.hit_rate().unwrap();
        assert!((rate - 1_900.0 / 3_300.0).abs() < 1e-9, "{rate}");
        let saved = summary.saved_usd.unwrap();
        // Sonnet: 3 USD per million; 1 900 tokens read at 90 % off, 1 100 written at +25 %.
        let expected = 3.0 * (0.9 * 1_900.0 - 0.25 * 1_100.0) / 1_000_000.0;
        assert!((saved - expected).abs() < 1e-9, "{saved} {expected}");
    }
}
