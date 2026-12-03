//! The `matcher` of a group of hooks: which occurrences of its event the group runs on.

use regex::Regex;

use crate::event::MatcherKind;

/// A matcher, read the way Claude Code reads it from the characters it holds.
#[derive(Debug, Clone)]
pub(crate) enum Matcher {
    /// `*`, `""` or no matcher, or an event without matcher support.
    All,
    /// Exact names, separated by `|` (or `,` where the event accepts it).
    Names(Vec<String>),
    /// Anything else: a regular expression, unanchored.
    Pattern(Regex),
    /// A regular expression that does not compile matches nothing.
    Nothing,
}

impl Matcher {
    pub(crate) fn new(text: Option<&str>, kind: MatcherKind) -> Self {
        let text = match text {
            None => return Self::All,
            Some(_) if kind == MatcherKind::None => return Self::All,
            Some(text) => text,
        };
        if text.is_empty() || text == "*" {
            return Self::All;
        }
        let wide = kind == MatcherKind::Wide;
        let exact = text.chars().all(|c| {
            c.is_ascii_alphanumeric()
                || matches!(c, '_' | '|')
                || (wide && matches!(c, '-' | ' ' | ','))
        });
        if exact {
            let separators: &[char] = if wide { &['|', ','] } else { &['|'] };
            return Self::Names(
                text.split(separators)
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                    .map(str::to_owned)
                    .collect(),
            );
        }
        match Regex::new(text) {
            Ok(regex) => Self::Pattern(regex),
            Err(_) => Self::Nothing,
        }
    }

    /// The matcher as `/hooks` shows it.
    pub(crate) fn describe(&self) -> String {
        match self {
            Self::All => "*".to_owned(),
            Self::Names(names) => names.join("|"),
            Self::Pattern(regex) => regex.as_str().to_owned(),
            Self::Nothing => "(invalid pattern)".to_owned(),
        }
    }

    /// Whether `other` takes the same occurrences, read from the same text.
    pub(crate) fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::All, Self::All) | (Self::Nothing, Self::Nothing) => true,
            (Self::Names(a), Self::Names(b)) => a == b,
            (Self::Pattern(a), Self::Pattern(b)) => a.as_str() == b.as_str(),
            _ => false,
        }
    }

    /// The file names a `FileChanged` matcher puts on the watch list: its text split on `|`,
    /// each a literal name, as Claude Code registers them. `*` and no matcher name none.
    pub(crate) fn watched(&self) -> Vec<&str> {
        match self {
            Self::Names(names) => names.iter().map(String::as_str).collect(),
            Self::Pattern(regex) => regex
                .as_str()
                .split('|')
                .filter(|name| !name.is_empty())
                .collect(),
            Self::All | Self::Nothing => Vec::new(),
        }
    }

    /// Whether the group runs for `value`, the field of the event the matcher filters (the tool
    /// name, the source...). An event that has no such value is matched by `All` only.
    pub(crate) fn matches(&self, value: Option<&str>) -> bool {
        match (self, value) {
            (Self::All, _) => true,
            (_, None) | (Self::Nothing, _) => false,
            (Self::Names(names), Some(value)) => names.iter().any(|name| name == value),
            (Self::Pattern(regex), Some(value)) => regex.is_match(value),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wide(text: &str) -> Matcher {
        Matcher::new(Some(text), MatcherKind::Wide)
    }

    #[test]
    fn an_empty_or_star_or_absent_matcher_matches_everything() {
        for matcher in [wide(""), wide("*"), Matcher::new(None, MatcherKind::Wide)] {
            assert!(matcher.matches(Some("Bash")));
        }
        assert!(Matcher::new(Some("Bash"), MatcherKind::None).matches(Some("Write")));
    }

    #[test]
    fn plain_names_match_exactly_split_on_bars_and_commas() {
        let m = wide("Edit|Write");
        assert!(m.matches(Some("Edit")) && m.matches(Some("Write")));
        assert!(!m.matches(Some("NotebookEdit")));
        let m = wide("Edit, Write");
        assert!(m.matches(Some("Write")));
        assert!(wide("code-reviewer").matches(Some("code-reviewer")));
        // `mcp__memory` holds only exact-match characters: it names no tool.
        assert!(!wide("mcp__memory").matches(Some("mcp__memory__create")));
    }

    #[test]
    fn other_characters_make_an_unanchored_regular_expression() {
        let m = wide("Edit.*");
        assert!(m.matches(Some("Edit")) && m.matches(Some("NotebookEdit")));
        assert!(wide("^Notebook").matches(Some("NotebookEdit")));
        assert!(!wide("^Edit$").matches(Some("NotebookEdit")));
        assert!(wide("mcp__memory__.*").matches(Some("mcp__memory__create_entities")));
        assert!(!wide("([").matches(Some("([")));
    }

    #[test]
    fn file_changed_and_stop_failure_keep_hyphens_and_commas_on_the_regex_path() {
        let m = Matcher::new(Some(".envrc|.env"), MatcherKind::Narrow);
        assert!(m.matches(Some(".env")));
        let m = Matcher::new(Some("rate_limit|server_error"), MatcherKind::Narrow);
        assert!(m.matches(Some("server_error")) && !m.matches(Some("server")));
        let m = Matcher::new(Some("rate_limit,unknown"), MatcherKind::Narrow);
        assert!(
            !m.matches(Some("unknown")),
            "a comma is a regex character here"
        );
    }
}
