use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use futures::future::BoxFuture;
use serde_json::{Value, json};
use tmrw_provider::{ToolSpec, ToolSpecs};

use crate::Tool;

/// What one `WebSearch` may run on the API side, as Claude Code's `up to eight backend searches`.
const MAX_USES: u32 = 8;

/// The API's own `web_search` tool: it runs on the server, which answers with `server_tool_use`
/// and `web_search_tool_result` blocks, so `call` is never reached. The tool exists so that the
/// definition is part of the request, at the same place in the tool list every time, and so that
/// the policy and the `allowed_tools` of an agent see it by the name `WebSearch`.
pub struct WebSearch {
    blocked_domains: Vec<String>,
}

impl WebSearch {
    /// `blocked_domains` never appear in a result: the policy's denied hosts.
    pub fn new(blocked_domains: Vec<String>) -> Self {
        Self { blocked_domains }
    }
}

impl Tool for WebSearch {
    fn concurrent(&self) -> bool {
        true
    }

    fn spec(&self) -> ToolSpec {
        let mut definition = json!({
            "type": "web_search_20250305",
            "name": "web_search",
            "max_uses": MAX_USES,
        });
        if !self.blocked_domains.is_empty() {
            definition["blocked_domains"] = json!(self.blocked_domains);
        }
        ToolSpec::server("WebSearch", definition)
    }

    fn call(&self, _input: Value) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async {
            Err(
                "WebSearch runs on the API side: its results arrive in the model's own turn, \
                 it is not a tool to call."
                    .into(),
            )
        })
    }
}

/// The searches a session tree may run, as in Claude Code 2.1.330.
const MAX_SEARCHES: u32 = 200;
/// The searches given back each hour where a person may prompt, as in Claude Code 2.1.330.
const REFILLS_PER_HOUR: u32 = 100;
const NAME: &str = "WebSearch";

/// The web searches of a session tree, shared by every agent in it, as in Claude Code 2.1.330:
/// 200 (`CLAUDE_CODE_MAX_WEB_SEARCHES_PER_SESSION`), refilled at about 100 an hour where a person
/// may prompt (`CLAUDE_CODE_WEB_SEARCH_REFILLS_PER_HOUR`), never otherwise. The API runs the
/// searches: once the budget is used up, the tool leaves the requests and the model is told why,
/// until the refill brings it back (decision L7-2).
pub struct SearchBudget(Mutex<Searches>);

struct Searches {
    max: u32,
    /// What the variable sets; `None` refills where a person may prompt.
    refills: Option<u32>,
    /// The searches left, refills under way included.
    left: f64,
    since: Instant,
    /// The sessions told that the budget is used up, since it last was not.
    told: HashSet<String>,
    /// The specs without `WebSearch`, beside the specs they come from: written once each.
    narrowed: Vec<(ToolSpecs, ToolSpecs)>,
}

impl Default for SearchBudget {
    fn default() -> Self {
        Self(Mutex::new(Searches {
            max: MAX_SEARCHES,
            refills: None,
            left: f64::from(MAX_SEARCHES),
            since: Instant::now(),
            told: HashSet::new(),
            narrowed: Vec::new(),
        }))
    }
}

impl SearchBudget {
    /// The limits `CLAUDE_CODE_MAX_WEB_SEARCHES_PER_SESSION` and
    /// `CLAUDE_CODE_WEB_SEARCH_REFILLS_PER_HOUR` set, if any: the budget starts full.
    pub fn configure(&self, vars: &HashMap<String, String>) {
        let number = |key: &str| {
            vars.get(key)
                .and_then(|value| value.trim().parse::<u32>().ok())
        };
        let mut searches = self.lock();
        if let Some(max) = number("CLAUDE_CODE_MAX_WEB_SEARCHES_PER_SESSION") {
            searches.max = max;
            searches.left = f64::from(max);
        }
        searches.refills = number("CLAUDE_CODE_WEB_SEARCH_REFILLS_PER_HOUR").or(searches.refills);
    }

    /// The API ran `count` searches.
    pub(crate) fn spend(&self, count: u64, interactive: bool) {
        let mut searches = self.lock();
        searches.refill(interactive);
        searches.left = (searches.left - count as f64).max(0.0);
    }

    /// What the session `session` is told, once, when the budget is used up.
    pub(crate) fn refusal(&self, session: &str, interactive: bool) -> Option<String> {
        let mut searches = self.lock();
        if !searches.refill(interactive) {
            return None;
        }
        searches
            .told
            .insert(session.to_owned())
            .then(|| searches.refusal(interactive))
    }

    /// The tools a request carries: `specs`, without `WebSearch` while the budget is used up.
    pub(crate) fn offered(&self, specs: &ToolSpecs, interactive: bool) -> ToolSpecs {
        let mut searches = self.lock();
        if !searches.refill(interactive) || !specs.iter().any(|spec| spec.name == NAME) {
            return specs.clone();
        }
        if let Some((_, narrowed)) = searches
            .narrowed
            .iter()
            .find(|(from, _)| ToolSpecs::ptr_eq(from, specs))
        {
            return narrowed.clone();
        }
        let narrowed = specs
            .iter()
            .filter(|spec| spec.name != NAME)
            .cloned()
            .collect::<ToolSpecs>();
        // A few sessions of a tree; the specs a session no longer sends go first.
        if searches.narrowed.len() == 8 {
            searches.narrowed.remove(0);
        }
        searches.narrowed.push((specs.clone(), narrowed.clone()));
        narrowed
    }

    fn lock(&self) -> MutexGuard<'_, Searches> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Searches {
    fn rate(&self, interactive: bool) -> u32 {
        self.refills
            .unwrap_or(if interactive { REFILLS_PER_HOUR } else { 0 })
    }

    /// Gives back what the time since the last look refills; whether the budget is used up.
    fn refill(&mut self, interactive: bool) -> bool {
        let now = Instant::now();
        let hours = now.duration_since(self.since).as_secs_f64() / 3600.0;
        self.since = now;
        self.left =
            (self.left + hours * f64::from(self.rate(interactive))).min(f64::from(self.max));
        let used_up = self.left < 1.0;
        if !used_up {
            self.told.clear();
            self.narrowed.clear();
        }
        used_up
    }

    /// Claude Code 2.1.330's refusal.
    fn refusal(&self, interactive: bool) -> String {
        let calls = |n: u32| if n == 1 { "call" } else { "calls" };
        let (max, rate) = (self.max, self.rate(interactive));
        let (limit, go_on) = match rate {
            0 => (
                format!(
                    "limit: {max} web search {}, shared by every agent in this session; it does \
                     not refill",
                    calls(max)
                ),
                "Continue with the information already gathered instead of searching again, and \
                 say so in your answer",
            ),
            rate => (
                format!(
                    "limit: {max} web search {} shared by every agent in this session; the budget \
                     refills at about {rate} {} per hour, so searching becomes possible again \
                     later in the session",
                    calls(max),
                    calls(rate)
                ),
                "Do not pause or wait for the refill: continue with the information already \
                 gathered and say so in your answer",
            ),
        };
        format!(
            "Web search was not performed: this session's web search budget is used up ({limit}). \
             {go_on}; do not work around the limit by querying search engines with curl or wget \
             from the shell, by querying them in a browser or through a computer-use tool, or by \
             searching or fetching through a third-party reader, proxy or archive service. If more \
             searches are genuinely needed, ask the user to raise \
             CLAUDE_CODE_MAX_WEB_SEARCHES_PER_SESSION."
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_definition_is_the_servers_with_the_blocked_domains() {
        let open = WebSearch::new(Vec::new()).spec();
        let blocked = WebSearch::new(vec!["bad.test".into()]).spec();

        assert!(open.is_server());
        assert_eq!(open.name, "WebSearch");
        assert_eq!(open.wire()["type"], "web_search_20250305");
        assert_eq!(open.wire()["name"], "web_search");
        assert_eq!(open.wire().get("blocked_domains"), None);
        assert_eq!(blocked.wire()["blocked_domains"], json!(["bad.test"]));
    }
}
