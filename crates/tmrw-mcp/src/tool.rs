//! A tool of an MCP server, exposed to the model as a deferred `mcp__<server>__<tool>` tool.

use std::sync::Arc;

use futures::future::BoxFuture;
use rmcp::model::CallToolRequestParams;
use serde_json::Value;
use tmrw_provider::ToolSpec;
use tmrw_tools::{Tool, current_approver};

use crate::manager::Limits;
use crate::output;
use crate::server::Server;

/// Claude Code cuts the description of a tool the search loads here; a request that lists the
/// tool up front cuts it shorter (`tmrw_tools::UPFRONT_DESCRIPTION_CHARS`).
const MAX_DESCRIPTION_CHARS: usize = 16_384;

/// A tool of an MCP server, named `mcp__<server>__<tool>`.
#[derive(Clone)]
pub struct McpTool {
    server: Arc<Server>,
    /// The name the server knows.
    original: String,
    spec: ToolSpec,
    limits: Limits,
}

impl McpTool {
    pub(crate) fn new(server: &Arc<Server>, limits: Limits, tool: &rmcp::model::Tool) -> Self {
        let description = tool.description.as_deref().unwrap_or_default();
        Self {
            server: server.clone(),
            original: tool.name.to_string(),
            spec: ToolSpec {
                defer_loading: false,
                name: format!(
                    "mcp__{}__{}",
                    normalize(server.name()),
                    normalize(&tool.name)
                ),
                description: description.chars().take(MAX_DESCRIPTION_CHARS).collect(),
                input_schema: Value::Object((*tool.input_schema).clone()),
            },
            limits,
        }
    }

    /// The name the model and the policy know it by: `mcp__server__tool`.
    pub fn name(&self) -> &str {
        &self.spec.name
    }

    /// Whether `other` is this tool, listed again by its server after a reconnection.
    pub(crate) fn same_as(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.server, &other.server) && self.original == other.original
    }

    pub(crate) fn server_name(&self) -> &str {
        self.server.name()
    }

    /// Where the tool comes from, for a message: `` `a.b` of server `x` ``.
    pub(crate) fn origin(&self) -> String {
        format!("`{}` of server `{}`", self.original, self.server.name())
    }
}

/// Claude Code keeps letters, digits, `_` and `-` in the names, and turns the rest into `_`.
pub(crate) fn normalize(name: &str) -> String {
    name.chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
                ch
            } else {
                '_'
            }
        })
        .collect()
}

impl Tool for McpTool {
    fn spec(&self) -> ToolSpec {
        self.spec.clone()
    }

    fn call(&self, input: Value) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async move {
            let peer = self.server.peer_on_use().await?;
            // What the server asks during the call goes to the person the call would ask.
            let _asking = current_approver().map(|asker| self.server.asking(asker));
            let mut params = CallToolRequestParams::new(self.original.clone());
            params.arguments = match input {
                Value::Object(arguments) => Some(arguments),
                Value::Null => None,
                _ => return Err("The tool input must be a JSON object.".into()),
            };
            let call = peer.call_tool(params);
            let result = match self.limits.tool_timeout {
                Some(limit) => tokio::time::timeout(limit, call).await.map_err(|_| {
                    format!(
                        "{} timed out after {} ms",
                        self.spec.name,
                        limit.as_millis()
                    )
                })?,
                None => call.await,
            }
            .map_err(|error| format!("{} failed: {error}", self.spec.name))?;
            let (text, is_error) = output::render(&result);
            let text = output::limit(text, self.limits.max_tokens).await;
            if is_error { Err(text) } else { Ok(text) }
        })
    }
}
