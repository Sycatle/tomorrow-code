use std::collections::HashSet;
use std::process::Command;

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum Harness {
    Tmrw,
    Claude,
}

impl Harness {
    pub fn name(self) -> &'static str {
        match self {
            Self::Tmrw => "tmrw",
            Self::Claude => "claude",
        }
    }
}

/// `<bin> -p --output-format stream-json --verbose --permission-mode bypassPermissions`, the
/// prompt on stdin. Both harnesses take the same options: that is what ADR 0005 promises.
pub fn command(bin: &str, model: Option<&str>, max_turns: Option<u32>) -> Command {
    let mut command = Command::new(bin);
    command.args([
        "-p",
        "--output-format",
        "stream-json",
        "--verbose",
        "--permission-mode",
        "bypassPermissions",
    ]);
    if let Some(model) = model {
        command.args(["--model", model]);
    }
    if let Some(turns) = max_turns {
        command.args(["--max-turns", &turns.to_string()]);
    }
    command
}

pub fn prompt(statement: &str) -> String {
    format!(
        "{statement}\n\nImplement this in the repository of the current directory. Hidden tests will \
         check the behavior; do not ask questions."
    )
}

/// What one agent run cost, read from the `result` line and the tool events of a stream-json
/// output.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Metrics {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub cost_usd: f64,
    /// The harness reported no cost, so `cost_usd` comes from [`estimate_cost`].
    pub cost_estimated: bool,
    pub turns: u64,
    pub tool_calls: u64,
    pub tool_errors: u64,
    /// `Read` calls on a file already read in the same run.
    pub rereads: u64,
    /// The harness ended on an error result.
    pub is_error: bool,
}

impl Metrics {
    /// Share of the input tokens that came from the cache.
    pub fn cache_hit_rate(&self) -> Option<f64> {
        let total = self.input_tokens + self.cache_read_tokens + self.cache_write_tokens;
        (total > 0).then(|| self.cache_read_tokens as f64 / total as f64)
    }
}

/// `None` when the output holds no `result` line: the run did not finish.
pub fn parse(stream: &str) -> Option<Metrics> {
    let mut metrics = Metrics::default();
    let mut calls = HashSet::new();
    let mut read_files = HashSet::new();
    let mut result = None;
    for line in stream.lines() {
        let Ok(event) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let blocks = event["message"]["content"].as_array().into_iter().flatten();
        match event["type"].as_str() {
            Some("assistant") => {
                for block in blocks.filter(|block| block["type"] == "tool_use") {
                    // One `assistant` line per content block: count each call once.
                    if !calls.insert(block["id"].as_str().unwrap_or_default().to_owned()) {
                        continue;
                    }
                    metrics.tool_calls += 1;
                    let file = block["input"]["file_path"].as_str();
                    if block["name"] == "Read"
                        && let Some(file) = file
                        && !read_files.insert(file.to_owned())
                    {
                        metrics.rereads += 1;
                    }
                }
            }
            Some("user") => {
                metrics.tool_errors += blocks
                    .filter(|block| block["type"] == "tool_result" && block["is_error"] == true)
                    .count() as u64;
            }
            Some("result") => result = Some(event),
            _ => {}
        }
    }
    let result = result?;
    let count = |key: &str| result["usage"][key].as_u64().unwrap_or(0);
    metrics.input_tokens = count("input_tokens");
    metrics.output_tokens = count("output_tokens");
    metrics.cache_read_tokens = count("cache_read_input_tokens");
    metrics.cache_write_tokens = count("cache_creation_input_tokens");
    metrics.turns = result["num_turns"].as_u64().unwrap_or(0);
    metrics.is_error = result["is_error"].as_bool().unwrap_or(true);
    metrics.cost_usd = result["total_cost_usd"].as_f64().unwrap_or(0.0);
    if metrics.cost_usd == 0.0 {
        let model = result["modelUsage"]
            .as_object()
            .and_then(|models| models.keys().next())
            .map(String::as_str)
            .unwrap_or_default();
        if let Some(cost) = estimate_cost(model, &metrics) {
            metrics.cost_usd = cost;
            metrics.cost_estimated = true;
        }
    }
    Some(metrics)
}

/// List price per million tokens (input, output) by model family. Cache reads cost a tenth of
/// the input price and cache writes 1.25 times it. `None` for an unknown model.
pub fn estimate_cost(model: &str, metrics: &Metrics) -> Option<f64> {
    let (input, output) = [
        ("opus", (5.0, 25.0)),
        ("sonnet", (3.0, 15.0)),
        ("haiku", (1.0, 5.0)),
    ]
    .into_iter()
    .find(|(family, _)| model.contains(family))?
    .1;
    let tokens = |count: u64, price: f64| count as f64 * price / 1e6;
    Some(
        tokens(metrics.input_tokens, input)
            + tokens(metrics.output_tokens, output)
            + tokens(metrics.cache_read_tokens, input * 0.1)
            + tokens(metrics.cache_write_tokens, input * 1.25),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const STREAM: &str = r#"{"type":"system","subtype":"init"}
{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t1","name":"Read","input":{"file_path":"/a"}}]}}
{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t1","name":"Read","input":{"file_path":"/a"}}]}}
{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","content":"x"}]}}
{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t2","name":"Read","input":{"file_path":"/a"}}]}}
{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t2","content":"boom","is_error":true}]}}
not json
{"type":"result","is_error":false,"num_turns":3,"total_cost_usd":0.5,"usage":{"input_tokens":10,"output_tokens":20,"cache_read_input_tokens":60,"cache_creation_input_tokens":30}}
"#;

    #[test]
    fn reads_usage_cost_and_tool_events() {
        let metrics = parse(STREAM).unwrap();
        assert_eq!(
            (
                metrics.input_tokens,
                metrics.output_tokens,
                metrics.cache_read_tokens,
                metrics.cache_write_tokens
            ),
            (10, 20, 60, 30)
        );
        assert_eq!(
            (
                metrics.tool_calls,
                metrics.tool_errors,
                metrics.rereads,
                metrics.turns
            ),
            (2, 1, 1, 3)
        );
        assert_eq!(metrics.cost_usd, 0.5);
        assert!(!metrics.cost_estimated && !metrics.is_error);
        assert_eq!(metrics.cache_hit_rate(), Some(0.6));
    }

    #[test]
    fn a_missing_cost_is_estimated_from_the_model() {
        let stream = r#"{"type":"result","is_error":false,"total_cost_usd":0.0,"usage":{"input_tokens":1000000,"output_tokens":0,"cache_read_input_tokens":0,"cache_creation_input_tokens":0},"modelUsage":{"claude-sonnet-4-5":{}}}"#;
        let metrics = parse(stream).unwrap();
        assert!(metrics.cost_estimated);
        assert!((metrics.cost_usd - 3.0).abs() < 1e-9);
        let unknown = stream.replace("sonnet", "mystery");
        assert_eq!(parse(&unknown).unwrap().cost_usd, 0.0);
    }

    #[test]
    fn no_result_line_means_no_metrics() {
        assert!(parse("{\"type\":\"assistant\"}\n").is_none());
        assert_eq!(Metrics::default().cache_hit_rate(), None);
    }
}
