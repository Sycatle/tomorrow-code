use std::sync::{Arc, Mutex, PoisonError};

use futures::future::BoxFuture;
use serde::Deserialize;
use serde_json::{Value, json};
use tmrw_provider::{ResultBlock, ToolContent, ToolSpec};

use crate::{DeferredView, Failure, Tool, parse_input};

/// What the model calls it, and what a registry looks for to know it can load deferred tools.
pub(crate) const NAME: &str = "ToolSearch";
const DEFAULT_MAX_RESULTS: usize = 5;
/// Claude Code's answer when nothing matches.
const NO_MATCH: &str = "No matching deferred tools found";
/// The name counts three times against the description: a tool is mostly found by what it is called.
const NAME_WEIGHT: usize = 3;
const K1: f64 = 1.2;
const B: f64 = 0.75;

/// Finds deferred tools and answers with a `tool_reference` for each (ADR 0007).
///
/// Every deferred tool is in the `tools` of each request, marked `defer_loading`: the API keeps
/// them out of the cached prefix and expands a tool where the conversation references it, in this
/// request and in the later ones, so the model gets its schema and the strict grammar applies it.
/// Nothing is remembered here, which keeps a resumed session working.
///
/// A provider without deferred tools (`Capabilities::deferred_tools`) takes the same answer with a
/// text block first, which describes each match: it sends a tool once a reference names it.
pub struct ToolSearch {
    deferred: DeferredView,
    /// The tools as of `version`, indexed; made again when a tool has joined since.
    index: Mutex<Index>,
    describe: bool,
}

#[derive(Default)]
struct Index {
    version: Option<u64>,
    entries: Arc<Vec<Entry>>,
}

struct Entry {
    spec: ToolSpec,
    /// Name terms (repeated) then description terms.
    terms: Vec<String>,
}

#[derive(Deserialize)]
struct Input {
    query: String,
    max_results: Option<usize>,
}

impl ToolSearch {
    pub(crate) fn new(deferred: DeferredView, describe: bool) -> Self {
        Self {
            deferred,
            index: Mutex::default(),
            describe,
        }
    }

    /// The indexed deferred tools, as they are now.
    fn entries(&self) -> Arc<Vec<Entry>> {
        let mut index = self.index.lock().unwrap_or_else(PoisonError::into_inner);
        let version = self.deferred.version();
        if index.version != Some(version) {
            index.entries = Arc::new(
                self.deferred
                    .specs()
                    .into_iter()
                    .map(|spec| Entry {
                        terms: std::iter::repeat_n(tokenize(&spec.name), NAME_WEIGHT)
                            .flatten()
                            .chain(tokenize(&spec.description))
                            .collect(),
                        spec,
                    })
                    .collect(),
            );
            index.version = Some(version);
        }
        index.entries.clone()
    }
}

fn search<'a>(entries: &'a [Entry], query: &str, max_results: usize) -> Vec<&'a ToolSpec> {
    if let Some(names) = query.strip_prefix("select:") {
        return names
            .split(',')
            .map(str::trim)
            .filter_map(|name| {
                entries
                    .iter()
                    .find(|entry| entry.spec.name.eq_ignore_ascii_case(name))
            })
            .map(|entry| &entry.spec)
            .take(max_results)
            .collect();
    }
    // `+term` must appear in the name, as in Claude Code; the other words only rank.
    let (required, wanted) = query
        .split_whitespace()
        .partition::<Vec<_>, _>(|word| word.starts_with('+') && word.len() > 1);
    let required = required
        .iter()
        .map(|word| word[1..].to_lowercase())
        .collect::<Vec<_>>();
    let terms = wanted
        .iter()
        .flat_map(|word| tokenize(word))
        .collect::<Vec<_>>();

    let candidates = entries
        .iter()
        .filter(|entry| {
            let name = entry.spec.name.to_lowercase();
            required.iter().all(|word| name.contains(word.as_str()))
        })
        .collect::<Vec<_>>();
    let average = candidates
        .iter()
        .map(|entry| entry.terms.len())
        .sum::<usize>() as f64
        / candidates.len().max(1) as f64;
    let mut scored = candidates
        .iter()
        .map(|entry| {
            let score = terms
                .iter()
                .map(|term| {
                    let frequency = entry.terms.iter().filter(|t| *t == term).count() as f64;
                    let documents = candidates
                        .iter()
                        .filter(|other| other.terms.contains(term))
                        .count() as f64;
                    let idf = (1.0
                        + (candidates.len() as f64 - documents + 0.5) / (documents + 0.5))
                        .ln();
                    let length = entry.terms.len() as f64;
                    idf * frequency * (K1 + 1.0)
                        / (frequency + K1 * (1.0 - B + B * length / average.max(1.0)))
                })
                .sum::<f64>();
            (score, &entry.spec)
        })
        // With only required terms there is nothing to rank by: keep every candidate.
        .filter(|(score, _)| terms.is_empty() || *score > 0.0)
        .collect::<Vec<_>>();
    scored.sort_by(|a, b| b.0.total_cmp(&a.0));
    scored
        .into_iter()
        .take(max_results)
        .map(|(_, spec)| spec)
        .collect()
}

/// Lowercase alphanumeric words: `mcp__github__get_issue` gives mcp, github, get, issue.
fn tokenize(text: &str) -> Vec<String> {
    text.split(|ch: char| !ch.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect()
}

impl Tool for ToolSearch {
    fn concurrent(&self) -> bool {
        true
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            defer_loading: false,
            name: NAME.into(),
            description: "Fetches full schema definitions for deferred tools so they can be \
                called.\n\nDeferred tools appear by name in a message from the system. Until \
                fetched, only the name is known \u{2014} there is no parameter schema, so the tool \
                cannot be invoked. This tool takes a query, matches it against the deferred tool \
                list, and returns the matched tools' complete JSONSchema definitions inside a \
                <functions> block. Once a tool's schema appears in that result, it is callable \
                exactly like any tool defined at the top of the prompt.\n\nResult format: each \
                matched tool appears as one <function>{\"description\": \"...\", \"name\": \
                \"...\", \"parameters\": {...}}</function> line inside the <functions> block \
                \u{2014} the same encoding as the tool list at the top of this prompt.\n\nQuery \
                forms:\n- \"select:Read,Edit,Grep\" \u{2014} fetch these exact tools by name\n- \
                \"notebook jupyter\" \u{2014} keyword search, up to max_results best matches\n- \
                \"+slack send\" \u{2014} require \"slack\" in the name, rank by remaining terms"
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "query": {
                        "type": "string",
                        "description": "Query to find deferred tools. Use \"select:<tool_name>\" for direct selection, or keywords to search."
                    },
                    "max_results": {
                        "type": "number",
                        "description": "Maximum number of results to return (default: 5)",
                        "default": 5
                    }
                },
                "required": ["query"],
                "additionalProperties": false,
                "$schema": "http://json-schema.org/draft-07/schema#"
            }),
        }
    }

    fn call(&self, input: Value) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async move {
            self.call_content(input)
                .await
                .map(|content| content.text())
                .map_err(|failure| failure.into_content().text())
        })
    }

    fn call_content(&self, input: Value) -> BoxFuture<'_, Result<ToolContent, Failure>> {
        Box::pin(async move {
            let input = parse_input::<Input>("ToolSearch", input)?;
            let entries = self.entries();
            let found = search(
                &entries,
                input.query.trim(),
                input.max_results.unwrap_or(DEFAULT_MAX_RESULTS).max(1),
            );
            if found.is_empty() {
                return Ok(ToolContent::Text(NO_MATCH.into()));
            }
            let described = self.describe.then(|| ResultBlock::Text {
                text: found
                    .iter()
                    .map(|spec| format!("{}: {}", spec.name, spec.description))
                    .collect::<Vec<_>>()
                    .join("\n"),
            });
            Ok(ToolContent::Blocks(
                described
                    .into_iter()
                    .chain(found.iter().map(|spec| ResultBlock::ToolReference {
                        tool_name: spec.name.clone(),
                    }))
                    .collect(),
            ))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::DeferredTools;

    struct Described(ToolSpec);

    impl Tool for Described {
        fn spec(&self) -> ToolSpec {
            self.0.clone()
        }

        fn call(&self, _input: Value) -> BoxFuture<'_, Result<String, String>> {
            Box::pin(async { Ok(String::new()) })
        }
    }

    fn described(name: &str, description: &str) -> Arc<dyn Tool> {
        Arc::new(Described(ToolSpec {
            defer_loading: false,
            name: name.into(),
            description: description.into(),
            input_schema: json!({ "type": "object", "properties": {} }),
        }))
    }

    fn view(set: &DeferredTools) -> DeferredView {
        DeferredView {
            set: set.clone(),
            filter: None,
        }
    }

    fn deferred() -> DeferredTools {
        let set = DeferredTools::default();
        set.add([
            described("mcp__github__get_issue", "Read one issue of a repository"),
            described(
                "mcp__github__list_issues",
                "List the issues of a repository",
            ),
            described("mcp__slack__send_message", "Post a message in a channel"),
            described(
                "mcp__slack__list_channels",
                "List the channels of the workspace",
            ),
            described("mcp__sentry__get_event", "Fetch a crash event"),
        ]);
        set
    }

    fn search_tool() -> ToolSearch {
        search_with(false)
    }

    fn search_with(describe: bool) -> ToolSearch {
        ToolSearch::new(view(&deferred()), describe)
    }

    /// The names `query` finds among the tools of `tool`.
    fn found(tool: &ToolSearch, query: &str, max: usize) -> Vec<String> {
        let entries = tool.entries();
        search(&entries, query, max)
            .iter()
            .map(|spec| spec.name.clone())
            .collect()
    }

    #[test]
    fn keywords_rank_the_name_first() {
        let tool = search_tool();
        assert_eq!(
            found(&tool, "send slack message", 3)[0],
            "mcp__slack__send_message"
        );
        assert_eq!(found(&tool, "crash", 5), ["mcp__sentry__get_event"]);
        assert!(found(&tool, "nothing like it", 5).is_empty());
    }

    #[test]
    fn select_returns_exact_names_and_plus_requires_a_term() {
        let tool = search_tool();
        let names = found(
            &tool,
            "select:mcp__github__get_issue, mcp__sentry__get_event,nope",
            5,
        );
        assert_eq!(names, ["mcp__github__get_issue", "mcp__sentry__get_event"]);
        let names = found(&tool, "+slack list", 5);
        assert_eq!(names[0], "mcp__slack__list_channels");
        assert!(names.iter().all(|name| name.contains("slack")));
        assert_eq!(found(&tool, "+github", 5).len(), 2);
        assert!(
            found(&tool, "+crash", 5).is_empty(),
            "a required word is looked for in the name only"
        );
    }

    #[test]
    fn a_tool_that_joins_the_set_later_is_found() {
        let set = deferred();
        let tool = ToolSearch::new(view(&set), false);
        assert!(found(&tool, "calendar", 5).is_empty());

        set.add([described(
            "mcp__cal__list_events",
            "List the calendar events",
        )]);

        assert_eq!(found(&tool, "calendar", 5), ["mcp__cal__list_events"]);
    }

    #[test]
    fn a_filtered_view_never_finds_what_it_leaves_out() {
        let view = DeferredView {
            set: deferred(),
            filter: Some(Arc::new(|name: &str| name.starts_with("mcp__slack"))),
        };
        let tool = ToolSearch::new(view, false);

        assert!(found(&tool, "issue", 5).is_empty());
        assert_eq!(found(&tool, "+slack", 5).len(), 2);
    }

    #[tokio::test]
    async fn the_result_is_a_tool_reference_per_match() {
        let result = search_tool()
            .call_content(
                json!({ "query": "select:mcp__slack__send_message,mcp__sentry__get_event" }),
            )
            .await
            .unwrap();
        assert_eq!(
            serde_json::to_value(&result).unwrap(),
            json!([
                { "type": "tool_reference", "tool_name": "mcp__slack__send_message" },
                { "type": "tool_reference", "tool_name": "mcp__sentry__get_event" },
            ])
        );
        let none = search_tool().call(json!({ "query": "zzz" })).await.unwrap();
        assert_eq!(none, "No matching deferred tools found");
    }

    #[tokio::test]
    async fn without_deferred_tools_the_references_come_after_a_description() {
        let result = search_with(true)
            .call_content(json!({ "query": "select:mcp__sentry__get_event" }))
            .await
            .unwrap();
        assert_eq!(
            serde_json::to_value(&result).unwrap(),
            json!([
                { "type": "text", "text": "mcp__sentry__get_event: Fetch a crash event" },
                { "type": "tool_reference", "tool_name": "mcp__sentry__get_event" },
            ])
        );
    }
}
