//! What a person sets of how a session keeps its context (`context.*`, `/autocompact`), and what
//! the window and the cost model are made of it (ADR 0018).

use std::time::Duration;

use serde::{Deserialize, Serialize};
use tmrw_provider::PromptCacheTtl;

use crate::{ContextWindow, CostModel, CostParams, PriceOverride, Prices};

/// Whether the cost model rewrites the context by itself.
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Autocompact {
    /// The cost model decides; the hard ceiling forces a compaction either way.
    #[default]
    On,
    /// Only the hard ceiling and the commands rewrite.
    Off,
    /// On, with the quality zone starting at this many tokens.
    Quality(u64),
}

impl Autocompact {
    pub fn enabled(self) -> bool {
        self != Self::Off
    }
}

/// What a session does while its person is away (ADR 0018): the relay summary it prepares and
/// the pings that keep its cache warm.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RelayPolicy {
    pub enabled: bool,
    /// How long before the expiry of the cache the session decides what to do with the wait.
    pub margin: Duration,
    /// Summaries prepared at most during one absence.
    pub max_prepare: u32,
    /// Pings in a row at most during one absence (`context.keepalive`); none when it is off.
    pub max_pings: u32,
}

impl Default for RelayPolicy {
    fn default() -> Self {
        Self {
            enabled: true,
            margin: Duration::from_secs(90),
            max_prepare: 2,
            max_pings: 3,
        }
    }
}

/// The lifetimes the settings give the cache entries of the end of a conversation, in the order
/// of Claude Code: `FORCE_PROMPT_CACHING_5M`; then `CLAUDE_CODE_PROMPT_CACHE_TTL` and
/// `promptCacheTtl` for the main conversation, `CLAUDE_CODE_SUBAGENT_PROMPT_CACHE_TTL`,
/// `subagentPromptCacheTtl` and the agent's own `experimental.cacheTtl` for a subagent; then
/// `ENABLE_PROMPT_CACHING_1H`. None of them leaves the lifetime to the cost model (ADR 0018); the
/// shared prefix and the frozen context live an hour either way.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CacheTtls {
    /// What is set for this conversation, before the fallback.
    own: Option<PromptCacheTtl>,
    /// What is set for the subagents it launches, before their agent's own.
    subagents: Option<PromptCacheTtl>,
    /// `ENABLE_PROMPT_CACHING_1H`, after everything else.
    fallback: Option<PromptCacheTtl>,
}

impl CacheTtls {
    /// The lifetimes of a main conversation: `main` and `subagents` as the variables and the
    /// settings set them, `fallback` what applies when nothing else does.
    pub fn new(
        main: Option<PromptCacheTtl>,
        subagents: Option<PromptCacheTtl>,
        fallback: Option<PromptCacheTtl>,
    ) -> Self {
        Self {
            own: main,
            subagents,
            fallback,
        }
    }

    /// The lifetime of the end of this conversation; `None` lets the cost model choose.
    pub fn session(&self) -> Option<PromptCacheTtl> {
        self.own.or(self.fallback)
    }

    /// The lifetimes of a subagent of this conversation whose agent sets `agent`, which the
    /// settings of subagents override. Its own subagents follow the same settings.
    #[must_use]
    pub fn of_subagent(&self, agent: Option<PromptCacheTtl>) -> Self {
        Self {
            own: self.subagents.or(agent),
            ..*self
        }
    }
}

/// The settings of the context of a session. `None` keeps the default of the model.
#[derive(Debug, Clone, PartialEq)]
pub struct ContextPolicy {
    pub autocompact: Autocompact,
    /// `P_q`, in tokens.
    pub quality_tokens: Option<u64>,
    /// The hard ceiling, in percent of the window.
    pub hard_percent: Option<u64>,
    /// `σ`.
    pub margin: Option<f64>,
    /// `κ`.
    pub quality_weight: Option<f64>,
    /// `λ`.
    pub latency_weight: Option<f64>,
    /// `N̂`; `None` estimates it.
    pub horizon_turns: Option<u64>,
    /// Whether the old outputs are cleaned once the cache has expired.
    pub cold_cleanup: bool,
    /// `compact_prompt`: the request that asks for the summary, in place of the default one.
    pub compact_prompt: Option<String>,
    /// Whether a person waits for the answer.
    pub interactive: bool,
    pub prices: PriceOverride,
    pub relay: RelayPolicy,
    /// How long at most the subagents of a fan-out wait for the request that warms the prefix
    /// they share (`context.fork.stagger_ms`).
    pub stagger: Duration,
    /// The lifetimes the settings give the cache entries of the conversation's end.
    pub cache_ttl: CacheTtls,
}

impl Default for ContextPolicy {
    fn default() -> Self {
        Self {
            autocompact: Autocompact::On,
            quality_tokens: None,
            hard_percent: None,
            margin: None,
            quality_weight: None,
            latency_weight: None,
            horizon_turns: None,
            cold_cleanup: true,
            compact_prompt: None,
            interactive: true,
            prices: PriceOverride::default(),
            relay: RelayPolicy::default(),
            stagger: Duration::from_millis(2_000),
            cache_ttl: CacheTtls::default(),
        }
    }
}

impl ContextPolicy {
    /// The same policy, compacting at `tokens` at most (`autoCompactWindow` of an agent): it
    /// only lowers the point it inherits.
    #[must_use]
    pub fn compacting_within(mut self, tokens: Option<u64>) -> Self {
        let Some(tokens) = tokens else {
            return self;
        };
        match &mut self.autocompact {
            Autocompact::Quality(own) => *own = (*own).min(tokens),
            _ => {
                self.quality_tokens =
                    Some(self.quality_tokens.map_or(tokens, |own| own.min(tokens)));
            }
        }
        self
    }

    /// The window of `model`, `size` tokens, a reply taking `max_tokens` at most.
    pub fn window(&self, model: &str, size: u64, max_tokens: u64) -> ContextWindow {
        let mut window = ContextWindow::new(model, size, max_tokens);
        if let Some(percent) = self.hard_percent {
            window = window.with_hard_percent(percent, max_tokens);
        }
        let quality = match self.autocompact {
            Autocompact::Quality(tokens) => Some(tokens),
            _ => self.quality_tokens,
        };
        match quality {
            Some(tokens) => window.with_quality(tokens),
            None => window,
        }
    }

    /// The cost model of `model`, with the prices of the settings over the ones this knows.
    pub fn cost_model(&self, model: &str) -> CostModel {
        let defaults = CostParams::default();
        CostModel::new(
            Prices::of(model).overridden(&self.prices),
            CostParams {
                margin: self.margin.unwrap_or(defaults.margin),
                quality_weight: self.quality_weight.unwrap_or(defaults.quality_weight),
                latency_weight: self.latency_weight.unwrap_or(defaults.latency_weight),
                interactive: self.interactive,
                autocompact: self.autocompact.enabled(),
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_settings_of_subagents_come_before_the_agent_s_own_and_the_fallback_last() {
        use PromptCacheTtl::{FiveMinutes, OneHour};
        assert_eq!(CacheTtls::default().session(), None);
        assert_eq!(CacheTtls::default().of_subagent(None).session(), None);

        let set = CacheTtls::new(Some(FiveMinutes), Some(OneHour), None);
        assert_eq!(set.session(), Some(FiveMinutes));
        assert_eq!(set.of_subagent(Some(FiveMinutes)).session(), Some(OneHour));
        // A subagent's own subagents follow the settings of subagents too.
        assert_eq!(
            set.of_subagent(None).of_subagent(None).session(),
            Some(OneHour)
        );

        let agent_only = CacheTtls::new(None, None, Some(OneHour));
        assert_eq!(agent_only.session(), Some(OneHour));
        assert_eq!(
            agent_only.of_subagent(Some(FiveMinutes)).session(),
            Some(FiveMinutes)
        );
        assert_eq!(agent_only.of_subagent(None).session(), Some(OneHour));
    }

    #[test]
    fn the_settings_move_the_window_and_the_weights() {
        let policy = ContextPolicy {
            autocompact: Autocompact::Quality(50_000),
            margin: Some(2.0),
            ..ContextPolicy::default()
        };
        assert_eq!(
            policy
                .window("claude-sonnet-4-5", 1_000_000, 32_000)
                .quality(),
            50_000
        );
        let model = policy.cost_model("claude-sonnet-4-5");
        assert_eq!(model.params().margin, 2.0);
        assert!(model.params().autocompact);

        let off = ContextPolicy {
            autocompact: Autocompact::Off,
            ..ContextPolicy::default()
        };
        assert!(!off.cost_model("claude-sonnet-4-5").params().autocompact);
        assert_eq!(
            off.window("claude-sonnet-4-5", 1_000_000, 32_000).quality(),
            ContextWindow::new("claude-sonnet-4-5", 1_000_000, 32_000).quality()
        );
    }
}
