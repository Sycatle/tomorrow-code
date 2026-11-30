//! What the name of a Claude model says of it (ADR 0018): its window and whether the API keeps
//! its reasoning from turn to turn. One reading of the name, for the adapter that sends the
//! request and for the code that decides what the client may rewrite.

/// The window of the models that have it by default, with no beta header, in tokens.
const LONG_WINDOW: u64 = 1_000_000;
/// The window of the others.
const STANDARD_WINDOW: u64 = 200_000;
/// Past this many tokens a request to Haiku 5.5 pays the higher rate.
const HAIKU_PRICE_TIER: u64 = 100_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Line {
    Fable,
    Mythos,
    Opus,
    Sonnet,
    Haiku,
}

impl Line {
    const ALL: [(&'static str, Line); 5] = [
        ("fable", Line::Fable),
        ("mythos", Line::Mythos),
        ("opus", Line::Opus),
        ("sonnet", Line::Sonnet),
        ("haiku", Line::Haiku),
    ];
}

/// A Claude model read from its name: `claude-opus-5-5`, `claude-sonnet-4.6-20261101`,
/// `openrouter/anthropic/claude-haiku-5.5`. A name without a version (an alias) says nothing of
/// the generation, so none of the properties below holds for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClaudeModel {
    line: Line,
    version: Option<(u32, u32)>,
}

impl ClaudeModel {
    /// The model `name` designates, or `None` when it is not a Claude model of a known line.
    pub fn parse(name: &str) -> Option<Self> {
        let name = name.to_ascii_lowercase().replace('.', "-");
        let named = &name[name.find("claude-")? + "claude-".len()..];
        let parts: Vec<&str> = named.split('-').collect();
        let at = parts
            .iter()
            .position(|part| Line::ALL.iter().any(|(known, _)| known == part))?;
        let line = Line::ALL.iter().find(|(known, _)| *known == parts[at])?.1;
        // The version follows the line: one or two short numbers; a date is longer.
        let mut numbers = parts[at + 1..]
            .iter()
            .map_while(|part| part.parse::<u32>().ok().filter(|_| part.len() <= 2));
        let version = numbers
            .next()
            .map(|major| (major, numbers.next().unwrap_or(0)));
        Some(Self { line, version })
    }

    fn at_least(&self, major: u32, minor: u32) -> bool {
        self.version
            .is_some_and(|version| version >= (major, minor))
    }

    /// Whether the API returns the signed reasoning blocks of the earlier turns and checks the
    /// prefix they were written on (Fable and Mythos 5.x, Opus, Sonnet and Haiku 5.5 and later).
    pub fn preserves_thinking(&self) -> bool {
        match self.line {
            Line::Fable | Line::Mythos => self.at_least(5, 0),
            Line::Opus | Line::Sonnet | Line::Haiku => self.at_least(5, 5),
        }
    }

    /// Whether the API takes `role: "system"` messages in the conversation: Fable and Mythos 5
    /// and later, Opus 4.8 and later, Sonnet and Haiku 5.5 and later. Sonnet 5 does not.
    /// <https://platform.claude.com/docs/en/build-with-claude/mid-conversation-system-messages>
    pub fn mid_conversation_system(&self) -> bool {
        match self.line {
            Line::Fable | Line::Mythos => self.at_least(5, 0),
            Line::Opus => self.at_least(4, 8),
            Line::Sonnet | Line::Haiku => self.at_least(5, 5),
        }
    }

    /// The window the model has by default, with no beta header: 1 M tokens for Fable and
    /// Mythos, Opus and Sonnet 4.6 and later, and Haiku 5.5; 200 000 for the others.
    pub fn window(&self) -> u64 {
        let long = match self.line {
            Line::Fable | Line::Mythos => self.version.is_some(),
            Line::Opus | Line::Sonnet => self.at_least(4, 6),
            Line::Haiku => self.at_least(5, 5),
        };
        match long {
            true => LONG_WINDOW,
            false => STANDARD_WINDOW,
        }
    }

    /// The number of tokens past which a request is billed at a higher rate, for the models that
    /// have such a tier.
    pub fn price_tier(&self) -> Option<u64> {
        (self.line == Line::Haiku && self.at_least(5, 5)).then_some(HAIKU_PRICE_TIER)
    }

    /// What reading a cached token costs, in units of the base input price: a fortieth for
    /// Fable and Mythos 5.1 and later, a twentieth for Opus and Sonnet 5.5 and later, a tenth
    /// for the others.
    pub fn cache_read_ratio(&self) -> f64 {
        match self.line {
            Line::Fable | Line::Mythos if self.at_least(5, 1) => 0.025,
            Line::Opus | Line::Sonnet if self.at_least(5, 5) => 0.05,
            _ => 0.1,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(name: &str) -> ClaudeModel {
        ClaudeModel::parse(name).unwrap_or_else(|| panic!("{name} is a Claude model"))
    }

    #[test]
    fn a_name_is_read_whatever_its_separators_prefix_or_date() {
        for name in [
            "claude-opus-5-5",
            "claude-opus-5.5",
            "Claude-Opus-5-5-20261101",
            "openrouter/anthropic/claude-opus-5.5",
        ] {
            assert_eq!(model(name), model("claude-opus-5-5"), "{name}");
        }
        assert_eq!(model("claude-sonnet-4-20250514").version, Some((4, 0)));
        assert_eq!(model("claude-3-5-sonnet-20241022").version, None);
        assert_eq!(model("claude-opus").version, None);
        for name in ["gpt-5.5", "gemini-3.1-pro", "claude-instant-1", "opus-5-5"] {
            assert_eq!(ClaudeModel::parse(name), None, "{name}");
        }
    }

    #[test]
    fn the_reasoning_is_preserved_from_fable_and_mythos_5_and_the_5_5_of_the_others() {
        for name in [
            "claude-fable-5-1",
            "claude-fable-5-2",
            "claude-mythos-5-1",
            "claude-opus-5-5",
            "claude-sonnet-5-5",
            "claude-haiku-5-5",
        ] {
            assert!(model(name).preserves_thinking(), "{name}");
        }
        for name in [
            "claude-opus-5",
            "claude-sonnet-5",
            "claude-opus-4-8",
            "claude-sonnet-4-5",
            "claude-haiku-4-5",
            "claude-fable",
            "claude-opus",
        ] {
            assert!(!model(name).preserves_thinking(), "{name}");
        }
    }

    #[test]
    fn the_window_is_one_million_where_it_is_the_default_and_the_haiku_tier_is_100k() {
        for name in [
            "claude-fable-5-1",
            "claude-mythos-5-2",
            "claude-opus-4-6",
            "claude-opus-5-5",
            "claude-sonnet-4-6",
            "claude-sonnet-5",
            "claude-haiku-5-5",
        ] {
            assert_eq!(model(name).window(), 1_000_000, "{name}");
        }
        for name in [
            "claude-opus-4-5",
            "claude-sonnet-4-5",
            "claude-haiku-4-5",
            "claude-opus",
        ] {
            assert_eq!(model(name).window(), 200_000, "{name}");
        }
        assert_eq!(model("claude-haiku-5-5").price_tier(), Some(100_000));
        for name in ["claude-haiku-4-5", "claude-sonnet-5-5", "claude-fable-5-1"] {
            assert_eq!(model(name).price_tier(), None, "{name}");
        }
    }

    #[test]
    fn reading_the_cache_costs_a_fortieth_a_twentieth_or_a_tenth_by_model() {
        for name in ["claude-fable-5-1", "claude-fable-5-2", "claude-mythos-5-1"] {
            assert_eq!(model(name).cache_read_ratio(), 0.025, "{name}");
        }
        for name in ["claude-opus-5-5", "claude-sonnet-5-5"] {
            assert_eq!(model(name).cache_read_ratio(), 0.05, "{name}");
        }
        for name in [
            "claude-haiku-5-5",
            "claude-opus-4-8",
            "claude-sonnet-4-5",
            "claude-fable",
        ] {
            assert_eq!(model(name).cache_read_ratio(), 0.1, "{name}");
        }
    }
}
