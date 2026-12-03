//! What the model is shown of a tool result (ADR 0018): the result itself while it fits its
//! budget, else a preview and a reference to the full output, which the journal keeps.
//!
//! The bound applies where the result enters the conversation, so the message the journal holds is
//! the bounded one and a resume replays it as it was. Nothing is masked afterwards.

use std::collections::BTreeMap;

use crate::BYTES_PER_TOKEN;

/// What a result may weigh, in tokens, for a tool the settings say nothing of: the limit of
/// `Read` and of the MCP tools in Claude Code.
const DEFAULT_TOKENS: u64 = 25_000;
/// The limit of `Bash` in Claude Code, 30 000 characters.
const BASH_TOKENS: u64 = 7_500;
/// The characters of a preview, head and tail together.
const DEFAULT_PREVIEW_CHARS: usize = 2_000;
/// The least a budget may be: below it the preview and the reference would not fit.
pub const MIN_TOKENS: u64 = 2_000;

/// How much of a tool result the model gets, per tool.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolOutputBudget {
    /// One budget for every tool, in tokens; `None` keeps the default of each tool.
    tokens: Option<u64>,
    preview_chars: usize,
    /// The budget, in tokens, of the tools that have their own.
    per_tool: BTreeMap<String, u64>,
    /// Whether the small model summarizes a result that was cut.
    summarize: bool,
}

impl Default for ToolOutputBudget {
    fn default() -> Self {
        Self::new(None, None, BTreeMap::new())
    }
}

impl ToolOutputBudget {
    /// `tokens` is the budget of every tool, `per_tool` the budget of the ones named, both in
    /// tokens and at least [`MIN_TOKENS`]; `preview_chars` is the length of the preview.
    pub fn new(
        tokens: Option<u64>,
        preview_chars: Option<usize>,
        per_tool: BTreeMap<String, u64>,
    ) -> Self {
        Self {
            tokens,
            preview_chars: preview_chars.unwrap_or(DEFAULT_PREVIEW_CHARS),
            per_tool,
            summarize: false,
        }
    }

    /// A budget whose cut results also get a summary by the small model (`summarize`).
    pub fn with_summary(mut self, summarize: bool) -> Self {
        self.summarize = summarize;
        self
    }

    /// Whether the small model summarizes a result that was cut.
    pub fn summarizes(&self) -> bool {
        self.summarize
    }

    /// The most bytes the text of a result of `tool` may weigh.
    pub fn limit_bytes(&self, tool: &str) -> usize {
        self.limit_bytes_scaled(tool, 1.0)
    }

    /// The most bytes a result of `tool` may weigh when the context is past its quality zone and
    /// the budgets shrink by `scale` (`ContextWindow::tool_output_scale`); never under
    /// [`MIN_TOKENS`].
    pub fn limit_bytes_scaled(&self, tool: &str, scale: f64) -> usize {
        let tokens =
            self.per_tool
                .get(tool)
                .copied()
                .or(self.tokens)
                .unwrap_or(if tool == "Bash" {
                    BASH_TOKENS
                } else {
                    DEFAULT_TOKENS
                });
        let tokens = ((tokens as f64 * scale.clamp(0.0, 1.0)) as u64).max(MIN_TOKENS);
        usize::try_from(tokens.saturating_mul(BYTES_PER_TOKEN)).unwrap_or(usize::MAX)
    }

    /// `text`, the result of `tool`, as it is when it fits the budget; else the cut that holds it.
    pub fn bound(&self, tool: &str, text: String) -> Bounded {
        self.bound_scaled(tool, text, 1.0)
    }

    /// Like [`Self::bound`], with the budget shrunk by `scale`.
    pub fn bound_scaled(&self, tool: &str, text: String, scale: f64) -> Bounded {
        self.bound_within(text, self.limit_bytes_scaled(tool, scale))
    }

    /// `text` as it is when it is at most `limit` bytes, else the cut that holds it: for a call
    /// that asked for more than its tool's budget, up to what the context has room for. Never
    /// under the floor of [`MIN_TOKENS`].
    pub fn bound_within(&self, text: String, limit: usize) -> Bounded {
        let floor = usize::try_from(MIN_TOKENS * BYTES_PER_TOKEN).unwrap_or(usize::MAX);
        let limit = limit.max(floor);
        if text.len() <= limit {
            return Bounded::Whole(text);
        }
        // Four bytes a character at worst, and the preview takes half the budget at most.
        let half = self.preview_chars.min(limit / 8) / 2;
        let head = text
            .char_indices()
            .nth(half)
            .map_or(text.len(), |(end, _)| end);
        let tail = match half {
            0 => text.len(),
            _ => text
                .char_indices()
                .rev()
                .nth(half - 1)
                .map_or(0, |(start, _)| start),
        };
        Bounded::Cut(Cut {
            full: text,
            head,
            tail: tail.max(head),
            half,
            limit,
        })
    }
}

/// A result, whole or cut.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Bounded {
    Whole(String),
    Cut(Cut),
}

/// A result over its budget: its first and last characters, and the whole of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cut {
    full: String,
    /// Where the head ends and the tail starts, in `full`.
    head: usize,
    tail: usize,
    /// The characters of the head, and of the tail.
    half: usize,
    limit: usize,
}

impl Cut {
    /// The full output, which the journal keeps.
    pub fn full(&self) -> &str {
        &self.full
    }

    pub fn into_full(self) -> String {
        self.full
    }

    /// What the model gets: the preview and where to read the rest. `reference` is the id the
    /// journal gave the full output, `None` when nothing keeps it. Never over the budget.
    pub fn message(&self, reference: Option<u64>) -> String {
        self.message_with(reference, None)
    }

    /// [`Cut::message`], and after the preview the `summary` the small model wrote of the whole.
    pub fn message_with(&self, reference: Option<u64>, summary: Option<&str>) -> String {
        let characters = self.full.chars().count();
        let lines = self.full.bytes().filter(|&byte| byte == b'\n').count() + 1;
        let keeping = match reference {
            Some(id) => format!(
                "The full output is kept as output:{id}: pass \"output:{id}\" as the file_path \
                 of Read (offset and limit count lines) or as the path of Grep, rather than \
                 running the tool again."
            ),
            None => "The rest is not kept: run the tool again, narrowed, if you need it.".into(),
        };
        let summary = summary.map_or_else(String::new, |summary| {
            format!("\n\n[Summary of the whole output, by the small model: {summary}]")
        });
        format!(
            "{}\n\n[Output is {characters} characters in {lines} lines, over the limit of {} \
             bytes: only the first and last {} characters are shown. {keeping}]\n\n{}{summary}",
            &self.full[..self.head],
            self.limit,
            self.half,
            &self.full[self.tail..]
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cut(bounded: Bounded) -> Cut {
        match bounded {
            Bounded::Cut(cut) => cut,
            Bounded::Whole(_) => panic!("expected a cut"),
        }
    }

    #[test]
    fn the_defaults_are_the_limits_of_claude_code() {
        let budget = ToolOutputBudget::default();
        assert_eq!(budget.limit_bytes("Bash"), 30_000);
        assert_eq!(budget.limit_bytes("Read"), 100_000);
        assert_eq!(budget.limit_bytes("mcp__server__tool"), 100_000);
    }

    #[test]
    fn a_tool_budget_beats_the_general_one_which_beats_the_default() {
        let budget = ToolOutputBudget::new(
            Some(4_000),
            None,
            BTreeMap::from([("Read".to_owned(), 10_000)]),
        );
        assert_eq!(budget.limit_bytes("Read"), 40_000);
        assert_eq!(budget.limit_bytes("Bash"), 16_000);
        assert_eq!(budget.limit_bytes("Grep"), 16_000);
    }

    #[test]
    fn a_bound_within_the_room_ignores_the_tool_budget_but_keeps_the_floor() {
        let budget = ToolOutputBudget::default();
        let text = "x".repeat(200_000);
        assert!(matches!(
            budget.bound_within(text.clone(), 300_000),
            Bounded::Whole(_)
        ));
        assert_eq!(cut(budget.bound_within(text, 10)).limit, 8_000);
    }

    #[test]
    fn a_budget_never_goes_under_the_floor() {
        let budget = ToolOutputBudget::new(Some(1), None, BTreeMap::from([("Read".to_owned(), 0)]));
        assert_eq!(budget.limit_bytes("Bash"), 8_000);
        assert_eq!(budget.limit_bytes("Read"), 8_000);
    }

    #[test]
    fn past_the_quality_zone_the_budget_shrinks_by_the_scale_down_to_the_floor() {
        let budget = ToolOutputBudget::default();
        assert_eq!(budget.limit_bytes_scaled("Bash", 1.0), 30_000);
        assert_eq!(budget.limit_bytes_scaled("Bash", 0.5), 15_000);
        assert_eq!(budget.limit_bytes_scaled("Read", 0.5), 50_000);
        assert_eq!(budget.limit_bytes_scaled("Bash", 0.0), 8_000);
        assert_eq!(
            budget.limit_bytes_scaled("Bash", 7.0),
            30_000,
            "never above"
        );

        let text = "x".repeat(20_000);
        assert!(matches!(
            budget.bound_scaled("Bash", text.clone(), 1.0),
            Bounded::Whole(_)
        ));
        assert!(matches!(
            budget.bound_scaled("Bash", text, 0.5),
            Bounded::Cut(_)
        ));
    }

    #[test]
    fn a_result_within_the_budget_is_left_as_it_is() {
        let budget = ToolOutputBudget::default();
        let text = "x".repeat(30_000);
        assert_eq!(
            budget.bound("Bash", text.clone()),
            Bounded::Whole(text.clone())
        );
        assert!(matches!(
            budget.bound("Bash", format!("{text}x")),
            Bounded::Cut(_)
        ));
    }

    #[test]
    fn the_message_has_the_head_the_tail_and_the_reference() {
        let budget = ToolOutputBudget::default();
        let text = format!(
            "{}{}{}",
            "a".repeat(1_000),
            "m".repeat(40_000),
            "z".repeat(1_000)
        );
        let cut = cut(budget.bound("Bash", text.clone()));
        let message = cut.message(Some(7));
        assert!(message.starts_with(&"a".repeat(1_000)));
        assert!(message.ends_with(&"z".repeat(1_000)));
        assert!(!message.contains("mmmm"));
        assert!(message.contains("output:7"), "{message}");
        assert!(message.contains("42000 characters"), "{message}");
        assert_eq!(cut.full(), text);
        assert!(cut.message(None).contains("not kept"));
    }

    #[test]
    fn whatever_the_output_the_message_stays_within_the_budget() {
        let samples = [
            "x".repeat(300_000),
            "é".repeat(200_000),
            "日本語\n".repeat(60_000),
            "😀".repeat(100_000),
            "a\n".repeat(150_000),
        ];
        for (tokens, preview) in [
            (None, None),
            (Some(2_000), Some(2_000)),
            (Some(2_000), Some(50_000)),
            (Some(2_000), Some(0)),
        ] {
            let budget = ToolOutputBudget::new(tokens, preview, BTreeMap::new());
            for tool in ["Bash", "Read", "WebFetch"] {
                for sample in &samples {
                    let limit = budget.limit_bytes(tool);
                    match budget.bound(tool, sample.clone()) {
                        Bounded::Whole(text) => assert!(text.len() <= limit),
                        Bounded::Cut(cut) => {
                            for reference in [Some(u64::MAX), None] {
                                let message = cut.message(reference);
                                assert!(
                                    message.len() <= limit,
                                    "{tool}: {} bytes over {limit}",
                                    message.len()
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn a_preview_of_nothing_still_says_where_the_output_is() {
        let budget = ToolOutputBudget::new(None, Some(0), BTreeMap::new());
        let message = cut(budget.bound("Bash", "x".repeat(40_000))).message(Some(3));
        assert!(message.contains("output:3"));
        assert!(!message.contains("xx"));
    }
}
