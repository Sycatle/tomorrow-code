use std::collections::{BTreeMap, HashSet};
use std::process::Command;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tmrw_provider::Usage;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum Harness {
    Tmrw,
    /// tmrw again with the other version of the prompt: `--tmrw-bin-b`, `--prompt-b-file`.
    #[value(name = "tmrw-b")]
    TmrwB,
    Claude,
    Codex,
}

impl Harness {
    pub fn name(self) -> &'static str {
        match self {
            Self::Tmrw => "tmrw",
            Self::TmrwB => "tmrw-b",
            Self::Claude => "claude",
            Self::Codex => "codex",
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

/// `codex exec --json`, its prompt on stdin: no approvals and no sandbox, the worktree is
/// throwaway. It has no turn limit.
pub fn codex_command(bin: &str, model: Option<&str>) -> Command {
    let mut command = Command::new(bin);
    command.args([
        "exec",
        "--json",
        "--dangerously-bypass-approvals-and-sandbox",
    ]);
    if let Some(model) = model {
        command.args(["--model", model]);
    }
    command.arg("-");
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
    /// The harness reported no cost, so `cost_usd` comes from list prices ([`Usage::cost_usd`]).
    pub cost_estimated: bool,
    pub turns: u64,
    pub tool_calls: u64,
    pub tool_errors: u64,
    /// `Read` calls on a file already read in the same run.
    pub rereads: u64,
    /// The harness ended on an error result.
    pub is_error: bool,
    /// What the cache did on each call to the model, in order (ADR 0018): the base the next lots
    /// of the context engine are compared to.
    #[serde(default)]
    pub cache_turns: Vec<CacheCall>,
    /// The cost of the run in input tokens at the base price of its model, at list prices, so
    /// that models and harnesses compare whatever they charge. `None` when the price is unknown.
    #[serde(default)]
    pub equivalent_input_tokens: Option<f64>,
    /// How many calls missed the cache, by the cause tmrw gave; claude gives none.
    #[serde(default)]
    pub miss_causes: BTreeMap<String, u64>,
    /// What the judge of the gray zone said, and what it took (#73); claude has none.
    #[serde(default)]
    pub judge: JudgeMetrics,
}

/// The opinions of the judge in one run, read from its `system/judge` lines.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct JudgeMetrics {
    /// How many opinions, by decision: `allow`, `deny`, `ask`, `failed`.
    decisions: BTreeMap<String, u64>,
    total_ms: u64,
    max_ms: u64,
    cost_usd: f64,
}

impl JudgeMetrics {
    /// Counts one opinion.
    fn heard(&mut self, decision: &str, ms: u64, cost_usd: Option<f64>) {
        *self.decisions.entry(decision.to_owned()).or_default() += 1;
        self.total_ms += ms;
        self.max_ms = self.max_ms.max(ms);
        self.cost_usd += cost_usd.unwrap_or(0.0);
    }

    pub fn opinions(&self) -> u64 {
        self.decisions.values().sum()
    }

    /// The opinions that came to `decision`.
    pub fn count(&self, decision: &str) -> u64 {
        self.decisions.get(decision).copied().unwrap_or(0)
    }

    pub fn total_ms(&self) -> u64 {
        self.total_ms
    }

    pub fn max_ms(&self) -> u64 {
        self.max_ms
    }

    pub fn cost_usd(&self) -> f64 {
        self.cost_usd
    }
}

/// The input tokens of one call to the model, by what the cache did of them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheCall {
    pub read: u64,
    pub written: u64,
    pub input: u64,
}

impl CacheCall {
    pub fn total(&self) -> u64 {
        self.read + self.written + self.input
    }
}

impl Metrics {
    /// Share of the input tokens that came from the cache.
    pub fn cache_hit_rate(&self) -> Option<f64> {
        let total = self.input_tokens + self.cache_read_tokens + self.cache_write_tokens;
        (total > 0).then(|| self.cache_read_tokens as f64 / total as f64)
    }

    /// The calls after the first, which have a cache to read: what ADR 0018 sets a target on.
    pub fn warm_calls(&self) -> &[CacheCall] {
        self.cache_turns.get(1..).unwrap_or_default()
    }

    /// Share of the input tokens of the warm calls that came from the cache; `None` for a run of
    /// one call, or whose provider counted nothing.
    pub fn warm_hit_rate(&self) -> Option<f64> {
        warm_hit_rate(self.warm_calls())
    }
}

/// Share of the input tokens of `calls` read from the cache.
pub fn warm_hit_rate(calls: &[CacheCall]) -> Option<f64> {
    let total: u64 = calls.iter().map(CacheCall::total).sum();
    let read: u64 = calls.iter().map(|call| call.read).sum();
    (total > 0).then(|| read as f64 / total as f64)
}

/// `None` when the output holds no `result` line: the run did not finish.
impl Harness {
    /// The metrics of the stream the harness wrote.
    pub fn read(self, stream: &str, model: Option<&str>) -> Option<Metrics> {
        match self {
            Self::Codex => parse_codex(stream, model),
            _ => parse(stream),
        }
    }
}

/// The metrics of a `codex exec --json` stream: the usage of each `turn.completed` summed (its
/// input tokens include the cached ones), the commands and file changes as tool calls. Codex
/// gives no cost: it is priced from `model`, when tmrw knows it.
pub fn parse_codex(stream: &str, model: Option<&str>) -> Option<Metrics> {
    let mut metrics = Metrics::default();
    let mut finished = false;
    for event in stream
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
    {
        match event["type"].as_str() {
            Some("turn.completed") => {
                finished = true;
                metrics.turns += 1;
                let count = |key: &str| event["usage"][key].as_u64().unwrap_or(0);
                let cached = count("cached_input_tokens");
                let input = count("input_tokens").saturating_sub(cached);
                metrics.input_tokens += input;
                metrics.cache_read_tokens += cached;
                metrics.output_tokens += count("output_tokens");
                metrics.cache_turns.push(CacheCall {
                    read: cached,
                    written: 0,
                    input,
                });
            }
            Some("turn.failed" | "error") => metrics.is_error = true,
            Some("item.completed") => {
                let item = &event["item"];
                if matches!(
                    item["type"].as_str(),
                    Some("command_execution" | "file_change" | "mcp_tool_call" | "web_search")
                ) {
                    metrics.tool_calls += 1;
                    if item["status"] == "failed" {
                        metrics.tool_errors += 1;
                    }
                }
            }
            _ => {}
        }
    }
    if !finished {
        return None;
    }
    let usage = Usage {
        input_tokens: metrics.input_tokens,
        output_tokens: metrics.output_tokens,
        cache_read_input_tokens: metrics.cache_read_tokens,
        ..Usage::default()
    };
    let model = model.unwrap_or_default();
    metrics.equivalent_input_tokens = usage.equivalent_input_tokens(model);
    if let Some(cost) = usage.cost_usd(model) {
        metrics.cost_usd = cost;
        metrics.cost_estimated = true;
    }
    Some(metrics)
}

pub fn parse(stream: &str) -> Option<Metrics> {
    let mut metrics = Metrics::default();
    let mut calls = HashSet::new();
    let mut read_files = HashSet::new();
    let mut messages = HashSet::new();
    let mut result = None;
    for line in stream.lines() {
        let Ok(event) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let blocks = event["message"]["content"].as_array().into_iter().flatten();
        match event["type"].as_str() {
            Some("system") if event["subtype"] == "cache_turn" => {
                if let Some(cause) = event["miss_cause"].as_str() {
                    *metrics.miss_causes.entry(cause.to_owned()).or_default() += 1;
                }
            }
            Some("system") if event["subtype"] == "judge" => metrics.judge.heard(
                event["decision"].as_str().unwrap_or("unknown"),
                event["ms"].as_u64().unwrap_or(0),
                event["cost_usd"].as_f64(),
            ),
            Some("assistant") => {
                // One call, one `assistant` line per content block: count its cache once.
                let usage = &event["message"]["usage"];
                let new_call = event["message"]["id"]
                    .as_str()
                    .is_some_and(|id| messages.insert(id.to_owned()));
                if new_call && usage.is_object() {
                    let count = |key: &str| usage[key].as_u64().unwrap_or(0);
                    metrics.cache_turns.push(CacheCall {
                        read: count("cache_read_input_tokens"),
                        written: count("cache_creation_input_tokens"),
                        input: count("input_tokens"),
                    });
                }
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
    let model = result["modelUsage"]
        .as_object()
        .and_then(|models| models.keys().next())
        .map(String::as_str)
        .unwrap_or_default();
    let usage = Usage {
        input_tokens: metrics.input_tokens,
        output_tokens: metrics.output_tokens,
        cache_read_input_tokens: metrics.cache_read_tokens,
        cache_creation_input_tokens: metrics.cache_write_tokens,
        cache_creation_1h_input_tokens:
            result["usage"]["cache_creation"]["ephemeral_1h_input_tokens"]
                .as_u64()
                .unwrap_or(0),
        web_search_requests: result["usage"]["server_tool_use"]["web_search_requests"]
            .as_u64()
            .unwrap_or(0),
        ..Usage::default()
    };
    metrics.equivalent_input_tokens = usage.equivalent_input_tokens(model);
    if metrics.cost_usd == 0.0
        && let Some(cost) = usage.cost_usd(model)
    {
        metrics.cost_usd = cost;
        metrics.cost_estimated = true;
    }
    Some(metrics)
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

    /// Three calls, the second one written as two lines (two content blocks), one miss.
    const CACHED: &str = r#"{"type":"system","subtype":"init"}
{"type":"system","subtype":"cache_turn","cache_read_input_tokens":0,"cache_creation_input_tokens":900,"input_tokens":100,"hit_rate":0.0,"miss_cause":"first_turn"}
{"type":"assistant","message":{"id":"m1","content":[{"type":"text","text":"a"}],"usage":{"input_tokens":100,"cache_read_input_tokens":0,"cache_creation_input_tokens":900}}}
{"type":"system","subtype":"cache_turn","cache_read_input_tokens":900,"cache_creation_input_tokens":100,"input_tokens":0,"hit_rate":0.9,"miss_cause":null}
{"type":"assistant","message":{"id":"m2","content":[{"type":"text","text":"b"}],"usage":{"input_tokens":0,"cache_read_input_tokens":900,"cache_creation_input_tokens":100}}}
{"type":"assistant","message":{"id":"m2","content":[{"type":"tool_use","id":"t1","name":"Bash","input":{}}],"usage":{"input_tokens":0,"cache_read_input_tokens":900,"cache_creation_input_tokens":100}}}
{"type":"system","subtype":"cache_turn","cache_read_input_tokens":0,"cache_creation_input_tokens":1000,"input_tokens":0,"hit_rate":0.0,"miss_cause":"ttl_expired"}
{"type":"assistant","message":{"id":"m3","content":[{"type":"text","text":"c"}],"usage":{"input_tokens":0,"cache_read_input_tokens":0,"cache_creation_input_tokens":1000}}}
{"type":"result","is_error":false,"num_turns":3,"total_cost_usd":0.5,"usage":{"input_tokens":100,"output_tokens":20,"cache_read_input_tokens":900,"cache_creation_input_tokens":2000},"modelUsage":{"claude-sonnet-4-5":{}}}
"#;

    #[test]
    fn reads_the_cache_of_each_call_once_and_the_causes_of_the_misses() {
        let metrics = parse(CACHED).unwrap();

        let call = |read, written, input| CacheCall {
            read,
            written,
            input,
        };
        assert_eq!(
            metrics.cache_turns,
            [call(0, 900, 100), call(900, 100, 0), call(0, 1_000, 0)]
        );
        // The first call has no cache to read: the target is on the ones after it.
        assert_eq!(metrics.warm_hit_rate(), Some(900.0 / 2_000.0));
        assert_eq!(
            metrics.miss_causes,
            BTreeMap::from([("first_turn".into(), 1), ("ttl_expired".into(), 1)])
        );
        // Sonnet, 3 USD per million input and 15 output: 100 input, 900 read at 10 %, 2 000
        // written at 125 %, and 20 output at five times the input price.
        let equivalent = metrics.equivalent_input_tokens.unwrap();
        assert!(
            (equivalent - (100.0 + 90.0 + 2_500.0 + 100.0)).abs() < 1e-6,
            "{equivalent}"
        );
    }

    #[test]
    fn a_stream_without_per_call_usage_has_no_cache_turns() {
        let metrics = parse(STREAM).unwrap();

        assert!(metrics.cache_turns.is_empty());
        assert_eq!(metrics.warm_hit_rate(), None);
        assert!(metrics.miss_causes.is_empty());
        assert_eq!(metrics.equivalent_input_tokens, None, "no model, no price");
    }

    #[test]
    fn a_cached_result_from_before_the_cache_turns_still_reads() {
        let old = r#"{"input_tokens":1,"output_tokens":2,"cache_read_tokens":3,"cache_write_tokens":4,"cost_usd":0.5,"cost_estimated":false,"turns":1,"tool_calls":0,"tool_errors":0,"rereads":0,"is_error":false}"#;

        let metrics: Metrics = serde_json::from_str(old).unwrap();

        assert!(metrics.cache_turns.is_empty() && metrics.miss_causes.is_empty());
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
    fn the_judge_opinions_are_counted_by_decision_with_their_latency_and_cost() {
        let stream = r#"{"type":"system","subtype":"judge","decision":"allow","ms":300,"cost_usd":0.001}
{"type":"system","subtype":"judge","decision":"deny","ms":500,"cost_usd":0.002}
{"type":"system","subtype":"judge","decision":"allow","ms":200,"cost_usd":null}
{"type":"system","subtype":"judge","decision":"failed","ms":4000}
{"type":"result","is_error":false,"total_cost_usd":0.5,"usage":{}}"#;
        let judge = parse(stream).unwrap().judge;
        assert_eq!(judge.opinions(), 4);
        assert_eq!(
            ["allow", "deny", "ask", "failed"].map(|decision| judge.count(decision)),
            [2, 1, 0, 1]
        );
        assert_eq!((judge.total_ms(), judge.max_ms()), (5_000, 4_000));
        assert!((judge.cost_usd() - 0.003).abs() < 1e-9);
        assert_eq!(parse(STREAM).unwrap().judge, JudgeMetrics::default());
    }

    #[test]
    fn no_result_line_means_no_metrics() {
        assert!(parse("{\"type\":\"assistant\"}\n").is_none());
        assert_eq!(Metrics::default().cache_hit_rate(), None);
    }
}
