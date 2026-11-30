use futures::future::BoxFuture;
use serde::Deserialize;
use serde_json::{Value, json};
use tmrw_provider::{ResultBlock, ToolContent, ToolSpec};

use crate::{Tool, parse_input};

const DEFAULT_MAX_RESULTS: usize = 5;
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
    entries: Vec<Entry>,
    describe: bool,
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
    pub fn new(specs: Vec<ToolSpec>, describe: bool) -> Self {
        Self {
            describe,
            entries: specs
                .into_iter()
                .map(|spec| Entry {
                    terms: std::iter::repeat_n(tokenize(&spec.name), NAME_WEIGHT)
                        .flatten()
                        .chain(tokenize(&spec.description))
                        .collect(),
                    spec,
                })
                .collect(),
        }
    }

    fn search(&self, query: &str, max_results: usize) -> Vec<&ToolSpec> {
        if let Some(names) = query.strip_prefix("select:") {
            return names
                .split(',')
                .map(str::trim)
                .filter_map(|name| {
                    self.entries
                        .iter()
                        .find(|entry| entry.spec.name.eq_ignore_ascii_case(name))
                })
                .map(|entry| &entry.spec)
                .take(max_results)
                .collect();
        }
        // `+term` must appear in the name or the description; the other words only rank.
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

        let candidates = self
            .entries
            .iter()
            .filter(|entry| {
                let text = format!("{} {}", entry.spec.name, entry.spec.description).to_lowercase();
                required.iter().all(|word| text.contains(word.as_str()))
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
            name: "ToolSearch".into(),
            description: "Finds deferred tools so they can be called. Deferred tools, such as \
                those of connected MCP servers, are not shown to you: their names look like \
                mcp__<server>__<tool>. The result holds a reference to every match, which loads \
                its complete definition. Once you have it, call the tool by its exact name.\n\nQuery \
                forms:\n- \"select:mcp__github__get_issue,mcp__github__list_issues\" fetches \
                exactly those tools.\n- \"slack send message\" searches by keywords and returns \
                the best matches first.\n- \"+slack send\" requires \"slack\" in the name or the \
                description and ranks by the other words."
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
        Box::pin(async move { Ok(self.call_content(input).await?.text()) })
    }

    fn call_content(&self, input: Value) -> BoxFuture<'_, Result<ToolContent, String>> {
        Box::pin(async move {
            let input = parse_input::<Input>("ToolSearch", input)?;
            let found = self.search(
                input.query.trim(),
                input.max_results.unwrap_or(DEFAULT_MAX_RESULTS).max(1),
            );
            if found.is_empty() {
                return Ok(ToolContent::Text(format!(
                    "No deferred tool matches \"{}\". {} deferred tools exist: try other keywords, or \
                     \"select:<tool_name>\" with an exact name.",
                    input.query,
                    self.entries.len()
                )));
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

    fn names(found: &[&ToolSpec]) -> Vec<String> {
        found.iter().map(|spec| spec.name.clone()).collect()
    }

    fn spec(name: &str, description: &str) -> ToolSpec {
        ToolSpec {
            defer_loading: false,
            name: name.into(),
            description: description.into(),
            input_schema: json!({ "type": "object", "properties": {} }),
        }
    }

    fn search() -> ToolSearch {
        search_with(false)
    }

    fn search_with(describe: bool) -> ToolSearch {
        ToolSearch::new(
            vec![
                spec("mcp__github__get_issue", "Read one issue of a repository"),
                spec(
                    "mcp__github__list_issues",
                    "List the issues of a repository",
                ),
                spec("mcp__slack__send_message", "Post a message in a channel"),
                spec(
                    "mcp__slack__list_channels",
                    "List the channels of the workspace",
                ),
                spec("mcp__sentry__get_event", "Fetch a crash event"),
            ],
            describe,
        )
    }

    #[test]
    fn keywords_rank_the_name_first() {
        let search = search();
        let found = search.search("send slack message", 3);
        assert_eq!(names(&found)[0], "mcp__slack__send_message");
        let found = search.search("crash", 5);
        assert_eq!(names(&found), ["mcp__sentry__get_event"]);
        assert!(search.search("nothing like it", 5).is_empty());
    }

    #[test]
    fn select_returns_exact_names_and_plus_requires_a_term() {
        let search = search();
        let found = search.search(
            "select:mcp__github__get_issue, mcp__sentry__get_event,nope",
            5,
        );
        assert_eq!(
            names(&found),
            ["mcp__github__get_issue", "mcp__sentry__get_event"]
        );
        let found = search.search("+slack list", 5);
        assert_eq!(names(&found)[0], "mcp__slack__list_channels");
        assert!(names(&found).iter().all(|name| name.contains("slack")));
        assert_eq!(search.search("+github", 5).len(), 2);
    }

    #[tokio::test]
    async fn the_result_is_a_tool_reference_per_match() {
        let result = search()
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
        let none = search().call(json!({ "query": "zzz" })).await.unwrap();
        assert!(none.contains("5 deferred tools"), "{none}");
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
