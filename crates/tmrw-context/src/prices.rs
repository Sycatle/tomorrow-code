//! What a token costs a session, in units of the base input price of its model (ADR 0018): the
//! prices the cost model weighs a rewrite of the context with.
//!
//! The table is data of the binary: [`PRICES_DATE`] says when it was last checked against the
//! price lists, and `tmrw.jsonc` overrides any model of it. Decisions hold within 20 % of error
//! on a price, so the table need not be exact, only of the right order.

use std::time::Duration;

use tmrw_provider::{ClaudeModel, split_endpoint};

use crate::Family;

/// When the table was last checked against the price lists of the providers.
pub const PRICES_DATE: &str = "2026-11-30";

/// What Anthropic bills a write of the cache at, for the short (5 minutes) lifetime.
const ANTHROPIC_WRITE: f64 = 1.25;
/// What it bills a write for the long (1 hour) lifetime at.
const ANTHROPIC_WRITE_LONG: f64 = 2.0;
/// What it bills an output token at, against an input token.
const ANTHROPIC_OUTPUT: f64 = 5.0;
const ANTHROPIC_TTL: Duration = Duration::from_secs(5 * 60);

const OPENAI_READ: f64 = 0.1;
const OPENAI_WRITE: f64 = 1.25;
const OPENAI_OUTPUT: f64 = 8.0;
const OPENAI_TTL: Duration = Duration::from_secs(30 * 60);

const GEMINI_READ: f64 = 0.1;
const GEMINI_OUTPUT: f64 = 6.0;

/// What an endpoint nothing is known of bills an output token at.
const UNKNOWN_OUTPUT: f64 = 4.0;

/// The prices of a model, in units of its base input price.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Prices {
    read: f64,
    write: f64,
    /// Writing for the long lifetime, where the cache has two.
    write_long: Option<f64>,
    output: f64,
    ttl: Option<Duration>,
}

impl Prices {
    /// The prices of `model`, by name. A model behind an endpoint, a local one and one nothing is
    /// known of read and write at the base price: no cache is counted on.
    pub fn of(model: &str) -> Self {
        let uncached = Self {
            read: 1.0,
            write: 1.0,
            write_long: None,
            output: UNKNOWN_OUTPUT,
            ttl: None,
        };
        if split_endpoint(model).is_some() {
            return uncached;
        }
        match Family::of(model) {
            Family::Claude => Self {
                read: ClaudeModel::parse(model).map_or(0.1, |model| model.cache_read_ratio()),
                write: ANTHROPIC_WRITE,
                write_long: Some(ANTHROPIC_WRITE_LONG),
                output: ANTHROPIC_OUTPUT,
                ttl: Some(ANTHROPIC_TTL),
            },
            Family::Gpt => match Self::gpt_version(model) {
                Some(version) if version >= (5, 6) => Self {
                    read: if version >= (6, 1) { 0.05 } else { OPENAI_READ },
                    write: OPENAI_WRITE,
                    write_long: None,
                    output: OPENAI_OUTPUT,
                    ttl: Some(OPENAI_TTL),
                },
                _ => Self {
                    read: OPENAI_READ,
                    write: 1.0,
                    write_long: None,
                    output: OPENAI_OUTPUT,
                    ttl: None,
                },
            },
            Family::Gemini => Self {
                read: GEMINI_READ,
                write: 1.0,
                write_long: None,
                output: GEMINI_OUTPUT,
                ttl: None,
            },
            Family::Local | Family::Generic => uncached,
        }
    }

    /// The `(major, minor)` of `gpt-5.6`, `gpt-6.1-mini`; `None` for a name without one.
    fn gpt_version(model: &str) -> Option<(u32, u32)> {
        let name = model.to_ascii_lowercase();
        let version = &name[name.find("gpt-")? + "gpt-".len()..];
        let mut numbers = version
            .split(['.', '-'])
            .map_while(|part| part.parse().ok());
        Some((numbers.next()?, numbers.next().unwrap_or(0)))
    }

    /// These prices, with the fields `change` sets replaced.
    pub fn overridden(self, change: &PriceOverride) -> Self {
        Self {
            read: change.read.unwrap_or(self.read),
            write: change.write.unwrap_or(self.write),
            write_long: self.write_long,
            output: change.output.unwrap_or(self.output),
            ttl: change.ttl.or(self.ttl),
        }
    }

    /// Reading a cached token, against the base input price.
    pub fn read(&self) -> f64 {
        self.read
    }

    /// Writing a token to the cache, for the short lifetime.
    pub fn write(&self) -> f64 {
        self.write
    }

    /// Writing a token to the cache for the long lifetime; `None` where there is only one.
    pub fn write_long(&self) -> Option<f64> {
        self.write_long
    }

    /// An output token, against an input token: `o`.
    pub fn output(&self) -> f64 {
        self.output
    }

    /// How long an entry of the cache lives after its last use; `None` where it is not known.
    pub fn ttl(&self) -> Option<Duration> {
        self.ttl
    }

    /// Whether a cached token is cheaper than a fresh one: without it a rewrite saves nothing of
    /// what it costs.
    pub fn caches(&self) -> bool {
        self.read < self.write.max(1.0)
    }

    /// The same prices with the read and the write scaled: what the tests of the decision use to
    /// show that it holds when a price is off.
    pub fn scaled(self, factor: f64) -> Self {
        Self {
            read: self.read * factor,
            write: self.write * factor,
            write_long: self.write_long.map(|write| write * factor),
            ..self
        }
    }
}

/// The fields of the prices of a model that `tmrw.jsonc` replaces.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct PriceOverride {
    pub read: Option<f64>,
    pub write: Option<f64>,
    pub output: Option<f64>,
    pub ttl: Option<Duration>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anthropic_reads_at_a_fortieth_a_twentieth_or_a_tenth_and_writes_at_one_and_a_quarter() {
        for (model, read) in [
            ("claude-fable-5-1", 0.025),
            ("claude-mythos-5-2", 0.025),
            ("claude-opus-5-5", 0.05),
            ("claude-sonnet-5-5", 0.05),
            ("claude-haiku-5-5", 0.1),
            ("claude-sonnet-4-5", 0.1),
            ("some-alias", 0.1),
        ] {
            let prices = Prices::of(model);
            assert_eq!(prices.read(), read, "{model}");
            assert_eq!(prices.write(), 1.25, "{model}");
            assert_eq!(prices.write_long(), Some(2.0), "{model}");
            assert_eq!(prices.output(), 5.0, "{model}");
            assert_eq!(prices.ttl(), Some(Duration::from_secs(300)), "{model}");
            assert!(prices.caches(), "{model}");
        }
    }

    #[test]
    fn openai_from_5_6_reads_at_a_tenth_and_from_6_1_at_a_twentieth() {
        for (model, read) in [
            ("gpt-5.6", 0.1),
            ("gpt-5.6-mini", 0.1),
            ("gpt-6", 0.1),
            ("gpt-6.1", 0.05),
            ("gpt-6.2", 0.05),
        ] {
            let prices = Prices::of(model);
            assert_eq!(prices.read(), read, "{model}");
            assert_eq!(prices.write(), 1.25, "{model}");
            assert_eq!(prices.ttl(), Some(Duration::from_secs(1_800)), "{model}");
        }
        let older = Prices::of("gpt-5.5");
        assert_eq!((older.read(), older.write(), older.ttl()), (0.1, 1.0, None));
    }

    #[test]
    fn gemini_reads_at_a_tenth_and_writes_at_the_base_price_with_no_known_lifetime() {
        let prices = Prices::of("gemini-3.1-pro");
        assert_eq!(
            (prices.read(), prices.write(), prices.ttl()),
            (0.1, 1.0, None)
        );
        assert!(prices.caches());
    }

    #[test]
    fn an_endpoint_a_local_model_and_a_stranger_count_on_no_cache() {
        for model in [
            "ollama/qwen3:8b",
            "openrouter/anthropic/claude-sonnet-5.5",
            "deepseek/deepseek-chat",
        ] {
            let prices = Prices::of(model);
            assert_eq!((prices.read(), prices.write()), (1.0, 1.0), "{model}");
            assert_eq!(prices.ttl(), None, "{model}");
            assert!(!prices.caches(), "{model}");
        }
    }

    #[test]
    fn an_override_replaces_the_fields_it_names_and_keeps_the_others() {
        let prices = Prices::of("claude-sonnet-5-5").overridden(&PriceOverride {
            read: Some(0.2),
            ttl: Some(Duration::from_secs(3_600)),
            ..PriceOverride::default()
        });
        assert_eq!(prices.read(), 0.2);
        assert_eq!(prices.write(), 1.25);
        assert_eq!(prices.output(), 5.0);
        assert_eq!(prices.ttl(), Some(Duration::from_secs(3_600)));
    }
}
