//! What calls the MCP tools of a session's `mcp_tool` hooks: its servers, once they exist.

use std::sync::{Arc, OnceLock};

use futures::future::BoxFuture;
use serde_json::Value;
use tmrw_hooks::McpCaller;
use tmrw_mcp::Roster;

/// The hooks are read before the servers start: the roster arrives with [`Self::install`].
#[derive(Default)]
pub struct HookMcp {
    roster: OnceLock<Roster>,
}

impl HookMcp {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn install(&self, roster: Roster) {
        // Installing twice keeps the first roster.
        let _ = self.roster.set(roster);
    }
}

impl McpCaller for HookMcp {
    fn call(
        &self,
        server: &str,
        tool: &str,
        input: Value,
    ) -> BoxFuture<'static, Result<String, String>> {
        let Some(roster) = self.roster.get().cloned() else {
            let error = format!("MCP server '{server}' not connected");
            return Box::pin(async move { Err(error) });
        };
        let (server, tool) = (server.to_owned(), tool.to_owned());
        Box::pin(async move { roster.call_hook_tool(&server, &tool, input).await })
    }
}
