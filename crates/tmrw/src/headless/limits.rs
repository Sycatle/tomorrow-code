//! The limits a run watches beside the core: `--max-budget-usd`, and the answer `--json-schema`
//! asks for. Each says when the run must stop, and with which error.

use serde_json::Value;
use tmrw_provider::Usage;

/// `--max-budget-usd`: what the API calls of the run have cost, subagents included, at the list
/// prices of the model of each call (a price tier is judged on each call).
pub struct Budget {
    limit: f64,
    model: String,
    spent_usd: f64,
}

impl Budget {
    pub fn new(limit: f64, model: &str) -> Self {
        Self {
            limit,
            model: model.to_owned(),
            spent_usd: 0.0,
        }
    }

    /// Whether the run can tell what its model costs; without a price the budget is never
    /// reached by its calls.
    pub fn priced(&self) -> bool {
        Usage::default().call_cost_usd(&self.model).is_some()
    }

    /// Counts a call to `model`; true once the run has cost the limit or more, as Claude Code
    /// checks it after each call. A model without a known price costs nothing.
    pub fn spend(&mut self, model: &str, usage: Usage) -> bool {
        let Some(cost) = usage.call_cost_usd(model) else {
            return false;
        };
        self.spent_usd += cost;
        self.spent_usd >= self.limit
    }

    /// The `errors` entry of the result.
    pub fn error(&self) -> String {
        format!("Reached maximum budget (${})", self.limit)
    }

    /// What the text format prints.
    pub fn text(&self) -> String {
        format!("Error: Exceeded USD budget ({})", self.limit)
    }
}

/// How many calls of `StructuredOutput` may fail before the run gives up, as in Claude Code.
pub const ATTEMPTS: u32 = 5;

/// How many characters of the last error the result keeps, as in Claude Code.
const ERROR_CHARS: usize = 600;

/// What the model is told once when it ends its turn without the structured output.
pub const REMINDER: &str = "[structured-output-enforce] You MUST call the StructuredOutput tool \
    to complete this request. Call this tool now.";

/// `--json-schema`: the answer the model gave through `StructuredOutput`, or its failed attempts.
#[derive(Default)]
pub struct Structured {
    output: Option<Value>,
    failures: u32,
    last_error: Option<String>,
    reminded: bool,
}

impl Structured {
    /// Notes the result of a `StructuredOutput` call made with `input`. True once the attempts
    /// are spent.
    pub fn attempt(&mut self, input: Value, error: Option<String>) -> bool {
        match error {
            None => self.output = Some(input),
            Some(error) => {
                self.failures += 1;
                self.last_error = flatten(&error);
            }
        }
        self.failures >= ATTEMPTS
    }

    /// Whether the model must be reminded, at the end of a turn: it has given no output and has
    /// not been reminded yet. Counts the reminder.
    pub fn remind(&mut self) -> bool {
        let remind = self.output.is_none() && !self.reminded;
        self.reminded = true;
        remind
    }

    pub fn output(&self) -> Option<&Value> {
        self.output.as_ref()
    }

    /// The `errors` entry of the result, with the last error the model read.
    pub fn error(&self) -> String {
        let failed = format!("Failed to provide valid structured output after {ATTEMPTS} attempts");
        match &self.last_error {
            Some(error) => format!("{failed} \u{2014} last StructuredOutput error: {error}"),
            None => failed,
        }
    }
}

/// The error the model read, as the result tells it: without its `<tool_use_error>` tags, on one
/// line, cut at [`ERROR_CHARS`] characters with an ellipsis. `None` when nothing is left.
fn flatten(error: &str) -> Option<String> {
    let error = error.trim();
    let error = error.strip_prefix("<tool_use_error>").unwrap_or(error);
    let error = error.strip_suffix("</tool_use_error>").unwrap_or(error);
    let flat = error.split_whitespace().collect::<Vec<_>>().join(" ");
    match flat.char_indices().nth(ERROR_CHARS) {
        None if flat.is_empty() => None,
        None => Some(flat),
        Some((end, _)) => Some(format!("{}\u{2026}", &flat[..end])),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn the_budget_is_reached_at_its_limit_and_never_without_a_price() {
        let usage = Usage {
            input_tokens: 1_000_000,
            ..Usage::default()
        };
        let mut budget = Budget::new(0.5, "claude-sonnet-4-5");
        assert!(budget.priced());
        assert!(budget.spend("claude-sonnet-4-5", usage));
        assert_eq!(budget.error(), "Reached maximum budget ($0.5)");
        assert_eq!(budget.text(), "Error: Exceeded USD budget (0.5)");
        let mut unpriced = Budget::new(0.5, "local-model");
        assert!(!unpriced.priced());
        assert!(!unpriced.spend("local-model", usage));
        // A subagent's call is priced at its own model.
        assert!(unpriced.spend("claude-sonnet-4-5", usage));
    }

    #[test]
    fn attempts_run_out_after_five_failures_and_the_last_error_is_told() {
        let mut structured = Structured::default();
        for _ in 1..ATTEMPTS {
            assert!(!structured.attempt(json!({}), Some("bad".into())));
        }
        assert!(structured.attempt(json!({}), Some("worse".into())));
        assert!(
            structured
                .error()
                .ends_with("last StructuredOutput error: worse")
        );
        assert!(structured.output().is_none());
    }

    #[test]
    fn the_last_error_is_told_on_one_line_without_its_tags_and_cut_at_600_characters() {
        let mut structured = Structured::default();
        structured.attempt(
            json!({}),
            Some("<tool_use_error>a\n  b</tool_use_error>".into()),
        );
        assert!(structured.error().ends_with("error: a b"));
        structured.attempt(json!({}), Some("é".repeat(700)));
        let told = structured.error();
        let last = told.rsplit("error: ").next().unwrap();
        assert_eq!(last.chars().count(), ERROR_CHARS + 1);
        assert!(last.ends_with('\u{2026}'));
    }

    #[test]
    fn the_model_is_reminded_once_and_never_after_an_output() {
        let mut structured = Structured::default();
        assert!(structured.remind());
        assert!(!structured.remind());
        let mut answered = Structured::default();
        answered.attempt(json!({ "a": 1 }), None);
        assert!(!answered.remind());
        assert_eq!(answered.output(), Some(&json!({ "a": 1 })));
    }
}
