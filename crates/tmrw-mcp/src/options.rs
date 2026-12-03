//! What an entry of `mcpServers` sets beside its transport, as in Claude Code 2.1.330.

use serde_json::Value;

/// The options of one server. A value of the wrong type is left out, as if unset.
#[derive(Debug, Clone, Default)]
pub(crate) struct Options {
    /// `bareElicitationCapability`: the capability is declared empty, for the servers (Java MCP
    /// SDK 0.17.0 or older) that reject its `form` and `url`.
    pub(crate) bare_elicitation: bool,
}

impl Options {
    pub(crate) fn of(raw: &Value) -> Self {
        Self {
            bare_elicitation: raw["bareElicitationCapability"].as_bool() == Some(true),
        }
    }
}
