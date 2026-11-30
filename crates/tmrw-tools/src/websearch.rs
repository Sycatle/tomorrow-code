use futures::future::BoxFuture;
use serde_json::{Value, json};
use tmrw_provider::ToolSpec;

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
