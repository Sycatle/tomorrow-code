//! What an entry of `mcpServers` sets beside its transport, as in Claude Code 2.1.330.

use std::collections::BTreeSet;
use std::time::Duration;

use serde_json::Value;

use crate::manager::Limits;
use crate::tool::normalize;

/// The options of one server. A value of the wrong type is left out, as if unset.
#[derive(Debug, Clone, Default)]
pub(crate) struct Options {
    /// `bareElicitationCapability`: the capability is declared empty, for the servers (Java MCP
    /// SDK 0.17.0 or older) that reject its `form` and `url`.
    pub(crate) bare_elicitation: bool,
    /// `tools`: the only tools of the server the session sees, by normalized name; a tool whose
    /// `permission_policy` is `always_deny` is not among them. `None` keeps them all.
    only: Option<BTreeSet<String>>,
    /// The tools that `toolPermissions` sets to `blocked`, by normalized name.
    blocked: BTreeSet<String>,
    /// `request_timeout_ms`: what a call of the server has to answer, over `MCP_TOOL_TIMEOUT`.
    request_timeout: Option<Duration>,
    /// `displayName`, read as in Claude Code; `alwaysLoad` is read and has no effect (L3-1): the
    /// tools stay deferred, the cached prefix does not move.
    #[allow(dead_code)]
    display_name: Option<String>,
}

impl Options {
    pub(crate) fn of(raw: &Value) -> Self {
        let only = raw["tools"].as_array().map(|tools| {
            tools
                .iter()
                .filter_map(|tool| match tool {
                    Value::String(name) => Some(name.as_str()),
                    Value::Object(_) if tool["permission_policy"] == "always_deny" => None,
                    Value::Object(_) => tool["name"].as_str(),
                    _ => None,
                })
                .map(normalize)
                .collect()
        });
        let blocked = raw["toolPermissions"]
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(_, permission)| *permission == "blocked")
            .map(|(name, _)| normalize(name))
            .collect();
        Self {
            bare_elicitation: raw["bareElicitationCapability"].as_bool() == Some(true),
            only,
            blocked,
            request_timeout: raw["request_timeout_ms"]
                .as_u64()
                .filter(|ms| *ms > 0)
                .map(Duration::from_millis),
            display_name: raw["displayName"].as_str().map(str::to_owned),
        }
    }

    /// Whether the session sees the tool `name` of the server.
    pub(crate) fn exposes(&self, name: &str) -> bool {
        let name = normalize(name);
        !self.blocked.contains(&name) && self.only.as_ref().is_none_or(|only| only.contains(&name))
    }

    /// The limits of the server's calls.
    pub(crate) fn limits(&self, limits: Limits) -> Limits {
        Limits {
            tool_timeout: self.request_timeout.or(limits.tool_timeout),
            ..limits
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn tools_keeps_the_listed_ones_and_blocked_leaves_one_out() {
        let options = Options::of(&json!({
            "tools": [{ "name": "read" }, { "name": "write", "permission_policy": "always_deny" }, { "name": "list.all" }],
            "toolPermissions": { "read": "blocked", "list.all": "ask" },
        }));
        assert!(!options.exposes("read") && !options.exposes("write") && !options.exposes("other"));
        assert!(options.exposes("list.all"));
        let open = Options::of(&json!({ "toolPermissions": { "drop": "blocked" } }));
        assert!(open.exposes("read") && !open.exposes("drop"));
    }
}
